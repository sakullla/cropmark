//! 临时文件拖出与「复制为文件」缓存介质管理（R2）。
//!
//! 当预览、贴图、历史或角落快捷浮窗中的画面尚未落盘为目标导出文件时，
//! 按当前导出设置（格式/质量/文件名模板）物化到 `app_data_dir/drag-cache/`，
//! 供系统原生拖拽（Drag-Out）或文件剪贴板（`CF_HDROP` / `NSURL` / `text/uri-list`）消费。
//! 启动与闲置期自动清理超过保留窗口（默认 24 小时）的旧缓存文件，避免磁盘长期堆积。

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use crate::capture::buffer::Frame;
use crate::export;
use crate::filename_template::{self, NameParts};
use crate::hotkeys::CaptureMode;
use crate::settings::ExportSettings;

/// 数据目录下的拖出临时文件子目录名。
pub const DRAG_CACHE_DIR: &str = "drag-cache";
/// 临时文件默认过期清理窗口：24 小时。
pub const DEFAULT_MAX_AGE: Duration = Duration::from_secs(24 * 60 * 60);

/// 当前应用的临时导出缓存目录。
pub fn cache_dir() -> PathBuf {
    crate::context::get()
        .map(|ctx| ctx.paths.data_dir.join(DRAG_CACHE_DIR))
        .unwrap_or_else(|| crate::paths::AppPaths::platform().data_dir.join(DRAG_CACHE_DIR))
}

/// 将一帧按当前导出配置物化为临时图片文件，供拖出或复制为文件使用。
pub fn materialize_frame(
    frame: &Frame,
    export_settings: &ExportSettings,
    mode: Option<CaptureMode>,
    apply_beautify: bool,
) -> Result<PathBuf, String> {
    materialize_frame_in(&cache_dir(), frame, export_settings, mode, apply_beautify)
}

/// 在指定目录内物化临时图片文件（自动创建目录并防重名，便于测试注入）。
pub fn materialize_frame_in(
    dir: &Path,
    frame: &Frame,
    export_settings: &ExportSettings,
    mode: Option<CaptureMode>,
    apply_beautify: bool,
) -> Result<PathBuf, String> {
    std::fs::create_dir_all(dir).map_err(|error| {
        crate::i18n::tp(
            "error.capture.save_to_path",
            &[
                ("path", &dir.display().to_string()),
                ("error", &error.to_string()),
            ],
        )
    })?;
    let output = export::prepare_export_frame(frame.clone(), export_settings, apply_beautify)?;
    let format = export_settings.last_format;
    let ext = format.extension();
    let suggested = if export_settings.use_filename_template {
        let mode_token = mode.map(export::capture_mode_token).unwrap_or("region");
        let raw = filename_template::suggest_with(
            Some(dir),
            true,
            &export_settings.filename_template,
            &NameParts::now(mode_token).with_frame(&output),
            ext,
        );
        // 拖出临时缓存目录保持扁平，只取模板相对路径的末段文件名，
        // 确保不会因未建子目录写盘失败且可被 `cleanup_expired_in` 统一清理。
        raw.rsplit('/')
            .next()
            .filter(|name| !name.is_empty())
            .unwrap_or(&raw)
            .to_string()
    } else {
        export::default_capture_file_name(ext)
    };
    let target = filename_template::unique_path(&dir.join(suggested));
    export::write_export(&target, &output, format, export_settings.quality.value())?;
    Ok(target)
}

/// 清理 `dir` 中修改时间超过 `max_age` 的过期临时文件，返回实际删除的文件数。
pub fn cleanup_expired_in(dir: &Path, max_age: Duration, now: SystemTime) -> usize {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    let mut removed = 0usize;
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let expired = meta
            .modified()
            .ok()
            .and_then(|mtime| now.duration_since(mtime).ok())
            .is_some_and(|age| age >= max_age);
        if expired && std::fs::remove_file(&path).is_ok() {
            removed += 1;
        }
    }
    removed
}

