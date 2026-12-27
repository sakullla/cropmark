use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::annotate::{rasterize, Annotation};
use crate::beautify;
use crate::capture::buffer::{
    downsample_to_logical_1x, encode_jpeg, encode_png_with_scale, encode_webp, Frame,
};
use crate::capture::error::CaptureError;
use crate::filename_template::{self, NameParts};
use crate::hotkeys::CaptureMode;
use crate::i18n;
use crate::settings::ExportFormat;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SaveResult {
    pub saved: bool,
    /// 实际写入格式:由用户输入扩展名推导,供前端更新提示与记忆。
    pub format: ExportFormat,
    /// 已写入文件的完整路径;取消时为 None。
    pub path: Option<String>,
}

impl SaveResult {
    fn cancelled(format: ExportFormat) -> Self {
        Self {
            saved: false,
            format,
            path: None,
        }
    }

    pub fn file_name(&self) -> Option<&str> {
        self.path
            .as_deref()
            .and_then(|path| Path::new(path).file_name())
            .and_then(|name| name.to_str())
    }
}

fn fail(err: CaptureError) -> String {
    let message = err.user_message();
    if message.is_empty() {
        i18n::t("error.capture.export")
    } else {
        message
    }
}

/// 对已取到的预览帧做标注栅格化。帧的读取(会话/宿主状态)留给调用方,
/// 保证核心逻辑与 Tauri 会话解耦。
pub(crate) fn annotated_frame(frame: Frame, annotations: &[Annotation]) -> Result<Frame, String> {
    rasterize(&frame, annotations).map_err(fail)
}

fn encode_for_export(frame: &Frame, format: ExportFormat, quality: u8) -> Result<Vec<u8>, String> {
    let encoded = match format {
        ExportFormat::Png => encode_png_with_scale(frame, frame.scale),
        ExportFormat::Jpeg => encode_jpeg(frame, quality),
        ExportFormat::Webp => encode_webp(frame, quality),
    };
    encoded.map_err(fail)
}

/// 编码并按目标路径写盘:先完整编码,再写入同目录临时文件并改名。
/// 编码失败不会创建目标文件;改名失败会删掉临时文件,不留半成品。
pub(crate) fn write_export(
    path: &Path,
    frame: &Frame,
    format: ExportFormat,
    quality: u8,
) -> Result<(), String> {
    let bytes = encode_for_export(frame, format, quality)?;
    let byte_len = bytes.len();
    let width = frame.width;
    let height = frame.height;
    let partial = partial_path(path);
    std::fs::write(&partial, &bytes).map_err(|error| {
        log::warn!("save failed kind=io");
        save_error(path, &error)
    })?;
    if let Err(error) = std::fs::rename(&partial, path) {
        let _ = std::fs::remove_file(&partial);
        log::warn!("save failed kind=io");
        return Err(save_error(path, &error));
    }
    log::info!(
        "save wrote format={} bytes={byte_len} size={width}x{height}",
        format.extension()
    );
    Ok(())
}

fn save_error(path: &Path, error: &std::io::Error) -> String {
    i18n::tp(
        "error.capture.save_to_path",
        &[
            ("path", &path.display().to_string()),
            ("error", &error.to_string()),
        ],
    )
}

/// 同目录临时文件名(R3):单帧导出与录制保存共用同一原子写盘约定。
pub(crate) fn partial_path(path: &Path) -> PathBuf {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("cropmark");
    path.with_file_name(format!(".{name}.{}.cropmark-part", std::process::id()))
}

/// 预览复制、预览保存与静默保存共用。静默完成的剪贴板写入对帧副本调用
/// 同一个 `beautify::compose_frame`。R9:「套用美化」普通选项关闭时原帧原样返回。
pub(crate) fn compose_output(
    frame: Frame,
    export: &crate::settings::ExportSettings,
) -> Result<Frame, String> {
    if !export.apply_beautify {
        return Ok(frame);
    }
    let options = &export.beautify;
    beautify::compose_frame(frame, true, options).map_err(fail)
}

/// 贴图 / 更新贴图成品合成（R4）：先栅格化标注，开启美化时再套用同一 `compose_output`。
pub(crate) fn compose_pin_frame(
    frame: Frame,
    annotations: &[Annotation],
    export: &crate::settings::ExportSettings,
) -> Result<Frame, String> {
    let rendered = annotated_frame(frame, annotations)?;
    compose_output(rendered, export)
}

