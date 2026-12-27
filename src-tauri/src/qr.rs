//! 二维码根包薄适配：复导出 `cropmark_imaging::qr` 核心，并在此处衔接系统剪贴板写入。

pub use cropmark_imaging::qr::*;

use crate::clipboard;

pub fn copy_content(runtime: &QrRuntime, text: &str) -> Result<String, String> {
    let accepted = validate_copy_content(runtime, text)?;
    clipboard::copy_text(&accepted).map_err(|_| QrError::Copy.user_message())?;
    Ok(accepted)
}
