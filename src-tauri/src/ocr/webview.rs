//! 迁移期 Tauri 适配器:OCR 命令、识别进度事件与运行时状态读取。
//!
//! 识别、命中、搜索与剪贴板写入都在父模块的纯函数中完成;这里只把
//! `AppHandle` 的托管状态、预览帧与平台模型目录接到核心函数上。

use tauri::{AppHandle, Emitter, Manager};

use crate::capture::session;

use super::engine::{self, OcrStage};
use super::{
    copy_all, copy_fragment, copy_point, copy_rect, recognize, search, OcrDocument, OcrError,
    OcrRuntime, PanelMatch,
};

/// 最近一次识别结果(预览变换快照与重映射共用)。
pub fn last_document(app: &AppHandle) -> Option<OcrDocument> {
    super::document_snapshot(&app.state::<OcrRuntime>())
}

/// 撤销/重做预览变换时恢复同一坐标基准下的识别结果。
pub fn set_last_document(app: &AppHandle, doc: Option<OcrDocument>) {
    super::store_document(&app.state::<OcrRuntime>(), doc);
}

#[tauri::command]
pub async fn recognize_preview(
    app: AppHandle,
    window: tauri::WebviewWindow,
) -> Result<OcrDocument, String> {
    let frame =
        session::current_preview_frame(&app).map_err(|_| OcrError::NoPreview.user_message())?;
    // R7:阶段事件只发给发起识别的窗口(预览/冻结帧工作区覆盖层共用本命令)。
    let label = window.label().to_string();
    let app = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let runtime = app.state::<OcrRuntime>();
        let model_dir = model_dir(&app);
        // 事件发送失败不阻断识别:前端丢失事件时保持「识别中」常驻兜底。
        let mut on_stage = |stage: OcrStage| {
            let _ = app.emit_to(&label, "ocr-progress", stage);
        };
        recognize(&runtime, &frame, &model_dir, &mut on_stage)
    })
    .await
    .map_err(|_| OcrError::Failed.user_message())?
}

fn model_dir(app: &AppHandle) -> std::path::PathBuf {
    let resource = app.path().resource_dir().ok();
    let executable = app.path().executable_dir().ok();
    engine::resolve_model_dir(resource.as_deref(), executable.as_deref())
}

#[tauri::command]
pub fn copy_ocr_point(app: AppHandle, x: f64, y: f64) -> Result<String, String> {
    copy_point(&app.state::<OcrRuntime>(), x, y)
}

#[tauri::command]
pub fn copy_ocr_rect(
    app: AppHandle,
    x: f64,
    y: f64,
    width: f64,
    height: f64,
) -> Result<String, String> {
    copy_rect(&app.state::<OcrRuntime>(), x, y, width, height)
}

#[tauri::command]
pub fn copy_ocr_all(app: AppHandle) -> Result<String, String> {
    copy_all(&app.state::<OcrRuntime>())
}

#[tauri::command]
pub fn copy_ocr_fragment(app: AppHandle, text: String) -> Result<String, String> {
    copy_fragment(&app.state::<OcrRuntime>(), &text)
}

#[tauri::command]
pub fn search_ocr_panel(app: AppHandle, query: String) -> Vec<PanelMatch> {
    search(&app.state::<OcrRuntime>(), &query)
}