/// 高分屏 1× 逻辑分辨率导出缩放（R10）：
/// 开启 `export.export_1x` 且 `frame.scale > 1.0` 时按 Lanczos3 高质量降采样为 1× 逻辑尺寸；
/// 关闭或非高分屏原样返回。
pub(crate) fn apply_export_scale(
    frame: Frame,
    export: &crate::settings::ExportSettings,
) -> Result<Frame, String> {
    if export.export_1x && frame.scale.is_finite() && frame.scale > 1.0 {
        downsample_to_logical_1x(&frame).map_err(fail)
    } else {
        Ok(frame)
    }
}

/// 导出落盘成品统一管线（R10）：先按 `export_1x` 决定是否降采样至 1× 逻辑尺寸，
/// 再按 `apply_beautify` 决定是否套用美化合成。供预览保存、静默保存、贴图保存与快存统一复用。
pub(crate) fn prepare_export_frame(
    frame: Frame,
    export: &crate::settings::ExportSettings,
    apply_beautify: bool,
) -> Result<Frame, String> {
    let scaled = apply_export_scale(frame, export)?;
    if apply_beautify {
        compose_output(scaled, export)
    } else {
        Ok(scaled)
    }
}

/// 模板扩展变量来源元数据（R10）：源应用名、窗口标题与导出成品像素宽高。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExportSourceMeta {
    pub app: Option<String>,
    pub title: Option<String>,
    pub width: Option<u32>,
    pub height: Option<u32>,
}

impl ExportSourceMeta {
    pub fn from_frame(frame: &Frame) -> Self {
        Self {
            app: None,
            title: None,
            width: Some(frame.width),
            height: Some(frame.height),
        }
    }

    pub fn with_source(mut self, app: Option<String>, title: Option<String>) -> Self {
        self.app = app;
        self.title = title;
        self
    }

    pub fn with_dimensions(mut self, width: u32, height: u32) -> Self {
        self.width = Some(width);
        self.height = Some(height);
        self
    }
}

fn build_name_parts(mode: Option<CaptureMode>, meta: Option<&ExportSourceMeta>) -> NameParts {
    let mode_token = mode.map(capture_mode_token).unwrap_or("region");
    let mut parts = NameParts::now(mode_token);
    if let Some(meta) = meta {
        parts = parts.with_source(meta.app.as_deref(), meta.title.as_deref());
        if let (Some(w), Some(h)) = (meta.width, meta.height) {
            parts = parts.with_dimensions(w, h);
        }
    }
    parts
}

/// 预览保存、静默保存与贴图保存统一复用文件名模板（R10）；均不覆盖已有文件。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileNaming {
    Preview,
    Quiet,
    Pin,
}

/// 保存对话框默认文件名:本地时间戳,避免每次都叫 `cropmark.png` 互相覆盖。
/// 形态对齐 Snipaste / ShareX / Flameshot:`Cropmark_2026-09-20_21-45-12.png`。
pub fn default_capture_file_name(extension: &str) -> String {
    format!(
        "Cropmark_{}.{}",
        filename_template::local_stamp(),
        extension
    )
}

pub fn default_pin_file_name() -> String {
    default_pin_file_name_with_ext("png")
}

pub fn default_pin_file_name_with_ext(extension: &str) -> String {
    format!(
        "Cropmark_pin_{}.{}",
        filename_template::local_stamp(),
        extension
    )
}

/// `{mode}` 的稳定英文 token。长截图是 `long`,不是 serde 的 `longcapture`。
/// R3:录屏产物不进入截图历史,`record` 仅作为模式命名兜底(历史不认该 token)。
pub fn capture_mode_token(mode: CaptureMode) -> &'static str {
    match mode {
        CaptureMode::Region => "region",
        CaptureMode::Window => "window",
        CaptureMode::Fullscreen => "fullscreen",
        CaptureMode::LongCapture => "long",
        CaptureMode::Recording => "record",
    }
}

/// 返回模板展开后的相对路径（允许安全 `/` 子目录，拒绝绝对路径与 `..` 穿越）。
pub(crate) fn suggested_relative_path(
    directory: Option<&Path>,
    export: &crate::settings::ExportSettings,
    mode: Option<CaptureMode>,
    naming: FileNaming,
    meta: Option<&ExportSourceMeta>,
    extension: &str,
) -> String {
    if !export.use_filename_template {
        let fallback = if naming == FileNaming::Pin {
            default_pin_file_name_with_ext(extension)
        } else {
            default_capture_file_name(extension)
        };
        return uniquify_suggested_name(directory, &fallback);
    }
    let parts = build_name_parts(mode, meta);
    filename_template::suggest_with(
        directory,
        true,
        &export.filename_template,
        &parts,
        extension,
    )
}

