//! R3 录制保存:复用现有保存对话框骨架、目录记忆与原子写盘。
//!
//! 录制过程只写临时文件;停止后按当前格式弹出保存对话框,确认后把临时文件
//! 复制到目标目录的临时名再改名(跨盘安全),成功后删除临时文件。取消或失败
//! 都不删除临时文件,由调用方决定重试或丢弃;失败返回的本地化文案说明保留
//! 位置与后续重试方式。暂无重试入口的调用方用 `keep_pending_recording` 登记
//! 待处理产物,后续录制 HUD 可经 `pending_recordings`/`take_pending_recordings`
//! 接入重试与清理。

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, SystemTime};

use serde::Serialize;

use crate::capture::buffer::resize_rgba;
use crate::export::partial_path;
use crate::i18n;
use crate::settings::ExportQuality;
use crate::ui::video::VideoClip;

use super::encoder::{self, TEMP_FILE_PREFIX};
use super::{RecordConfig, RecordFormat, RecordRegion, RecordingOutput};

/// 保存失败时登记的待处理产物(按失败顺序):对应的临时文件保留在磁盘上,
/// 由后续录制 HUD 重试保存或显式丢弃;应用运行期内不自动删除。
static PENDING_SAVES: Mutex<Vec<RecordingOutput>> = Mutex::new(Vec::new());

/// 保存失败:登记待处理产物,临时文件保持不删除。同一临时文件重复登记
/// (例如重试再次失败)保持单条,重试入口不会看到重复项。
pub fn keep_pending_recording(output: RecordingOutput) {
    let mut pending = PENDING_SAVES
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if pending
        .iter()
        .any(|item| item.temp_path == output.temp_path)
    {
        return;
    }
    pending.push(output);
}

/// 当前待处理的保存失败产物(按失败顺序,克隆快照);供后续 HUD 展示与重试。
pub fn pending_recordings() -> Vec<RecordingOutput> {
    PENDING_SAVES
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
}

/// 取出全部待处理产物:重试成功或用户放弃后由调用方按需丢弃
/// (见 `discard_recording`),避免临时文件永久残留。
pub fn take_pending_recordings() -> Vec<RecordingOutput> {
    std::mem::take(
        &mut *PENDING_SAVES
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()),
    )
}

/// 按临时文件路径取出单个待处理产物(HUD 的重试保存/丢弃入口):
/// 重试取消或再次失败时由调用方用 `keep_pending_recording` 放回。
pub fn remove_pending_recording(temp_path: &Path) -> Option<RecordingOutput> {
    let mut pending = PENDING_SAVES
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let index = pending
        .iter()
        .position(|item| item.temp_path == temp_path)?;
    Some(pending.remove(index))
}

/// 保存结果:取消时 `saved=false` 且 `path=None`,临时文件保留。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RecordSaveResult {
    pub saved: bool,
    pub format: RecordFormat,
    pub path: Option<String>,
}

/// 丢弃录制产物(用户取消保存或应用退出清理):删除临时文件。
pub fn discard_recording(output: &RecordingOutput) {
    let _ = std::fs::remove_file(&output.temp_path);
}

/// 遗留临时文件的保留窗口:错误文案承诺"不会自动删除",最近的文件可能仍被
/// 用户按提示手动抢救,只有确认过期的孤儿产物才在启动时回收。
const STALE_TEMP_RETENTION: Duration = Duration::from_secs(7 * 24 * 60 * 60);

/// 启动清理入口:上一(几)次运行遗留的录制临时文件在保留窗口后回收
/// (后台线程,不阻塞启动,R15)。运行期内的待处理产物仍由 HUD 重试/丢弃管理。
pub fn sweep_stale_temp_files_on_startup() {
    std::thread::spawn(|| {
        let removed = sweep_stale_temp_files(
            &std::env::temp_dir(),
            SystemTime::now(),
            STALE_TEMP_RETENTION,
        );
        if removed > 0 {
            log::info!("record temp sweep removed={removed}");
        }
    });
}