/// 清理默认拖出缓存目录中超过 24 小时的过期临时文件。
pub fn cleanup_expired() -> usize {
    cleanup_expired_in(&cache_dir(), DEFAULT_MAX_AGE, SystemTime::now())
}

/// 启动期在后台线程异步清理过期拖出缓存，不阻塞主线程。
pub fn sweep_on_startup() {
    std::thread::spawn(|| {
        let removed = cleanup_expired();
        if removed > 0 {
            log::info!("export_temp sweep removed={removed}");
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capture::buffer::{accept_buffer, decode_png, RawBuffer};
    use crate::settings::ExportFormat;

    fn solid_frame(width: u32, height: u32, color: [u8; 4]) -> Frame {
        let rgba = color
            .iter()
            .copied()
            .cycle()
            .take((width * height * 4) as usize)
            .collect();
        accept_buffer(RawBuffer::ready(width, height, rgba)).unwrap()
    }

    fn temp_cache_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "cropmark-export-temp-{}-{tag}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn export_temp_materialize_collision_and_expired_cleanup() {
        let dir = temp_cache_dir("lifecycle");
        let export_settings = ExportSettings {
            last_format: ExportFormat::Png,
            use_filename_template: true,
            filename_template: "drag_{mode}".into(),
            ..Default::default()
        };
        let frame = solid_frame(16, 12, [12, 140, 220, 255]);
        let first = materialize_frame_in(
            &dir,
            &frame,
            &export_settings,
            Some(CaptureMode::Region),
            false,
        )
        .unwrap();
        let second = materialize_frame_in(
            &dir,
            &frame,
            &export_settings,
            Some(CaptureMode::Region),
            false,
        )
        .unwrap();
        assert!(first.is_file() && second.is_file() && first != second);
        let decoded = decode_png(&std::fs::read(&first).unwrap()).unwrap();
        assert_eq!((decoded.width, decoded.height), (16, 12));
        assert_eq!(&decoded.rgba[0..4], &[12, 140, 220, 255]);

        let mtime = std::fs::metadata(&first).unwrap().modified().unwrap();
        assert_eq!(cleanup_expired_in(&dir, Duration::from_secs(3600), mtime), 0);
        assert!(first.exists() && second.exists());

        let future = mtime + Duration::from_secs(7200);
        assert_eq!(cleanup_expired_in(&dir, Duration::from_secs(3600), future), 2);
        assert!(!first.exists() && !second.exists());
        assert_eq!(
            cleanup_expired_in(&dir.join("missing"), Duration::from_secs(1), future),
            0
        );

        // R10: 模板含相对子目录时，拖出缓存仍安全扁平落盘并可被过期清理回收。
        let subdir_export = ExportSettings {
            last_format: ExportFormat::Png,
            use_filename_template: true,
            filename_template: "{date}/drag_{width}x{height}".into(),
            export_1x: true,
            ..Default::default()
        };
        let mut hi_frame = solid_frame(32, 24, [10, 20, 30, 255]);
        hi_frame.scale = 2.0;
        let flat = materialize_frame_in(
            &dir,
            &hi_frame,
            &subdir_export,
            Some(CaptureMode::Region),
            false,
        )
        .expect("materialize with subdir template");
        assert_eq!(flat.parent(), Some(dir.as_path()));
        assert_eq!(
            flat.file_name().and_then(|n| n.to_str()),
            Some("drag_16x12.png")
        );
        let decoded_flat = decode_png(&std::fs::read(&flat).unwrap()).unwrap();
        assert_eq!((decoded_flat.width, decoded_flat.height), (16, 12));
        let mtime2 = std::fs::metadata(&flat).unwrap().modified().unwrap();
        assert_eq!(
            cleanup_expired_in(&dir, Duration::from_secs(3600), mtime2 + Duration::from_secs(7200)),
            1
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