/// 返回供保存对话框 `set_file_name` 使用的纯文件名（不含相对子目录前缀）。
/// R10：预览保存、静默保存与贴图保存统一复用 `export.use_filename_template`。
pub(crate) fn suggested_file_name(
    export: &crate::settings::ExportSettings,
    mode: Option<CaptureMode>,
    naming: FileNaming,
    extension: &str,
) -> String {
    suggested_file_name_with_meta(export, mode, naming, None, extension)
}

/// 带源窗口/尺寸元数据的保存对话框默认文件名（自动剥离相对子目录前缀，避免对话框拒绝 `/`）。
pub(crate) fn suggested_file_name_with_meta(
    export: &crate::settings::ExportSettings,
    mode: Option<CaptureMode>,
    naming: FileNaming,
    meta: Option<&ExportSourceMeta>,
    extension: &str,
) -> String {
    let relative = suggested_relative_path(
        export.existing_directory(),
        export,
        mode,
        naming,
        meta,
        extension,
    );
    relative
        .rsplit('/')
        .next()
        .filter(|name| !name.is_empty())
        .unwrap_or(&relative)
        .to_string()
}

/// 解析保存对话框的起始目录与默认文件名：若模板含相对子目录且基目录存在，
/// 自动在基目录下安全创建相对子目录并返回该子目录作为对话框起始位置。
#[allow(dead_code)]
pub(crate) fn suggested_dialog_target(
    export: &crate::settings::ExportSettings,
    mode: Option<CaptureMode>,
    naming: FileNaming,
    meta: Option<&ExportSourceMeta>,
    extension: &str,
) -> (Option<PathBuf>, String) {
    let base = export.existing_directory();
    let relative = suggested_relative_path(base, export, mode, naming, meta, extension);
    if let Some(base_dir) = base {
        if let Some(joined) = filename_template::safe_join_relative(base_dir, &relative) {
            if let Some(parent) = joined.parent() {
                if parent != base_dir {
                    let _ = std::fs::create_dir_all(parent);
                }
                if parent.is_dir() {
                    let leaf = joined
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| default_capture_file_name(extension));
                    return (Some(parent.to_path_buf()), leaf);
                }
            }
        }
    }
    let leaf = relative
        .rsplit('/')
        .next()
        .filter(|name| !name.is_empty())
        .unwrap_or(&relative)
        .to_string();
    (base.map(Path::to_path_buf), leaf)
}

fn uniquify_suggested_name(directory: Option<&Path>, file_name: &str) -> String {
    let Some(dir) = directory else {
        return file_name.to_string();
    };
    filename_template::unique_path(&dir.join(file_name))
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| file_name.to_string())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuickSaveOutcome {
    pub path: PathBuf,
    pub name: String,
    pub format: ExportFormat,
}

/// 确定一键快存的目标目录：
/// - 优先使用用户显式配置的 `export.save_dir`，其次回退到记忆目录 `export.last_dir`；
///   若已配置但目录不存在，返回明确错误（不静默改写到未知位置）。
/// - 均未配置时回退到系统图片目录（缺省回退桌面或应用数据目录下的 `captures`）。
pub fn resolve_quick_save_dir(export: &crate::settings::ExportSettings) -> Result<PathBuf, String> {
    if let Some(configured) = export.effective_configured_dir() {
        let dir = PathBuf::from(configured);
        if dir.is_dir() {
            return Ok(dir);
        }
        return Err(i18n::tp(
            "error.capture.quick_save_dir_missing",
            &[("path", &dir.display().to_string())],
        ));
    }
    default_quick_save_dir()
}

/// 预览系统默认的保存目录（只读，不创建目录），供设置页展示当前实际回退路径。
pub fn default_save_dir_preview() -> PathBuf {
    if let Some(home) = std::env::var_os("HOME")
        .filter(|value| !value.is_empty())
        .or_else(|| std::env::var_os("USERPROFILE").filter(|value| !value.is_empty()))
        .map(PathBuf::from)
    {
        for candidate in [home.join("Pictures"), home.join("Desktop")] {
            if candidate.is_dir() {
                return candidate;
            }
        }
    }
    crate::context::get()
        .map(|ctx| ctx.paths.data_dir.join("captures"))
        .unwrap_or_else(|| crate::paths::AppPaths::platform().data_dir.join("captures"))
}

