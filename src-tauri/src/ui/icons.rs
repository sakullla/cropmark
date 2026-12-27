//! SVG 图标 egui 纹理适配器：纯 SVG 栅格化与覆盖率蒙版缓存由 `cropmark_imaging::icons` 提供。

use std::collections::BTreeMap;
use std::fmt;

use egui::{ColorImage, TextureHandle, TextureOptions};

pub use cropmark_imaging::icons::{
    render_icon, tile_source, trim_idle_masks, Icon, IconError, RenderedIcon,
};

pub(crate) fn icon_image(icon: Icon, size: u32) -> ColorImage {
    let size = size.clamp(1, 128);
    let pixels = icon
        .coverage(size)
        .iter()
        .map(|&a| egui::Color32::from_white_alpha(a))
        .collect();
    ColorImage::new([size as usize; 2], pixels)
}

/// 每个窗口上下文各自持有一份纹理缓存（egui 纹理 ID 是上下文内局部的）。
#[derive(Default)]
pub struct IconCache {
    textures: BTreeMap<(Icon, u32), TextureHandle>,
}

impl fmt::Debug for IconCache {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("IconCache")
            .field("len", &self.textures.len())
            .finish()
    }
}

impl IconCache {
    pub fn texture(
        &mut self,
        context: &egui::Context,
        icon: Icon,
        size: u32,
    ) -> Result<TextureHandle, IconError> {
        let size = size.clamp(1, 128);
        let key = (icon, size);
        if let Some(handle) = self.textures.get(&key) {
            return Ok(handle.clone());
        }
        let image = icon_image(icon, size);
        let handle = context.load_texture(
            format!("cropmark-icon-{}-{size}", icon.slug()),
            image,
            TextureOptions::LINEAR,
        );
        self.textures.insert(key, handle.clone());
        Ok(handle)
    }

    pub fn len(&self) -> usize {
        self.textures.len()
    }

    pub fn is_empty(&self) -> bool {
        self.textures.is_empty()
    }
}
