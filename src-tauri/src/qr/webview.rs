//! 迁移期 Tauri 适配器:二维码命令与预览帧读取。
//!
//! 解码、复制校验与运行时写入都在父模块的纯函数中完成;这里只负责读取
//! 当前预览帧并从 `AppHandle` 取托管状态。

use tauri::{AppHandle, Manager};

use crate::capture::session;

use super::{copy_content, recognize, QrError, QrPayload, QrRuntime};

/// 当前冻结帧(工作区覆盖层)或预览帧的二维码解码入口。帧是同一会话的
/// 冻结画面:选区壳触发时已是裁剪后的区域,预览按钮触发时是预览帧。
#[tauri::command]
pub async fn recognize_qr_preview(app: AppHandle) -> Result<QrPayload, String> {
    let frame =
        session::current_preview_frame(&app).map_err(|_| QrError::NoPreview.user_message())?;
    let app = app.clone();
    tauri::async_runtime::spawn_blocking(move || recognize(&app.state::<QrRuntime>(), &frame))
        .await
        .map_err(|_| QrError::Failed.user_message())?
}

#[tauri::command]
pub fn copy_qr_content(app: AppHandle, text: String) -> Result<String, String> {
    copy_content(&app.state::<QrRuntime>(), &text)
}
