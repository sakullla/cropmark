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

/// 导出倍速档位（用于制作快进教程或慢动作故障复现）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ExportSpeed {
    Half,
    #[default]
    Normal,
    Fast1_5,
    Double,
}

impl ExportSpeed {
    pub const ALL: [Self; 4] = [Self::Half, Self::Normal, Self::Fast1_5, Self::Double];

    pub fn factor(self) -> f64 {
        match self {
            Self::Half => 0.5,
            Self::Normal => 1.0,
            Self::Fast1_5 => 1.5,
            Self::Double => 2.0,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Half => "0.5×",
            Self::Normal => "1×",
            Self::Fast1_5 => "1.5×",
            Self::Double => "2×",
        }
    }
}

/// 录屏裁剪/缩放/画质/倍速/降帧/跨格式导出参数（R7/R9）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecordExportOptions {
    pub trim_start_ms: u64,
    pub trim_end_ms: u64,
    pub scale: ExportScale,
    pub quality: ExportQuality,
    /// 原始录屏采集时使用的质量档位（用于判定是否可走零重编码直拷路径与估算体积）。
    pub source_quality: ExportQuality,
    /// 目标导出格式（R9）：`None` 或与录制源格式一致时保持原格式；
    /// 源为 MP4 时支持按当前裁剪区间与缩放比例离线跨格式导出为 GIF 或动画 WebP。
    pub target_format: Option<RecordFormat>,
    /// 导出倍速（默认 1×；非 1× 时按比例缩放帧时间戳并重编码）。
    pub speed: ExportSpeed,
    /// 目标导出帧率上限（例如 30fps MP4 转 GIF/WebP 时降采样至 10/15fps 以大幅缩减体积）。
    pub target_fps: Option<u32>,
}

impl RecordExportOptions {
    pub fn untrimmed(duration_ms: u64, quality: ExportQuality) -> Self {
        Self {
            trim_start_ms: 0,
            trim_end_ms: duration_ms.max(1),
            scale: ExportScale::Original,
            quality,
            source_quality: quality,
            target_format: None,
            speed: ExportSpeed::Normal,
            target_fps: None,
        }
    }

    pub fn resolved_format(&self, source_format: RecordFormat) -> RecordFormat {
        self.target_format.unwrap_or(source_format)
    }

    pub fn needs_reencode(&self, total_duration_ms: u64) -> bool {
        let trimmed = self.trim_start_ms > 0 || self.trim_end_ms < total_duration_ms;
        trimmed
            || self.scale != ExportScale::Original
            || self.quality != self.source_quality
            || self.speed != ExportSpeed::Normal
            || self.target_fps.is_some()
    }

    pub fn needs_reencode_for(&self, source_format: RecordFormat, total_duration_ms: u64) -> bool {
        let cross_format = self.resolved_format(source_format) != source_format;
        cross_format || self.needs_reencode(total_duration_ms)
    }
}

/// 流式裁剪重编码导出的成功结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordExportOutcome {
    pub format: RecordFormat,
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
    let target_format = options.resolved_format(format);
    let src_q = quality_size_factor(format, options.source_quality).max(0.1);
    let dst_q = quality_size_factor(target_format, options.quality);
    let format_ratio = match (format, target_format) {
        (RecordFormat::Mp4, RecordFormat::Gif) => 2.2,
        (RecordFormat::Mp4, RecordFormat::Webp) => 1.25,
        _ => 1.0,
    };
    let quality_ratio = (dst_q / src_q) * format_ratio;
    let fps_ratio = match options.target_fps {
        Some(dst_fps) if dst_fps > 0 && dst_fps < 30 => (f64::from(dst_fps) / 30.0).powf(0.75),
        _ => 1.0,
    };
    let speed_ratio = match options.speed {
        ExportSpeed::Half => 1.1,
        ExportSpeed::Normal => 1.0,
        ExportSpeed::Fast1_5 => 0.9,
        ExportSpeed::Double => 0.85,
    };
    ((source_bytes as f64) * time_ratio * scale_ratio * quality_ratio * fps_ratio * speed_ratio)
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
    on_progress: impl FnMut(f32),
) -> Result<RecordExportOutcome, RecordExportError> {
    export_trimmed_recording_inner(output, target, options, cancel, on_progress, |_| {})
}

