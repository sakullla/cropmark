//! R5:随包贴纸素材。编译期嵌入 `src-tauri/assets/stickers/*.png`,断网可用、
//! 不引入第三方素材;导出时由 `raster` 按 id 解码绘制,前端素材选择与
//! `Annotation::Sticker.sticker` 共用同一批 id。
//!
//! 素材由 `assets/stickers/generate.mjs` 自绘生成,修改后重新运行该脚本即可。

use std::collections::HashMap;
use std::sync::OnceLock;

use image::{ImageFormat, RgbaImage};
use serde::Serialize;

/// 素材清单。id 是稳定契约:前端标签键 `preview.sticker.<id>` 与
/// 历史/导出数据都引用它,新增素材只能追加,不能改名。
pub const STICKERS: [(&str, &[u8]); 6] = [
    ("star", include_bytes!("../../../../assets/stickers/star.png")),
    ("heart", include_bytes!("../../../../assets/stickers/heart.png")),
    ("check", include_bytes!("../../../../assets/stickers/check.png")),
    ("cross", include_bytes!("../../../../assets/stickers/cross.png")),
    (
        "exclaim",
        include_bytes!("../../../../assets/stickers/exclaim.png"),
    ),
    ("smile", include_bytes!("../../../../assets/stickers/smile.png")),
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StickerInfo {
    pub id: String,
    pub width: u32,
    pub height: u32,
}

fn decoded() -> &'static HashMap<&'static str, RgbaImage> {
    static DECODED: OnceLock<HashMap<&'static str, RgbaImage>> = OnceLock::new();
    DECODED.get_or_init(|| {
        let mut images = HashMap::with_capacity(STICKERS.len());
        for (id, bytes) in STICKERS {
            let Ok(image) = image::load_from_memory_with_format(bytes, ImageFormat::Png) else {
                continue;
            };
            images.insert(id, image.to_rgba8());
        }
        images
    })
}

/// 按 id 取解码后的 RGBA 素材;未知 id 或素材损坏时返回 None(绘制端跳过)。
pub fn image(id: &str) -> Option<&'static RgbaImage> {
    decoded().get(id)
}

/// 已成功解码的素材清单(保持 `STICKERS` 声明顺序)。
pub fn catalog() -> Vec<StickerInfo> {
    let images = decoded();
    STICKERS
        .iter()
        .filter_map(|(id, _)| {
            images.get(id).map(|image| StickerInfo {
                id: (*id).to_string(),
                width: image.width(),
                height: image.height(),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::annotate::{rasterize, Annotation};
    use cropmark_core::buffer::Frame;

    #[test]
    fn annotate_stickers_bundle_decode_and_rasterize() {
        let cat = catalog();
        assert_eq!(cat.len(), STICKERS.len());
        for (info, (id, _)) in cat.iter().zip(STICKERS.iter()) {
            assert_eq!(info.id, *id);
            let img = image(id).expect("bundled sticker decodes");
            assert!(img.width() >= 32 && img.height() >= 32);
            assert!(img.pixels().any(|px| px[3] > 0));
            assert!(img.pixels().any(|px| px[3] == 0));
        }
        assert!(image("not-a-sticker").is_none());

        let base = Frame { width: 64, height: 64, rgba: vec![255; 64 * 64 * 4], scale: 1.0 };
        let stamped = rasterize(&base, &[Annotation::Sticker {
            x: 8.0, y: 8.0, width: 40.0, height: 40.0, sticker: "star".into(),
        }]).expect("sticker raster");
        assert_ne!(stamped.rgba, base.rgba);
    }
}
