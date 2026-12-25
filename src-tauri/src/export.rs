use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::annotate::{rasterize, Annotation};
use crate::beautify;
use crate::capture::buffer::{encode_jpeg, encode_png, encode_webp, Frame};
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
        ExportFormat::Png => encode_png(frame),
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

/// 预览保存套用文件名模板;静默保存保持时间戳命名。两者都不覆盖已有文件。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileNaming {
    Preview,
    Quiet,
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
    format!("Cropmark_pin_{}.png", filename_template::local_stamp())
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

pub(crate) fn suggested_file_name(
    export: &crate::settings::ExportSettings,
    mode: Option<CaptureMode>,
    naming: FileNaming,
    extension: &str,
) -> String {
    let template_on = naming == FileNaming::Preview && export.use_filename_template;
    if !template_on {
        return uniquify_suggested_name(
            export.existing_directory(),
            &default_capture_file_name(extension),
        );
    }
    let mode = mode.map(capture_mode_token).unwrap_or("region");
    filename_template::suggest_with(
        export.existing_directory(),
        true,
        &export.filename_template,
        &NameParts::now(mode),
        extension,
    )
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

/// 一键快存（R2）：按默认目录 + 格式/质量 + 文件名模板自动避重名静默写盘，不弹出保存框。
pub fn quick_save_frame(
    frame: Frame,
    export: &crate::settings::ExportSettings,
    mode: Option<CaptureMode>,
    apply_beautify: bool,
) -> Result<QuickSaveOutcome, String> {
    let dir = resolve_quick_save_dir(export)?;
    quick_save_frame_to_dir(frame, export, mode, apply_beautify, &dir)
}

/// 指定目录的一键快存核心实现（自动避重名，便于单元测试与可控调用）。
pub fn quick_save_frame_to_dir(
    frame: Frame,
    export: &crate::settings::ExportSettings,
    mode: Option<CaptureMode>,
    apply_beautify: bool,
    dir: &Path,
) -> Result<QuickSaveOutcome, String> {
    if !dir.is_dir() {
        return Err(i18n::tp(
            "error.capture.quick_save_dir_missing",
            &[("path", &dir.display().to_string())],
        ));
    }
    let format = export.last_format;
    let ext = format.extension();
    let suggested = if export.use_filename_template {
        let mode_token = mode.map(capture_mode_token).unwrap_or("region");
        filename_template::suggest_with(
            Some(dir),
            true,
            &export.filename_template,
            &NameParts::now(mode_token),
            ext,
        )
    } else {
        default_capture_file_name(ext)
    };
    let path = filename_template::unique_path(&dir.join(suggested));
    let output = if apply_beautify {
        compose_output(frame, export)?
    } else {
        frame
    };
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
    use crate::annotate::{exportable, rasterize, Annotation, Point};
    use crate::capture::buffer::{accept_buffer, decode_png, Frame, RawBuffer};

    fn solid(width: u32, height: u32, color: [u8; 4]) -> Frame {
        let mut bytes = Vec::with_capacity((width * height * 4) as usize);
        for _ in 0..width * height {
            bytes.extend_from_slice(&color);
        }
        accept_buffer(RawBuffer::ready(width, height, bytes)).unwrap()
    }

    fn checker(width: u32, height: u32) -> Frame {
        let mut bytes = vec![0u8; (width * height * 4) as usize];
        for y in 0..height {
            for x in 0..width {
                let i = ((y * width + x) * 4) as usize;
                if (x + y) % 2 == 0 {
                    bytes[i..i + 4].copy_from_slice(&[255, 255, 255, 255]);
                } else {
                    bytes[i..i + 4].copy_from_slice(&[0, 0, 0, 255]);
                }
            }
        }
        accept_buffer(RawBuffer::ready(width, height, bytes)).unwrap()
    }

    #[test]
    fn export_png_rasterizes_rect_pixels() {
        let frame = solid(32, 32, [0, 0, 0, 255]);
        let ops = vec![Annotation::Rect {
            x: 4.0,
            y: 4.0,
            width: 20.0,
            height: 12.0,
            color: crate::annotate::DEFAULT_COLOR.into(),
            stroke_width: None,
            filled: false,
            dashed: false,
        }];
        let rendered = rasterize(&frame, &ops).unwrap();
        let png = encode_png(&rendered).unwrap();
        assert!(png.starts_with(&[137, 80, 78, 71]));
        let decoded = decode_png(&png).unwrap();
        let hit = decoded
            .rgba
            .chunks_exact(4)
            .any(|px| px[0] > 180 && px[1] < 90 && px[2] < 110);
        assert!(hit, "exported PNG should contain the rect stroke");
    }

    #[test]
    fn export_png_rasterizes_mosaic_blocks() {
        let frame = checker(16, 16);
        let ops = vec![Annotation::Mosaic {
            x: 0.0,
            y: 0.0,
            width: 16.0,
            height: 16.0,
            block: 4,
        }];
        let png = encode_png(&rasterize(&frame, &ops).unwrap()).unwrap();
        let decoded = decode_png(&png).unwrap();
        let a = &decoded.rgba[0..4];
        let b = &decoded.rgba[4..8];
        assert_eq!(a, b);
        assert_ne!(&decoded.rgba[0..4], &frame.rgba[0..4]);
    }

    #[test]
    fn empty_text_is_excluded_from_exported_pixels() {
        let frame = solid(24, 24, [12, 24, 36, 255]);
        let empty = vec![Annotation::Text {
            x: 3.0,
            y: 3.0,
            text: "   ".into(),
            size: 18.0,
            color: crate::annotate::DEFAULT_COLOR.into(),
            background: false,
        }];
        assert!(exportable(&empty).is_empty());
        let rendered = rasterize(&frame, &empty).unwrap();
        assert_eq!(rendered.rgba, frame.rgba);
        let png = encode_png(&rendered).unwrap();
        let decoded = decode_png(&png).unwrap();
        assert_eq!(decoded.rgba, frame.rgba);
    }

    #[test]
    fn confirmed_text_changes_exported_pixels_when_font_exists() {
        let frame = solid(80, 40, [0, 0, 0, 255]);
        let ops = vec![Annotation::Text {
            x: 6.0,
            y: 4.0,
            text: "Hi".into(),
            size: 22.0,
            color: crate::annotate::DEFAULT_COLOR.into(),
            background: false,
        }];
        if crate::annotate::raster::ui_font().is_none() {
            return;
        }
        let rendered = rasterize(&frame, &ops).unwrap();
        assert_ne!(rendered.rgba, frame.rgba);
    }

    #[test]
    fn default_capture_file_name_uses_local_timestamp() {
        let name = default_capture_file_name("png");
        assert!(name.starts_with("Cropmark_"), "{name}");
        assert!(name.ends_with(".png"), "{name}");
        let stamp = name
            .strip_prefix("Cropmark_")
            .and_then(|rest| rest.strip_suffix(".png"))
            .expect("stamp");
        let (date, time) = stamp.split_once('_').expect("date_time");
        assert_eq!(date.len(), 10, "{date}");
        assert_eq!(time.len(), 8, "{time}");
        assert_eq!(date.chars().filter(|ch| *ch == '-').count(), 2);
        assert_eq!(time.chars().filter(|ch| *ch == '-').count(), 2);
        let pin = default_pin_file_name();
        assert!(pin.starts_with("Cropmark_pin_"));
        assert!(pin.ends_with(".png"));
    }

    #[test]
    fn resolve_target_keeps_known_extensions_and_derives_format() {
        let (path, format) = resolve_target(PathBuf::from("shot.png"), ExportFormat::Jpeg);
        assert_eq!(path, PathBuf::from("shot.png"));
        assert_eq!(format, ExportFormat::Png);

        let (path, format) = resolve_target(PathBuf::from("shot.JPG"), ExportFormat::Png);
        assert_eq!(path, PathBuf::from("shot.JPG"));
        assert_eq!(format, ExportFormat::Jpeg);

        let (path, format) = resolve_target(PathBuf::from("shot.jpeg"), ExportFormat::Png);
        assert_eq!(path, PathBuf::from("shot.jpeg"));
        assert_eq!(format, ExportFormat::Jpeg);

        let (path, format) = resolve_target(PathBuf::from("shot.webp"), ExportFormat::Png);
        assert_eq!(path, PathBuf::from("shot.webp"));
        assert_eq!(format, ExportFormat::Webp);
    }

    #[test]
    fn resolve_target_appends_fallback_extension_when_missing() {
        let (path, format) = resolve_target(PathBuf::from("D:/shots/cropmark"), ExportFormat::Png);
        assert_eq!(path, PathBuf::from("D:/shots/cropmark.png"));
        assert_eq!(format, ExportFormat::Png);

        let (path, format) = resolve_target(PathBuf::from("cropmark"), ExportFormat::Jpeg);
        assert_eq!(path, PathBuf::from("cropmark.jpg"));
        assert_eq!(format, ExportFormat::Jpeg);

        let (path, format) = resolve_target(PathBuf::from("cropmark"), ExportFormat::Webp);
        assert_eq!(path, PathBuf::from("cropmark.webp"));
        assert_eq!(format, ExportFormat::Webp);
    }

    #[test]
    fn resolve_target_keeps_unknown_extension_and_appends_canonical_suffix() {
        let (path, format) = resolve_target(PathBuf::from("shot.v2"), ExportFormat::Jpeg);
        assert_eq!(path, PathBuf::from("shot.v2.jpg"));
        assert_eq!(format, ExportFormat::Jpeg);

        let (path, format) = resolve_target(PathBuf::from("shot."), ExportFormat::Png);
        assert_eq!(path, PathBuf::from("shot.png"));
        assert_eq!(format, ExportFormat::Png);
    }

    #[test]
    fn export_branches_encode_expected_containers_for_each_format() {
        let frame = solid(24, 16, [200, 40, 60, 0]);
        let png = encode_for_export(&frame, ExportFormat::Png, 90).unwrap();
        assert!(png.starts_with(&[137, 80, 78, 71]));
        let jpeg = encode_for_export(&frame, ExportFormat::Jpeg, 90).unwrap();
        assert!(jpeg.starts_with(&[0xFF, 0xD8]));
        let webp = encode_for_export(&frame, ExportFormat::Webp, 90).unwrap();
        assert!(webp.starts_with(b"RIFF") && &webp[8..12] == b"WEBP");
        assert!(!png.is_empty() && !jpeg.is_empty() && !webp.is_empty());
    }

    #[test]
    fn write_export_writes_decodable_files_for_each_format_and_reports_failure() {
        let dir = std::env::temp_dir().join(format!("cropmark-export-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let frame = solid(32, 24, [30, 120, 200, 255]);

        let png_path = dir.join("shot.png");
        write_export(&png_path, &frame, ExportFormat::Png, 90).unwrap();
        let png = std::fs::read(&png_path).unwrap();
        assert!(png.starts_with(&[137, 80, 78, 71]));
        assert_eq!(decode_png(&png).unwrap().rgba, frame.rgba);

        let jpeg_path = dir.join("shot.jpg");
        write_export(&jpeg_path, &frame, ExportFormat::Jpeg, 80).unwrap();
        let jpeg = std::fs::read(&jpeg_path).unwrap();
        assert!(jpeg.starts_with(&[0xFF, 0xD8]));
        assert!(image::load_from_memory(&jpeg).is_ok());

        let webp_path = dir.join("shot.webp");
        write_export(&webp_path, &frame, ExportFormat::Webp, 80).unwrap();
        let webp = std::fs::read(&webp_path).unwrap();
        assert!(webp.starts_with(b"RIFF") && &webp[8..12] == b"WEBP");
        assert!(webp::Decoder::new(&webp).decode().is_some());

        let unwritable = dir.join("missing-subdir").join("shot.png");
        let error = write_export(&unwritable, &frame, ExportFormat::Png, 90).unwrap_err();
        assert!(error.contains("无法保存到"), "got {error}");
        assert!(error.contains("预览仍保留"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn beautified_output_keeps_format_and_quality_and_background_corners() {
        use crate::beautify::BeautifyOptions;
        let frame = checker(48, 32);
        let options = BeautifyOptions {
            preset: "slate".into(),
            padding: 6,
            radius: 4,
            shadow: false,
            ..Default::default()
        };
        let out = crate::beautify::apply(&frame, &options).unwrap();
        assert!(out.width > frame.width && out.height > frame.height);
        let png = encode_for_export(&out, ExportFormat::Png, 90).unwrap();
        let decoded = decode_png(&png).unwrap();
        assert_eq!(decoded.width, out.width);
        assert_eq!(decoded.height, out.height);
        assert_eq!(&decoded.rgba[0..4], &[0x33, 0x41, 0x55, 255]);
        let high = encode_for_export(&out, ExportFormat::Jpeg, 90).unwrap();
        let low = encode_for_export(&out, ExportFormat::Jpeg, 55).unwrap();
        assert!(high.starts_with(&[0xFF, 0xD8]) && low.starts_with(&[0xFF, 0xD8]));
        assert!(
            high.len() > low.len(),
            "quality tiers should change beautified JPEG size: {} vs {}",
            high.len(),
            low.len()
        );
        let webp = encode_for_export(&out, ExportFormat::Webp, 75).unwrap();
        assert!(webp.starts_with(b"RIFF") && &webp[8..12] == b"WEBP");
    }

    #[test]
    fn capture_mode_tokens_match_the_filename_contract() {
        assert_eq!(
            capture_mode_token(crate::hotkeys::CaptureMode::Region),
            "region"
        );
        assert_eq!(
            capture_mode_token(crate::hotkeys::CaptureMode::Window),
            "window"
        );
        assert_eq!(
            capture_mode_token(crate::hotkeys::CaptureMode::Fullscreen),
            "fullscreen"
        );
        assert_eq!(
            capture_mode_token(crate::hotkeys::CaptureMode::LongCapture),
            "long"
        );
    }

    #[test]
    fn arrow_rasterizes_into_frame() {
        let frame = solid(40, 40, [0, 0, 0, 255]);
        let ops = vec![Annotation::Arrow {
            from: Point { x: 4.0, y: 20.0 },
            to: Point { x: 32.0, y: 8.0 },
            color: crate::annotate::DEFAULT_COLOR.into(),
            stroke_width: None,
            bidirectional: false,
            curve_offset: None,
        }];
        let rendered = rasterize(&frame, &ops).unwrap();
        let hit = rendered
            .rgba
            .chunks_exact(4)
            .any(|px| px[0] > 180 && px[1] < 90);
        assert!(hit);
    }

    #[test]
    fn write_export_overwrites_existing_file_without_renaming() {
        let dir = std::env::temp_dir().join(format!("cropmark-overwrite-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("same.png");

        let first = solid(8, 8, [10, 20, 30, 255]);
        write_export(&target, &first, ExportFormat::Png, 90).unwrap();
        let second = solid(8, 8, [220, 40, 10, 255]);
        write_export(&target, &second, ExportFormat::Png, 90).unwrap();

        let decoded = decode_png(&std::fs::read(&target).unwrap()).unwrap();
        assert_eq!(&decoded.rgba[0..4], &[220, 40, 10, 255]);
        assert!(
            !dir.join("same (1).png").exists(),
            "explicit overwrite must not create a (1) sibling"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn quick_save_frame_writes_with_template_and_avoids_collisions() {
        let dir = std::env::temp_dir().join(format!("cropmark-quicksave-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let export = crate::settings::ExportSettings {
            last_format: ExportFormat::Png,
            last_dir: Some(dir.to_string_lossy().into_owned()),
            use_filename_template: true,
            filename_template: "shot_{mode}".into(),
            ..Default::default()
        };
        let first = quick_save_frame(
            solid(12, 8, [1, 2, 3, 255]),
            &export,
            Some(CaptureMode::Window),
            false,
        )
        .unwrap();
        assert_eq!(first.name, "shot_window.png");
        assert!(first.path.is_file());

        let second = quick_save_frame(
            solid(12, 8, [4, 5, 6, 255]),
            &export,
            Some(CaptureMode::Window),
            false,
        )
        .unwrap();
        assert_ne!(second.path, first.path);
        assert!(second.path.is_file());
        assert!(second.name.starts_with("shot_window"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn quick_save_reports_missing_configured_directory() {
        let missing = std::env::temp_dir()
            .join(format!("cropmark-missing-dir-{}", std::process::id()))
            .join("does-not-exist");
        let export = crate::settings::ExportSettings {
            last_dir: Some(missing.to_string_lossy().into_owned()),
            ..Default::default()
        };
        let err = quick_save_frame(solid(4, 4, [0, 0, 0, 255]), &export, None, false).unwrap_err();
        assert!(!err.trim().is_empty());
    }

    #[test]
    fn quick_save_prefers_explicit_save_dir_over_last_dir() {
        let root = std::env::temp_dir().join(format!(
            "cropmark-quicksave-pref-{}",
            std::process::id()
        ));
        let fixed = root.join("fixed");
        let last = root.join("last");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&fixed).unwrap();
        std::fs::create_dir_all(&last).unwrap();

        let export = crate::settings::ExportSettings {
            save_dir: Some(fixed.to_string_lossy().into_owned()),
            last_dir: Some(last.to_string_lossy().into_owned()),
            ..Default::default()
        };
        let outcome = quick_save_frame(solid(8, 8, [12, 34, 56, 255]), &export, None, false)
            .expect("quick save should write to explicit save_dir");
        assert_eq!(outcome.path.parent(), Some(fixed.as_path()));
        assert!(outcome.path.is_file());
        assert_eq!(std::fs::read_dir(&last).unwrap().count(), 0);

        let missing = root.join("missing");
        let broken = crate::settings::ExportSettings {
            save_dir: Some(missing.to_string_lossy().into_owned()),
            last_dir: Some(last.to_string_lossy().into_owned()),
            ..Default::default()
        };
        assert!(
            resolve_quick_save_dir(&broken).is_err(),
            "missing explicit save_dir must error instead of silently falling back to last_dir"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn compose_pin_frame_applies_beautify_when_enabled_and_preserves_raw_when_disabled() {
        let frame = solid(24, 16, [10, 80, 200, 255]);
        let mut export = crate::settings::ExportSettings {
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
        let raw_pin = compose_pin_frame(frame.clone(), &[], &export).unwrap();
        assert_eq!((raw_pin.width, raw_pin.height), (24, 16));

        export.apply_beautify = true;
        let beautified_pin = compose_pin_frame(frame, &[], &export).unwrap();
        assert_eq!((beautified_pin.width, beautified_pin.height), (44, 36));
        assert_eq!(&beautified_pin.rgba[0..4], &[0x0B, 0x12, 0x20, 255]);
    }
}