/// 删除 `dir` 中带录制前缀且早于保留窗口的文件,返回删除数量;其余文件
/// (最近产物、无关文件、读取失败项)保持原样。
fn sweep_stale_temp_files(dir: &Path, now: SystemTime, retention: Duration) -> usize {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    let mut removed = 0;
    for entry in entries.flatten() {
        if !entry
            .file_name()
            .to_string_lossy()
            .starts_with(TEMP_FILE_PREFIX)
        {
            continue;
        }
        let expired = entry
            .metadata()
            .and_then(|metadata| metadata.modified())
            .ok()
            .and_then(|modified| now.duration_since(modified).ok())
            .is_some_and(|age| age >= retention);
        if expired && std::fs::remove_file(entry.path()).is_ok() {
            removed += 1;
        }
    }
    removed
}

/// 用户输入路径 → 目标路径:扩展名与录制格式一致(大小写不敏感)时保留;
/// 缺失扩展名补全当前格式;其余(未知或其它格式的扩展名)追加规范后缀,
/// 避免写出扩展名与内容不符的文件——录制无法在保存时转码。
pub fn resolve_recording_target(path: PathBuf, format: RecordFormat) -> PathBuf {
    let extension = path
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or_default();
    if extension.eq_ignore_ascii_case(format.extension()) {
        return path;
    }
    if extension.is_empty() {
        let mut adjusted = path;
        adjusted.set_extension(format.extension());
        return adjusted;
    }
    let mut adjusted = path;
    let name = adjusted
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "cropmark".into());
    adjusted.set_file_name(format!("{name}.{}", format.extension()));
    adjusted
}

/// 录屏预览导出分辨率缩放档位（R7）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ExportScale {
    #[default]
    Original,
    Percent75,
    Percent50,
}

impl ExportScale {
    pub const ALL: [Self; 3] = [Self::Original, Self::Percent75, Self::Percent50];

    pub fn factor(self) -> f64 {
        match self {
            Self::Original => 1.0,
            Self::Percent75 => 0.75,
            Self::Percent50 => 0.5,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Original => "100%",
            Self::Percent75 => "75%",
            Self::Percent50 => "50%",
        }
    }

    /// 按目标格式计算缩放后的合法宽高（MP4 强制向下对齐至偶数且不小于 2）。
    pub fn scaled_dimensions(self, width: u32, height: u32, format: RecordFormat) -> (u32, u32) {
        let factor = self.factor();
        let mut w = ((f64::from(width) * factor).round() as u32).max(1);
        let mut h = ((f64::from(height) * factor).round() as u32).max(1);
        if format == RecordFormat::Mp4 {
            w = (w & !1).max(2);
            h = (h & !1).max(2);
        }
        (w, h)
    }
}

/// 录屏裁剪/缩放/画质导出参数（R7）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecordExportOptions {
    pub trim_start_ms: u64,
    pub trim_end_ms: u64,
    pub scale: ExportScale,
    pub quality: ExportQuality,
    /// 原始录屏采集时使用的质量档位（用于判定是否可走零重编码直拷路径与估算体积）。
    pub source_quality: ExportQuality,
}

impl RecordExportOptions {
    pub fn untrimmed(duration_ms: u64, quality: ExportQuality) -> Self {
        Self {
            trim_start_ms: 0,
            trim_end_ms: duration_ms.max(1),
            scale: ExportScale::Original,
            quality,
            source_quality: quality,
        }
    }

    pub fn needs_reencode(&self, total_duration_ms: u64) -> bool {
        let trimmed = self.trim_start_ms > 0 || self.trim_end_ms < total_duration_ms;
        trimmed || self.scale != ExportScale::Original || self.quality != self.source_quality
    }
}

/// 流式裁剪重编码导出的成功结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordExportOutcome {
    pub width: u32,
    pub height: u32,
    pub frame_count: u64,
    pub duration_ms: u64,
    pub reencoded: bool,
}

/// 流式裁剪重编码导出失败原因（区分用户主动取消与真实 I/O/编码错误）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecordExportError {
    Cancelled,
    Failed(String),
}

fn quality_size_factor(format: RecordFormat, quality: ExportQuality) -> f64 {
    match (format, quality) {
        (RecordFormat::Gif, ExportQuality::High) => 1.0,
        (RecordFormat::Gif, ExportQuality::Medium) => 0.62,
        (RecordFormat::Gif, ExportQuality::Low) => 0.38,
        (RecordFormat::Webp, ExportQuality::High) => 1.0,
        (RecordFormat::Webp, ExportQuality::Medium) => 0.66,
        (RecordFormat::Webp, ExportQuality::Low) => 0.42,
        (RecordFormat::Mp4, ExportQuality::High) => 1.0,
        (RecordFormat::Mp4, ExportQuality::Medium) => 0.65,
        (RecordFormat::Mp4, ExportQuality::Low) => 0.40,
    }
}