fn default_quick_save_dir() -> Result<PathBuf, String> {
    let candidate = default_save_dir_preview();
    if candidate.is_dir() {
        return Ok(candidate);
    }
    std::fs::create_dir_all(&candidate).map_err(|error| save_error(&candidate, &error))?;
    Ok(candidate)
}

/// 一键快存（R2/R10）：按默认目录 + 格式/质量 + 1× 逻辑缩放 + 文件名模板（含安全相对子目录自动建盘）
/// 自动避重名静默写盘，不弹出保存框。
pub fn quick_save_frame(
    frame: Frame,
    export: &crate::settings::ExportSettings,
    mode: Option<CaptureMode>,
    apply_beautify: bool,
) -> Result<QuickSaveOutcome, String> {
    let dir = resolve_quick_save_dir(export)?;
    quick_save_frame_to_dir_with_meta(frame, export, mode, None, apply_beautify, &dir)
}

/// 带源窗口元信息的一键快存（支持 `{app}` / `{title}` / `{width}` / `{height}` 与相对子目录）。
#[allow(dead_code)]
pub fn quick_save_frame_with_meta(
    frame: Frame,
    export: &crate::settings::ExportSettings,
    mode: Option<CaptureMode>,
    meta: Option<&ExportSourceMeta>,
    apply_beautify: bool,
) -> Result<QuickSaveOutcome, String> {
    let dir = resolve_quick_save_dir(export)?;
    quick_save_frame_to_dir_with_meta(frame, export, mode, meta, apply_beautify, &dir)
}

/// 指定目录的一键快存核心实现（自动避重名，便于单元测试与可控调用）。
pub fn quick_save_frame_to_dir(
    frame: Frame,
    export: &crate::settings::ExportSettings,
    mode: Option<CaptureMode>,
    apply_beautify: bool,
    dir: &Path,
) -> Result<QuickSaveOutcome, String> {
    quick_save_frame_to_dir_with_meta(frame, export, mode, None, apply_beautify, dir)
}

/// 指定目录 + 源窗口元数据的一键快存核心实现（R10）：
/// - 应用 `export_1x` 降采样与可选美化，并将实际成品尺寸写入 `{width}`/`{height}`；
/// - 允许相对 `/` 子目录并仅在 `safe_join_relative(dir, ...)` 校验通过后自动建盘；
/// - 严格拒绝绝对路径与 `..` 路径穿越，绝不越界写盘。
pub fn quick_save_frame_to_dir_with_meta(
    frame: Frame,
    export: &crate::settings::ExportSettings,
    mode: Option<CaptureMode>,
    meta: Option<&ExportSourceMeta>,
    apply_beautify: bool,
    dir: &Path,
) -> Result<QuickSaveOutcome, String> {
    if !dir.is_dir() {
        return Err(i18n::tp(
            "error.capture.quick_save_dir_missing",
            &[("path", &dir.display().to_string())],
        ));
    }
    let output = prepare_export_frame(frame, export, apply_beautify)?;
    let format = export.last_format;
    let ext = format.extension();
    let effective_meta = ExportSourceMeta {
        app: meta.and_then(|m| m.app.clone()),
        title: meta.and_then(|m| m.title.clone()),
        width: Some(output.width),
        height: Some(output.height),
    };
    let relative = suggested_relative_path(
        Some(dir),
        export,
        mode,
        FileNaming::Preview,
        Some(&effective_meta),
        ext,
    );
    let target = filename_template::safe_join_relative(dir, &relative)
        .unwrap_or_else(|| dir.join(default_capture_file_name(ext)));
    if let Some(parent) = target.parent() {
        if parent != dir {
            std::fs::create_dir_all(parent).map_err(|error| save_error(parent, &error))?;
        }
    }
    let path = filename_template::unique_path(&target);
    write_export(&path, &output, format, export.quality.value())?;
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| default_capture_file_name(ext));
    Ok(QuickSaveOutcome { path, name, format })
}