fn export_trimmed_recording_inner(
    output: &RecordingOutput,
    target: &Path,
    options: RecordExportOptions,
    cancel: &AtomicBool,
    mut on_progress: impl FnMut(f32),
    mut on_temp_created: impl FnMut(&Path),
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
    let target_format = effective.resolved_format(output.format);
    if !effective.needs_reencode_for(output.format, total_duration) {
        on_progress(0.2);
        copy_output_atomic_keep_temp(&output.temp_path, target)
            .map_err(RecordExportError::Failed)?;
        on_progress(1.0);
        return Ok(RecordExportOutcome {
            format: target_format,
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
        .scaled_dimensions(clip.width(), clip.height(), target_format);
    let reencode_region = RecordRegion::new(0, 0, out_w, out_h);
    let effective_fps = effective
        .target_fps
        .filter(|&fps| fps > 0)
        .map(|fps| fps.min(output.fps.max(1)))
        .unwrap_or_else(|| output.fps.max(1));
    let reencode_config = RecordConfig {
        format: target_format,
        fps: effective_fps,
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
    on_temp_created(&temp_encoded);
    temp_cleanup.0 = Some(temp_encoded.clone());

    let speed_factor = effective.speed.factor().max(0.1);
    let min_frame_gap_ms = effective
        .target_fps
        .filter(|&fps| fps > 0)
        .map(|fps| (1000.0 / f64::from(fps)).round().max(1.0) as u64);
    let mut last_pushed_ts: Option<u64> = None;
    let mut pushed = 0u64;
    for (step, index) in (start_idx..=end_idx).enumerate() {
        if cancel.load(Ordering::Relaxed) {
            drop(enc);
            let _ = std::fs::remove_file(&temp_encoded);
            return Err(RecordExportError::Cancelled);
        }
        let raw_rel_ts = if step == 0 {
            0
        } else {
            clip.frame_start_ms(index).saturating_sub(trim_start)
        };
        let rel_ts = ((raw_rel_ts as f64) / speed_factor).round() as u64;
        // 降帧抽稀：跳过与上一已编码帧间隔不足目标帧间隔的中间帧（首帧与末帧始终保留）。
        if index < end_idx {
            if let (Some(min_gap), Some(prev_ts)) = (min_frame_gap_ms, last_pushed_ts) {
                if rel_ts.saturating_sub(prev_ts) < min_gap {
                    on_progress(((step + 1) as f32 / selected_count as f32 * 0.92).clamp(0.0, 0.92));
                    continue;
                }
            }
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
        let push_ts = match last_pushed_ts {
            Some(prev_ts) => rel_ts.max(prev_ts.saturating_add(1)),
            None => 0,
        };
        enc.push(&sized, push_ts)
            .map_err(|err| RecordExportError::Failed(err.user_message()))?;
        last_pushed_ts = Some(push_ts);
        pushed += 1;
        on_progress(((step + 1) as f32 / selected_count as f32 * 0.92).clamp(0.0, 0.92));
    }

    if cancel.load(Ordering::Relaxed) {
        drop(enc);
        let _ = std::fs::remove_file(&temp_encoded);
        return Err(RecordExportError::Cancelled);
    }

    let trimmed_duration = ((trim_end.saturating_sub(trim_start).max(1) as f64) / speed_factor)
        .round()
        .max(1.0) as u64;
    let final_end_ms = last_pushed_ts
        .map(|ts| trimmed_duration.max(ts.saturating_add(1)))
        .unwrap_or(trimmed_duration);
    enc.finish(final_end_ms)
        .map_err(|err| RecordExportError::Failed(err.user_message()))?;

    let move_result = copy_output_atomic_keep_temp(&temp_encoded, target);
    drop(temp_cleanup);
    move_result.map_err(RecordExportError::Failed)?;
    on_progress(1.0);
    Ok(RecordExportOutcome {
        format: target_format,
        width: out_w,
        height: out_h,
        frame_count: pushed,
        duration_ms: final_end_ms,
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
    use crate::capture::buffer::Frame;
    use crate::ui::video::VideoFormat;

    fn solid_frame(w: u32, h: u32, color: [u8; 4]) -> Frame {
        Frame {
            width: w,
            height: h,
            rgba: color.repeat((w * h) as usize),
            scale: 1.0,
        }
    }

    fn make_mp4_output() -> RecordingOutput {
        let (w, h) = (64, 48);
        let cfg = RecordConfig {
            format: RecordFormat::Mp4,
            fps: 10,
            quality: ExportQuality::High.value(),
            max_duration_ms: 10_000,
            ..RecordConfig::default()
        };
        let mut enc = encoder::open(&cfg, RecordRegion::new(0, 0, w, h)).expect("open mp4");
        let temp_path = enc.temp_path().to_path_buf();
        let colors = [
            [220, 40, 40, 255],
            [40, 200, 60, 255],
            [40, 80, 220, 255],
            [220, 200, 40, 255],
        ];
        for (i, c) in colors.iter().enumerate() {
            enc.push(&solid_frame(w, h, *c), i as u64 * 100)
                .expect("push frame");
        }
        enc.finish(400).expect("finish mp4");
        RecordingOutput {
            format: RecordFormat::Mp4,
            temp_path,
            width: w,
            height: h,
            frame_count: 4,
            duration_ms: 400,
            fps: 10,
            auto_stopped: false,
            interrupted: None,
        }
    }

    #[test]
    fn mp4_cross_format_trimmed_export_to_gif_and_webp() {
        let output = make_mp4_output();
        let dir = tempfile::tempdir().unwrap();
        let cancel = AtomicBool::new(false);

        // 1. Same format untrimmed -> fast copy (no reencode)
        let copy_path = dir.path().join("fast.mp4");
        let fast = export_trimmed_recording(
            &output,
            &copy_path,
            RecordExportOptions::untrimmed(output.duration_ms, ExportQuality::High),
            &cancel,
            |_| {},
        )
        .expect("fast mp4 copy");
        assert!(!fast.reencoded);
        assert_eq!(fast.format, RecordFormat::Mp4);
        assert!(copy_path.is_file());

        // 2. MP4 -> GIF trimmed (100ms..300ms) + 75% scale
        let gif_path = dir.path().join("trimmed.gif");
        let gif_opts = RecordExportOptions {
            trim_start_ms: 100,
            trim_end_ms: 300,
            scale: ExportScale::Percent75,
            quality: ExportQuality::Medium,
            source_quality: ExportQuality::High,
            target_format: Some(RecordFormat::Gif),
            speed: ExportSpeed::Normal,
            target_fps: None,
        };
        let gif_out =
            export_trimmed_recording(&output, &gif_path, gif_opts, &cancel, |_| {}).expect("mp4->gif");
        assert!(gif_out.reencoded);
        assert_eq!(gif_out.format, RecordFormat::Gif);
        assert_eq!((gif_out.width, gif_out.height), (48, 36));
        assert!(gif_out.frame_count >= 1 && gif_out.frame_count < 4);
        let gif_clip = VideoClip::open(&gif_path).expect("decode exported gif");
        assert_eq!(gif_clip.format(), VideoFormat::Gif);
        assert_eq!((gif_clip.width(), gif_clip.height()), (48, 36));

        // 3. MP4 -> WebP trimmed + 50% scale
        let webp_path = dir.path().join("trimmed.webp");
        let webp_opts = RecordExportOptions {
            trim_start_ms: 0,
            trim_end_ms: 300,
            scale: ExportScale::Percent50,
            quality: ExportQuality::High,
            source_quality: ExportQuality::High,
            target_format: Some(RecordFormat::Webp),
            speed: ExportSpeed::Double,
            target_fps: Some(10),
        };
        let webp_out = export_trimmed_recording(&output, &webp_path, webp_opts, &cancel, |_| {})
            .expect("mp4->webp");
        assert!(webp_out.reencoded);
        assert_eq!(webp_out.format, RecordFormat::Webp);
        assert_eq!((webp_out.width, webp_out.height), (32, 24));
        let webp_clip = VideoClip::open(&webp_path).expect("decode exported webp");
        assert_eq!(webp_clip.format(), VideoFormat::Webp);
        assert_eq!((webp_clip.width(), webp_clip.height()), (32, 24));

        // Original MP4 temp file remains intact for further exports
        assert!(output.temp_path.is_file());
        discard_recording(&output);
    }
}
