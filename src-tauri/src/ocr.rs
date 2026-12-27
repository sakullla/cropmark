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
