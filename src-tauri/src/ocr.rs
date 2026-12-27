//! 离线 OCR 根包薄适配：复导出 `cropmark_ocr` 核心，并在此处衔接系统剪贴板写入。

pub use cropmark_ocr::*;

use crate::clipboard;

pub fn copy_recognized_text(text: &str, empty: OcrError) -> Result<String, OcrError> {
    let text = prepared_clipboard_text(text, empty)?;
    clipboard::copy_text(text).map_err(|_| OcrError::Copy)?;
    Ok(text.to_string())
}

pub fn copy_point(runtime: &OcrRuntime, x: f64, y: f64) -> Result<String, String> {
    let text = select_point(runtime, x, y)?;
    clipboard::copy_text(&text).map_err(|_| OcrError::Copy.user_message())?;
    Ok(text)
}

pub fn copy_rect(
    runtime: &OcrRuntime,
    x: f64,
    y: f64,
    width: f64,
    height: f64,
) -> Result<String, String> {
    let text = select_rect(runtime, x, y, width, height)?;
    clipboard::copy_text(&text).map_err(|_| OcrError::Copy.user_message())?;
    Ok(text)
}

pub fn copy_all(runtime: &OcrRuntime) -> Result<String, String> {
    let text = select_all(runtime)?;
    clipboard::copy_text(&text).map_err(|_| OcrError::Copy.user_message())?;
    Ok(text)
}

pub fn copy_fragment(runtime: &OcrRuntime, text: &str) -> Result<String, String> {
    let fragment = select_fragment(runtime, text)?;
    clipboard::copy_text(&fragment).map_err(|_| OcrError::Copy.user_message())?;
    Ok(fragment)
}

/// 将设置里的离线 OCR 后端偏好同步到全局 `OcrRuntime`（R5）。
pub fn sync_backend_preference(runtime: &OcrRuntime, preference: OcrBackendPreference) {
    runtime.set_backend_preference(preference);
}

/// 返回当前生效离线 OCR 后端的本地化名称（供设置页展示）。
pub fn active_backend_label(runtime: &OcrRuntime) -> String {
    crate::i18n::t(runtime.active_backend().i18n_key())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ocr_backend_preference_sync_and_localized_label() {
        let runtime = OcrRuntime::default();
        sync_backend_preference(&runtime, OcrBackendPreference::CpuOnnx);
        assert_eq!(runtime.active_backend(), OcrActiveBackend::CpuOnnx);
        let cpu_label = active_backend_label(&runtime);
        assert!(!cpu_label.is_empty() && cpu_label != "settings.ocr.engine.cpu_onnx");

        sync_backend_preference(&runtime, OcrBackendPreference::Auto);
        let auto_label = active_backend_label(&runtime);
        assert!(!auto_label.is_empty());
    }
}
