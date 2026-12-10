//! 迁移期 Tauri 适配器:导出命令、保存对话框与预览会话读取。
//!
//! 核心帧处理、编码与写盘在父模块完成;这里只负责把 `AppHandle` 的会话、
//! 设置与 WebView 父窗口接到核心函数上。native 宿主可直接调用父模块的
//! 纯函数,最终删除本文件。

use tauri::{AppHandle, Manager};

use crate::annotate::Annotation;
use crate::capture::session;
use crate::capture::ui;
use crate::clipboard;
use crate::filename_template;
use crate::i18n;
use crate::settings::{self, ExportQuality};

use super::{
    annotated_frame, compose_output, fail, resolve_target, suggested_file_name, write_export,
    FileNaming, SaveResult,
};

/// 预览「复制」:整帧光栅化/美化/编码与剪贴板写入都在阻塞线程执行,
/// 主线程不被 4K 像素工作占用(与 `save_preview_png` 同一约定)。
#[tauri::command]
pub async fn copy_preview_png(app: AppHandle, annotations: Vec<Annotation>) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        let frame = session::current_preview_frame(&app).map_err(fail)?;
        let rendered = annotated_frame(frame, &annotations)?;
        let output = compose_output(rendered, &settings::current_export(&app))?;
        clipboard::copy_frame(&output).map_err(fail)
    })
    .await
    .map_err(|_| i18n::t("error.pin.thread_copy"))?
}

/// 预览保存:目标格式由保存对话框返回的扩展名推导,缺失/未知回退设置的
/// 上次格式;成功后写入格式、目录与质量档位记忆。写盘失败返回明确错误,
/// 预览会话与标注不回滚。
#[tauri::command]
pub async fn save_preview_png(
    app: AppHandle,
    annotations: Vec<Annotation>,
    quality: Option<ExportQuality>,
) -> Result<SaveResult, String> {
    let frame = annotated_frame(
        session::current_preview_frame(&app).map_err(fail)?,
        &annotations,
    )?;
    let mut export = settings::current_export(&app);
    if let Some(quality) = quality {
        export.quality = quality;
    }
    let parent = app.get_webview_window(ui::PREVIEW);
    save_frame_with_dialog(&app, frame, export, parent.as_ref(), FileNaming::Preview).await
}

/// 预览保存与静默保存共用的对话框与写盘流程;静默路径无父窗口(parent=None)。
pub async fn save_frame_with_dialog(
    app: &AppHandle,
    frame: crate::capture::buffer::Frame,
    export: settings::ExportSettings,
    parent: Option<&tauri::WebviewWindow>,
    naming: FileNaming,
) -> Result<SaveResult, String> {
    let fallback = export.last_format;
    let mut dialog = rfd::AsyncFileDialog::new()
        .add_filter(
            i18n::t("dialog.images_filter"),
            &["png", "jpg", "jpeg", "webp"],
        )
        .set_file_name(suggested_file_name(
            &export,
            session::current_capture_mode(app),
            naming,
            fallback.extension(),
        ))
        .set_title(i18n::t("dialog.save_capture_title"));
    if let Some(directory) = export.existing_directory() {
        dialog = dialog.set_directory(directory);
    }
    if let Some(window) = parent {
        dialog = dialog.set_parent(window);
    }
    let Some(file) = dialog.save_file().await else {
        return Ok(SaveResult::cancelled(fallback));
    };
    // 用户确认后才合成,取消不付出美化成本。编码失败发生在写盘之前。
    let frame = compose_output(frame, &export)?;
    let (path, format) = resolve_target(file.path().to_path_buf(), fallback);
    let path = filename_template::unique_path(&path);
    write_export(&path, &frame, format, export.quality.value())?;
    session::mark_preview_file_written(app);
    settings::remember_export(app, format, export.quality, path.parent());
    Ok(SaveResult {
        saved: true,
        format,
        path: Some(path.to_string_lossy().into_owned()),
    })
}
