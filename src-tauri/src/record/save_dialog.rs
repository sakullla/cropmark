//! 迁移期 Tauri 适配器:录制保存对话框与目录记忆。
//!
//! 原子写盘、目标路径推导与待处理登记在 `record::save` 完成;这里只负责
//! rfd 对话框、WebView 父窗口与设置记忆。native 宿主可复用 `save` 的核心
//! 函数并自行呈现保存对话框。

use tauri::AppHandle;

use crate::export::default_capture_file_name;
use crate::filename_template::unique_path;
use crate::i18n;
use crate::settings;

use super::save::{move_output_atomic, resolve_recording_target, RecordSaveResult};
use super::RecordingOutput;

/// 停止录制后的保存对话框:过滤器与默认文件名按录制格式;起始目录复用
/// 导出目录记忆;成功后更新目录记忆。取消返回 `saved=false`。
pub async fn save_recording_with_dialog(
    app: &AppHandle,
    parent: Option<&tauri::WebviewWindow>,
    output: &RecordingOutput,
) -> Result<RecordSaveResult, String> {
    let export = settings::current_export(app);
    let extension = output.format.extension();
    let mut dialog = rfd::AsyncFileDialog::new()
        .add_filter(i18n::t("dialog.recordings_filter"), &[extension])
        .set_file_name(default_capture_file_name(extension))
        .set_title(i18n::t("dialog.save_recording_title"));
    if let Some(directory) = export.existing_directory() {
        dialog = dialog.set_directory(directory);
    }
    if let Some(window) = parent {
        dialog = dialog.set_parent(window);
    }
    let Some(file) = dialog.save_file().await else {
        return Ok(RecordSaveResult {
            saved: false,
            format: output.format,
            path: None,
        });
    };
    let path = unique_path(&resolve_recording_target(
        file.path().to_path_buf(),
        output.format,
    ));
    move_output_atomic(output, &path)?;
    settings::remember_export_directory(app, path.parent());
    Ok(RecordSaveResult {
        saved: true,
        format: output.format,
        path: Some(path.to_string_lossy().into_owned()),
    })
}