/// 用户输入路径 → 实际保存路径与格式(R3):已知扩展名以用户输入为准
/// (`jpg`/`jpeg` 都是 JPEG);缺失或未知扩展名回退上次格式并补全规范
/// 后缀,避免写出扩展名与内容不符的文件。
pub fn resolve_target(path: PathBuf, fallback: ExportFormat) -> (PathBuf, ExportFormat) {
    let extension = path
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or_default();
    if let Some(format) = ExportFormat::from_extension(extension) {
        return (path, format);
    }
    if extension.is_empty() {
        let mut adjusted = path;
        adjusted.set_extension(fallback.extension());
        return (adjusted, fallback);
    }
    let mut adjusted = path;
    let name = adjusted
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "cropmark".into());
    adjusted.set_file_name(format!("{name}.{}", fallback.extension()));
    (adjusted, fallback)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capture::buffer::{accept_buffer, decode_png, Frame, RawBuffer};

    fn solid(width: u32, height: u32, color: [u8; 4]) -> Frame {
        let mut bytes = Vec::with_capacity((width * height * 4) as usize);
        for _ in 0..width * height {
            bytes.extend_from_slice(&color);
        }
        accept_buffer(RawBuffer::ready(width, height, bytes)).unwrap()
    }

    #[test]
    fn export_target_resolution_atomic_write_formats_and_quicksave_collisions() {
        assert_eq!(
            resolve_target(PathBuf::from("shot.JPG"), ExportFormat::Png),
            (PathBuf::from("shot.JPG"), ExportFormat::Jpeg)
        );
        assert_eq!(
            resolve_target(PathBuf::from("shot.v2"), ExportFormat::Webp),
            (PathBuf::from("shot.v2.webp"), ExportFormat::Webp)
        );
        assert_eq!(
            resolve_target(PathBuf::from("shot."), ExportFormat::Png),
            (PathBuf::from("shot.png"), ExportFormat::Png)
        );
        assert_eq!(capture_mode_token(CaptureMode::LongCapture), "long");
        let name = default_capture_file_name("png");
        assert!(name.starts_with("Cropmark_") && name.ends_with(".png"));

        let dir = tempfile::tempdir().unwrap();
        let frame = solid(32, 24, [30, 120, 200, 255]);

        let png_path = dir.path().join("shot.png");
        write_export(&png_path, &frame, ExportFormat::Png, 90).unwrap();
        assert_eq!(decode_png(&std::fs::read(&png_path).unwrap()).unwrap().rgba, frame.rgba);
        let second_frame = solid(8, 8, [220, 40, 10, 255]);
        write_export(&png_path, &second_frame, ExportFormat::Png, 90).unwrap();
        assert_eq!(&decode_png(&std::fs::read(&png_path).unwrap()).unwrap().rgba[0..4], &[220, 40, 10, 255]);
        assert!(!dir.path().join("shot (1).png").exists());

        let jpg_path = dir.path().join("shot.jpg");
        write_export(&jpg_path, &frame, ExportFormat::Jpeg, 80).unwrap();
        assert!(image::load_from_memory(&std::fs::read(&jpg_path).unwrap()).is_ok());

        let webp_path = dir.path().join("shot.webp");
        write_export(&webp_path, &frame, ExportFormat::Webp, 80).unwrap();
        assert!(webp::Decoder::new(&std::fs::read(&webp_path).unwrap()).decode().is_some());

        let unwritable = dir.path().join("missing-subdir").join("shot.png");
        let error = write_export(&unwritable, &frame, ExportFormat::Png, 90).unwrap_err();
        assert!(error.contains("无法保存到"), "got {error}");

        let fixed = dir.path().join("fixed");
        let last = dir.path().join("last");
        std::fs::create_dir_all(&fixed).unwrap();
        std::fs::create_dir_all(&last).unwrap();
        let export = crate::settings::ExportSettings {
            last_format: ExportFormat::Png,
            save_dir: Some(fixed.to_string_lossy().into_owned()),
            last_dir: Some(last.to_string_lossy().into_owned()),
            use_filename_template: true,
            filename_template: "shot_{mode}".into(),
            ..Default::default()
        };
        let first_qs = quick_save_frame(solid(12, 8, [1, 2, 3, 255]), &export, Some(CaptureMode::Window), false).unwrap();
        let second_qs = quick_save_frame(solid(12, 8, [4, 5, 6, 255]), &export, Some(CaptureMode::Window), false).unwrap();
        assert_eq!(first_qs.name, "shot_window.png");
        assert_eq!(first_qs.path.parent(), Some(fixed.as_path()));
        assert_ne!(second_qs.path, first_qs.path);
        assert_eq!(std::fs::read_dir(&last).unwrap().count(), 0);

        let broken = crate::settings::ExportSettings {
            save_dir: Some(dir.path().join("missing").to_string_lossy().into_owned()),
            last_dir: Some(last.to_string_lossy().into_owned()),
            ..Default::default()
        };
        assert!(resolve_quick_save_dir(&broken).is_err());

        let mut pin_export = crate::settings::ExportSettings {
            apply_beautify: false,
            beautify: crate::beautify::BeautifyOptions {
                preset: "ink".into(),
                padding: 10,
                radius: 6,
                shadow: false,
                ..Default::default()
            },
            ..Default::default()
        };
        let raw_pin = compose_pin_frame(solid(24, 16, [10, 80, 200, 255]), &[], &pin_export).unwrap();
        assert_eq!((raw_pin.width, raw_pin.height), (24, 16));
        pin_export.apply_beautify = true;
        let beautified_pin = compose_pin_frame(solid(24, 16, [10, 80, 200, 255]), &[], &pin_export).unwrap();
        assert_eq!((beautified_pin.width, beautified_pin.height), (44, 36));
    }

    #[test]
    fn export_1x_downscale_relative_subdir_creation_and_unified_naming() {
        let dir = tempfile::tempdir().unwrap();

        // 1. 2x Retina 800x600 with export_1x=true -> 400x300; export_1x=false -> 800x600
        let mut retina = solid(80, 60, [20, 120, 220, 255]);
        retina.scale = 2.0;

        let export_1x = crate::settings::ExportSettings {
            last_format: ExportFormat::Png,
            use_filename_template: true,
            filename_template: "{date}/{app}_{width}x{height}_{seq}".into(),
            export_1x: true,
            ..Default::default()
        };
        let meta = ExportSourceMeta::default()
            .with_source(Some("Safari".into()), Some("Docs".into()));

        let out_1x = quick_save_frame_to_dir_with_meta(
            retina.clone(),
            &export_1x,
            Some(CaptureMode::Window),
            Some(&meta),
            false,
            dir.path(),
        )
        .expect("quick save 1x with subdir");
        assert!(out_1x.path.is_file());
        assert_ne!(out_1x.path.parent(), Some(dir.path()), "must create date subdir");
        assert!(out_1x.path.starts_with(dir.path()));
        assert_eq!(out_1x.name, "Safari_40x30_1.png");
        let decoded_1x = decode_png(&std::fs::read(&out_1x.path).unwrap()).unwrap();
        assert_eq!((decoded_1x.width, decoded_1x.height), (40, 30));

        // Second save increments {seq} inside the same auto-created subdir
        let out_1x_second = quick_save_frame_to_dir_with_meta(
            retina.clone(),
            &export_1x,
            Some(CaptureMode::Window),
            Some(&meta),
            false,
            dir.path(),
        )
        .expect("second save");
        assert_eq!(out_1x_second.name, "Safari_40x30_2.png");

        // export_1x = false preserves full 2x physical dimensions (80x60)
        let export_2x = crate::settings::ExportSettings {
            export_1x: false,
            ..export_1x.clone()
        };
        let out_2x = quick_save_frame_to_dir_with_meta(
            retina,
            &export_2x,
            Some(CaptureMode::Window),
            Some(&meta),
            false,
            dir.path(),
        )
        .expect("quick save 2x");
        assert_eq!(out_2x.name, "Safari_80x60_1.png");
        let decoded_2x = decode_png(&std::fs::read(&out_2x.path).unwrap()).unwrap();
        assert_eq!((decoded_2x.width, decoded_2x.height), (80, 60));

        // 2. Traversal / absolute template safely falls back inside base dir
        let bad_export = crate::settings::ExportSettings {
            use_filename_template: true,
            filename_template: "../escape/evil".into(),
            ..Default::default()
        };
        let safe_out = quick_save_frame_to_dir(
            solid(10, 10, [1, 2, 3, 255]),
            &bad_export,
            Some(CaptureMode::Region),
            false,
            dir.path(),
        )
        .expect("fallback inside dir");
        assert_eq!(safe_out.path.parent(), Some(dir.path()));

        // 3. Quiet, Preview, and Pin naming all honor use_filename_template and strip subdirs for dialogs
        let quiet_name = suggested_file_name(&export_1x, Some(CaptureMode::Region), FileNaming::Quiet, "png");
        let preview_name = suggested_file_name(&export_1x, Some(CaptureMode::Region), FileNaming::Preview, "png");
        let pin_name = suggested_file_name(&export_1x, None, FileNaming::Pin, "png");
        for name in [&quiet_name, &preview_name, &pin_name] {
            assert!(!name.contains('/'), "dialog filename must not contain '/': {name}");
            assert!(name.ends_with(".png"), "expected .png: {name}");
            assert!(name.contains("Cropmark_"), "expected template applied: {name}");
        }
    }
}