/// 实时估算裁剪/缩放/画质调整后的导出文件体积（字节）。
pub fn estimate_export_bytes(
    source_bytes: u64,
    total_duration_ms: u64,
    format: RecordFormat,
    options: RecordExportOptions,
) -> u64 {
    if source_bytes == 0 {
        return 0;
    }
    let total = total_duration_ms.max(1) as f64;
    let span = options
        .trim_end_ms
        .saturating_sub(options.trim_start_ms)
        .clamp(1, total_duration_ms.max(1)) as f64;
    let time_ratio = (span / total).clamp(0.02, 1.0);
    let area_ratio = options.scale.factor().powi(2);
    // 压缩体积随像素面积呈次线性增长（约 area^0.82），更贴近真实编码率。
    let scale_ratio = area_ratio.powf(0.82);
    let src_q = quality_size_factor(format, options.source_quality).max(0.1);
    let dst_q = quality_size_factor(format, options.quality);
    let quality_ratio = dst_q / src_q;
    ((source_bytes as f64) * time_ratio * scale_ratio * quality_ratio)
        .round()
        .max(1024.0) as u64
}

/// 将字节数格式化为紧凑可读体积文案（如 `420 KB` / `1.4 MB`）。
pub fn format_file_size(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{} KB", (bytes + 512) / 1024)
    } else {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

/// 原子复制（保留原始临时录像，供预览窗口继续二次裁剪或调整画质导出）。
fn copy_output_atomic_keep_temp(
    src_temp: &Path,
    target: &Path,
) -> Result<(), String> {
    let partial = partial_path(target);
    if let Err(error) = std::fs::copy(src_temp, &partial) {
        let _ = std::fs::remove_file(&partial);
        return Err(save_error(target, src_temp, &error));
    }
    if let Err(error) = std::fs::rename(&partial, target) {
        let _ = std::fs::remove_file(&partial);
        return Err(save_error(target, src_temp, &error));
    }
    Ok(())
}

/// 裁剪区间流式重编码导出（R7）：
/// - 未裁剪且原尺寸/原画质时走零重编码原子直拷；
/// - 裁剪/缩放/切换画质时按帧流式解码、缩放并重新编码到独立临时文件再原子落盘；
/// - 全程响应 `cancel` 取消标记，取消或失败后自动清理中间临时文件；
/// - 无论成功、取消还是失败均**完整保留原始 `output.temp_path`**，供用户二次裁剪与重新导出。
pub fn export_trimmed_recording(
    output: &RecordingOutput,
    target: &Path,
    options: RecordExportOptions,
    cancel: &AtomicBool,
    mut on_progress: impl FnMut(f32),
) -> Result<RecordExportOutcome, RecordExportError> {
    if cancel.load(Ordering::Relaxed) {
        return Err(RecordExportError::Cancelled);
    }
    let total_duration = output.duration_ms.max(1);
    let trim_start = options.trim_start_ms.min(total_duration.saturating_sub(1));
    let trim_end = options.trim_end_ms.clamp(trim_start.saturating_add(1), total_duration);
    let effective = RecordExportOptions {
        trim_start_ms: trim_start,
        trim_end_ms: trim_end,
        ..options
    };
    if !effective.needs_reencode(total_duration) {
        on_progress(0.2);
        copy_output_atomic_keep_temp(&output.temp_path, target)
            .map_err(RecordExportError::Failed)?;
        on_progress(1.0);
        return Ok(RecordExportOutcome {
            width: output.width,
            height: output.height,
            frame_count: output.frame_count,
            duration_ms: output.duration_ms,
            reencoded: false,
        });
    }

    let mut clip = VideoClip::open(&output.temp_path)
        .map_err(|err| RecordExportError::Failed(err.message()))?;
    let clip_duration = clip.duration_ms().max(1);
    let trim_start = effective
        .trim_start_ms
        .min(clip_duration.saturating_sub(1));
    let trim_end = effective
        .trim_end_ms
        .clamp(trim_start.saturating_add(1), clip_duration);
    let total_frames = clip.frame_count();
    let start_idx = clip.index_at(trim_start);
    let end_idx = clip
        .index_at(trim_end.saturating_sub(1))
        .max(start_idx)
        .min(total_frames.saturating_sub(1));
    let selected_count = end_idx.saturating_sub(start_idx) + 1;

    let (out_w, out_h) = effective
        .scale
        .scaled_dimensions(clip.width(), clip.height(), output.format);
    let reencode_region = RecordRegion::new(0, 0, out_w, out_h);
    let reencode_config = RecordConfig {
        format: output.format,
        fps: output.fps.max(1),
        quality: effective.quality.value(),
        max_duration_ms: super::MAX_RECORDING_MS,
        ..RecordConfig::default()
    };
    struct TempEncodedCleanup(Option<PathBuf>);
    impl Drop for TempEncodedCleanup {
        fn drop(&mut self) {
            if let Some(path) = self.0.take() {
                let _ = std::fs::remove_file(path);
            }
        }
    }

    // 声明在 `enc` 之前：任何取消或错误提前返回时，先 drop `enc` 释放文件句柄，
    // 再由 `temp_cleanup` 兜底删除 `temp_encoded`，防止 Windows 句柄占用导致泄漏。
    let mut temp_cleanup = TempEncodedCleanup(None);
    let mut enc = encoder::open(&reencode_config, reencode_region)
        .map_err(|err| RecordExportError::Failed(err.user_message()))?;
    let temp_encoded = enc.temp_path().to_path_buf();
    temp_cleanup.0 = Some(temp_encoded.clone());

    let mut pushed = 0u64;
    for (step, index) in (start_idx..=end_idx).enumerate() {
        if cancel.load(Ordering::Relaxed) {
            drop(enc);
            let _ = std::fs::remove_file(&temp_encoded);
            return Err(RecordExportError::Cancelled);
        }
        let frame = clip
            .frame(index)
            .map_err(|err| RecordExportError::Failed(err.message()))?;
        let sized = if frame.width != out_w || frame.height != out_h {
            resize_rgba(&frame, out_w, out_h)
                .map_err(|err| RecordExportError::Failed(err.user_message()))?
        } else {
            frame
        };
        let rel_ts = if step == 0 {
            0
        } else {
            clip.frame_start_ms(index).saturating_sub(trim_start)
        };
        enc.push(&sized, rel_ts)
            .map_err(|err| RecordExportError::Failed(err.user_message()))?;
        pushed += 1;
        on_progress(((step + 1) as f32 / selected_count as f32 * 0.92).clamp(0.0, 0.92));
    }

    if cancel.load(Ordering::Relaxed) {
        drop(enc);
        let _ = std::fs::remove_file(&temp_encoded);
        return Err(RecordExportError::Cancelled);
    }

    let trimmed_duration = trim_end.saturating_sub(trim_start).max(1);
    enc.finish(trimmed_duration)
        .map_err(|err| RecordExportError::Failed(err.user_message()))?;

    let move_result = copy_output_atomic_keep_temp(&temp_encoded, target);
    drop(temp_cleanup);
    move_result.map_err(RecordExportError::Failed)?;
    on_progress(1.0);
    Ok(RecordExportOutcome {
        width: out_w,
        height: out_h,
        frame_count: pushed,
        duration_ms: trimmed_duration,
        reencoded: true,
    })
}

/// 原子写盘:复制到同目录临时文件再改名;任一步失败都清理目标目录的半成品
/// 并保留录制临时文件。成功后删除录制临时文件。
pub fn move_output_atomic(output: &RecordingOutput, path: &Path) -> Result<(), String> {
    let partial = partial_path(path);
    if let Err(error) = std::fs::copy(&output.temp_path, &partial) {
        let _ = std::fs::remove_file(&partial);
        log::warn!("record save failed kind=io");
        return Err(save_error(path, &output.temp_path, &error));
    }
    if let Err(error) = std::fs::rename(&partial, path) {
        let _ = std::fs::remove_file(&partial);
        log::warn!("record save failed kind=io");
        return Err(save_error(path, &output.temp_path, &error));
    }
    let _ = std::fs::remove_file(&output.temp_path);
    log::info!(
        "record saved format={} frames={} duration_ms={}",
        output.format.extension(),
        output.frame_count,
        output.duration_ms
    );
    Ok(())
}

fn save_error(path: &Path, temp_path: &Path, error: &std::io::Error) -> String {
    i18n::tp(
        "error.record.save_to_path",
        &[
            ("path", &path.display().to_string()),
            ("temp", &temp_path.display().to_string()),
            ("error", &error.to_string()),
        ],
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn sample_output(dir: &Path, format: RecordFormat) -> RecordingOutput {
        let temp_path = dir.join(format!("recording.{}", format.extension()));
        fs::write(&temp_path, b"recorded-bytes").expect("temp file");
        RecordingOutput {
            format,
            temp_path,
            width: 320,
            height: 200,
            frame_count: 12,
            duration_ms: 1200,
            fps: 15,
            auto_stopped: false,
            interrupted: None,
        }
    }

    #[test]
    fn discard_removes_the_temp_file_and_leaves_the_save_directory_empty() {
        let root =
            std::env::temp_dir().join(format!("cropmark-record-fidelity-{}", std::process::id()));
        let save_dir = root.join("saved");
        let temp_dir = root.join("temp");
        fs::create_dir_all(&save_dir).expect("save dir");
        fs::create_dir_all(&temp_dir).expect("temp dir");
        let output = sample_output(&temp_dir, RecordFormat::Mp4);
        assert!(
            save_dir.read_dir().expect("read save").next().is_none(),
            "save directory must stay empty before an explicit save"
        );
        discard_recording(&output);
        assert!(
            !output.temp_path.exists(),
            "discard must delete the temp file"
        );
        assert!(
            save_dir.read_dir().expect("read save").next().is_none(),
            "discard must not leave a file in the save directory"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn resolve_target_keeps_matching_extensions_and_appends_others() {
        assert_eq!(
            resolve_recording_target(PathBuf::from("clip.gif"), RecordFormat::Gif),
            PathBuf::from("clip.gif")
        );
        assert_eq!(
            resolve_recording_target(PathBuf::from("clip.MP4"), RecordFormat::Mp4),
            PathBuf::from("clip.MP4")
        );
        assert_eq!(
            resolve_recording_target(PathBuf::from("clip"), RecordFormat::Webp),
            PathBuf::from("clip.webp")
        );
        assert_eq!(
            resolve_recording_target(PathBuf::from("clip.mov"), RecordFormat::Mp4),
            PathBuf::from("clip.mov.mp4")
        );
        // 其它录制格式的扩展名不能保留:保存时不转码,内容与扩展名必须一致。
        assert_eq!(
            resolve_recording_target(PathBuf::from("clip.gif"), RecordFormat::Mp4),
            PathBuf::from("clip.gif.mp4")
        );
    }

    #[test]
    fn move_output_atomic_writes_target_and_removes_temp() {
        let dir = std::env::temp_dir().join(format!("cropmark-record-save-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let output = sample_output(&dir, RecordFormat::Gif);
        let target = dir.join("kept.gif");
        move_output_atomic(&output, &target).expect("save");
        assert_eq!(fs::read(&target).unwrap(), b"recorded-bytes");
        assert!(!output.temp_path.exists(), "temp file must be removed");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn move_output_atomic_reports_localized_error_and_keeps_temp() {
        let dir =
            std::env::temp_dir().join(format!("cropmark-record-save-fail-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let output = sample_output(&dir, RecordFormat::Mp4);
        let unwritable = dir.join("missing-subdir").join("clip.mp4");
        let error = move_output_atomic(&output, &unwritable).unwrap_err();
        assert!(error.contains("无法保存"), "got {error}");
        assert!(error.contains("missing-subdir"), "got {error}");
        assert!(
            error.contains(&output.temp_path.display().to_string()),
            "error must point to the kept recording: {error}"
        );
        assert!(error.contains("不会自动删除"), "got {error}");
        assert!(
            output.temp_path.exists(),
            "failed save must keep the recording temp file"
        );
        assert!(!partial_path(&unwritable).exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn discard_recording_removes_temp_file() {
        let dir = std::env::temp_dir().join(format!("cropmark-record-drop-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let output = sample_output(&dir, RecordFormat::Webp);
        discard_recording(&output);
        assert!(!output.temp_path.exists());
        let _ = fs::remove_dir_all(&dir);
    }

    /// 保存失败的产物登记后:临时文件保持不删除、可被列出与取出,只有显式
    /// 丢弃才删除。该接口供后续录制 HUD 提供重试与清理。
    #[test]
    fn pending_recordings_stay_listed_and_on_disk_until_discarded() {
        let dir =
            std::env::temp_dir().join(format!("cropmark-record-pending-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let output = sample_output(&dir, RecordFormat::Gif);
        keep_pending_recording(output.clone());
        keep_pending_recording(output.clone());
        assert_eq!(
            pending_recordings()
                .iter()
                .filter(|item| item.temp_path == output.temp_path)
                .count(),
            1,
            "re-registering the same temp file must keep a single pending entry"
        );
        assert!(output.temp_path.exists(), "kept file must remain on disk");
        let taken = take_pending_recordings();
        assert!(
            taken.iter().any(|item| item.temp_path == output.temp_path),
            "take must hand the kept recording to the retry/cleanup consumer"
        );
        discard_recording(&output);
        assert!(
            !output.temp_path.exists(),
            "explicit discard must remove the kept file"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    /// HUD 的重试入口按临时文件路径取单个待处理项:取到后可重试;
    /// 取消/再次失败时放回、成功后不再出现;未知路径明确返回 None。
    #[test]
    fn remove_pending_recording_takes_by_exact_path_and_returns_it_again() {
        let dir =
            std::env::temp_dir().join(format!("cropmark-record-remove-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let output = sample_output(&dir, RecordFormat::Mp4);
        assert!(
            remove_pending_recording(&output.temp_path).is_none(),
            "unregistered path must miss"
        );
        keep_pending_recording(output.clone());
        let taken = remove_pending_recording(&output.temp_path)
            .expect("registered path must be handed to the retry consumer");
        assert_eq!(taken.temp_path, output.temp_path);
        assert!(
            remove_pending_recording(&output.temp_path).is_none(),
            "a taken entry must not be handed out twice"
        );
        // 重试取消/失败路径放回后仍可再次取出。
        keep_pending_recording(output.clone());
        assert!(remove_pending_recording(&output.temp_path).is_some());
        let _ = fs::remove_dir_all(&dir);
    }

    /// 启动清理:只回收带录制前缀且超过保留窗口的孤儿文件;最近的文件
    /// (可能属于仍在运行的实例或用户正按提示抢救)与无关文件保持不动。
    #[test]
    fn stale_recording_temp_files_are_swept_only_after_the_retention_window() {
        let dir =
            std::env::temp_dir().join(format!("cropmark-record-sweep-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let now = SystemTime::now();
        let stale = dir.join(format!("{TEMP_FILE_PREFIX}1-100-0.mp4"));
        let fresh = dir.join(format!("{TEMP_FILE_PREFIX}2-200-0.gif"));
        let unrelated = dir.join("cropmark-hud-pending.webp");
        for path in [&stale, &fresh, &unrelated] {
            fs::write(path, b"recorded-bytes").expect("temp file");
        }
        fs::File::options()
            .write(true)
            .open(&stale)
            .expect("stale file")
            .set_modified(now - STALE_TEMP_RETENTION - Duration::from_secs(1))
            .expect("backdate stale file");

        let removed = sweep_stale_temp_files(&dir, now, STALE_TEMP_RETENTION);

        assert_eq!(removed, 1, "only the expired recording temp file is swept");
        assert!(!stale.exists());
        assert!(fresh.exists(), "recent temp files must stay for recovery");
        assert!(
            unrelated.exists(),
            "unrelated temp files must stay untouched"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn trimmed_reencode_exports_subset_with_scale_and_keeps_original_temp() {
        let dir = std::env::temp_dir().join(format!("cropmark-trim-export-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        // 构造 6 帧共 600ms 的真实 MP4 临时录像（每帧 100ms）
        let config = RecordConfig {
            format: RecordFormat::Mp4,
            fps: 10,
            quality: ExportQuality::High.value(),
            max_duration_ms: 2_000,
            ..RecordConfig::default()
        };
        let region = RecordRegion::new(0, 0, 80, 60);
        let mut enc = encoder::open(&config, region).expect("mp4 encoder");
        let temp_path = enc.temp_path().to_path_buf();
        for i in 0..6u32 {
            let color = [((i * 40 + 20) % 250) as u8, 120, 200, 255];
            let frame = crate::capture::buffer::Frame {
                width: 80,
                height: 60,
                rgba: color.repeat(80 * 60),
                scale: 1.0,
            };
            enc.push(&frame, u64::from(i) * 100).expect("push");
        }
        enc.finish(600).expect("finish");

        let output = RecordingOutput {
            format: RecordFormat::Mp4,
            temp_path: temp_path.clone(),
            width: 80,
            height: 60,
            frame_count: 6,
            duration_ms: 600,
            fps: 10,
            auto_stopped: false,
            interrupted: None,
        };

        // 1) 取消时立即返回 Cancelled 且原始临时录像完好无损
        let cancel = AtomicBool::new(true);
        let cancelled_target = dir.join("cancelled.mp4");
        let opts = RecordExportOptions {
            trim_start_ms: 100,
            trim_end_ms: 500,
            scale: ExportScale::Percent50,
            quality: ExportQuality::Medium,
            source_quality: ExportQuality::High,
        };
        assert_eq!(
            export_trimmed_recording(&output, &cancelled_target, opts, &cancel, |_| {}),
            Err(RecordExportError::Cancelled)
        );
        assert!(!cancelled_target.exists());
        assert!(temp_path.exists(), "original temp recording must stay intact after cancel");

        // 1b) 编码中途（推完第 1 帧后）取消：不残留中途编码的临时文件且保留原录像。
        let before_mid_cancel: std::collections::HashSet<PathBuf> = fs::read_dir(std::env::temp_dir())
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with("cropmark-recording-") && n.ends_with(".mp4"))
            })
            .collect();
        let mid_cancel = AtomicBool::new(false);
        let mid_target = dir.join("mid-cancelled.mp4");
        assert_eq!(
            export_trimmed_recording(&output, &mid_target, opts, &mid_cancel, |_| {
                mid_cancel.store(true, Ordering::Relaxed);
            }),
            Err(RecordExportError::Cancelled)
        );
        assert!(!mid_target.exists());
        assert!(temp_path.exists(), "original temp recording must remain after mid-stream cancel");
        let after_mid_cancel: std::collections::HashSet<PathBuf> = fs::read_dir(std::env::temp_dir())
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with("cropmark-recording-") && n.ends_with(".mp4"))
            })
            .collect();
        assert_eq!(
            after_mid_cancel.difference(&before_mid_cancel).count(),
            0,
            "mid-stream cancel must not leak temporary encoded mp4 files"
        );

        // 2) 正常裁剪 [100ms, 500ms) 并缩放到 50% (40x30) 导出
        cancel.store(false, Ordering::Relaxed);
        let target = dir.join("trimmed.mp4");
        let mut progress_seen = Vec::new();
        let outcome = export_trimmed_recording(&output, &target, opts, &cancel, |p| {
            progress_seen.push(p);
        })
        .expect("trimmed export");
        assert!(outcome.reencoded);
        assert_eq!((outcome.width, outcome.height), (40, 30));
        assert_eq!(outcome.duration_ms, 400);
        assert!(outcome.frame_count >= 3 && outcome.frame_count <= 5);
        assert!(target.exists());
        assert!(
            temp_path.exists(),
            "original temp recording must stay intact for second trim export"
        );
        assert_eq!(progress_seen.last().copied(), Some(1.0));

        // 校验输出文件是合法可解 MP4 且尺寸与时长准确
        let decoded = VideoClip::open(&target).expect("open trimmed mp4");
        assert_eq!((decoded.width(), decoded.height()), (40, 30));
        assert_eq!(decoded.duration_ms(), 400);

        let _ = fs::remove_file(&temp_path);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn estimate_export_bytes_decreases_with_trim_scale_and_quality() {
        let base = RecordExportOptions::untrimmed(10_000, ExportQuality::High);
        let full = estimate_export_bytes(2_000_000, 10_000, RecordFormat::Gif, base);
        let trimmed = estimate_export_bytes(
            2_000_000,
            10_000,
            RecordFormat::Gif,
            RecordExportOptions {
                trim_start_ms: 2_000,
                trim_end_ms: 8_000,
                ..base
            },
        );
        let scaled = estimate_export_bytes(
            2_000_000,
            10_000,
            RecordFormat::Gif,
            RecordExportOptions {
                scale: ExportScale::Percent50,
                ..base
            },
        );
        let lower_q = estimate_export_bytes(
            2_000_000,
            10_000,
            RecordFormat::Gif,
            RecordExportOptions {
                quality: ExportQuality::Low,
                ..base
            },
        );
        assert!(trimmed < full);
        assert!(scaled < full);
        assert!(lower_q < full);
        assert_eq!(format_file_size(512), "512 B");
        assert_eq!(format_file_size(2048), "2 KB");
        assert_eq!(format_file_size(1_572_864), "1.5 MB");
    }
}
