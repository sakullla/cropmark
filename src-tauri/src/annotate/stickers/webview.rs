//! 迁移期 Tauri 适配器:贴纸清单与原图命令。
//!
//! 清单与解码在父模块完成;这里只把 `tauri::ipc::Response` 接到核心函数上。

use super::{catalog, StickerInfo, STICKERS};

/// 前端素材选择列表:只回传 id 与尺寸,图像字节按需另取。
#[tauri::command]
pub fn get_sticker_catalog() -> Vec<StickerInfo> {
    catalog()
}

/// 前端画布用素材原图(PNG 字节)。前端解码后缓存为图片对象,
/// 与 Rust 栅格化共用同一份编译期嵌入素材。
#[tauri::command]
pub fn get_sticker_image(id: String) -> Result<tauri::ipc::Response, String> {
    let bytes = STICKERS
        .iter()
        .find(|(sticker_id, _)| *sticker_id == id)
        .map(|(_, bytes)| *bytes)
        .ok_or_else(|| crate::i18n::tp("error.capture.sticker_missing", &[("id", &id)]))?;
    Ok(tauri::ipc::Response::new(bytes.to_vec()))
}
