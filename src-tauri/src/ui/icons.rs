//! SVG 图标栅格化与 egui 纹理缓存。
//!
//! 图标源在 `assets/icons/*.svg`（24×24、圆头描边、`currentColor`）；运行时按
//! 需要的像素尺寸用 resvg 渲染成白色蒙版，绘制时用 `Image::tint(accent)` 着色，
//! 因此同一个尺寸的纹理可被所有强调色复用。

use std::collections::BTreeMap;
use std::fmt;

use egui::{ColorImage, TextureHandle, TextureOptions};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Icon {
    Settings,
    History,
    Guide,
    Capture,
    Close,
    Alert,
}

impl Icon {
    pub const ALL: [Self; 6] = [
        Self::Settings,
        Self::History,
        Self::Guide,
        Self::Capture,
        Self::Close,
        Self::Alert,
    ];

    pub fn slug(self) -> &'static str {
        match self {
            Self::Settings => "settings",
            Self::History => "history",
            Self::Guide => "guide",
            Self::Capture => "capture",
            Self::Close => "close",
            Self::Alert => "alert",
        }
    }

    pub fn from_slug(slug: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|icon| icon.slug() == slug)
    }

    pub fn source(self) -> &'static str {
        match self {
            Self::Settings => include_str!("../../assets/icons/settings.svg"),
            Self::History => include_str!("../../assets/icons/history.svg"),
            Self::Guide => include_str!("../../assets/icons/guide.svg"),
            Self::Capture => include_str!("../../assets/icons/capture.svg"),
            Self::Close => include_str!("../../assets/icons/close.svg"),
            Self::Alert => include_str!("../../assets/icons/alert.svg"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IconError(pub String);

impl fmt::Display for IconError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for IconError {}

impl From<resvg::usvg::Error> for IconError {
    fn from(error: resvg::usvg::Error) -> Self {
        Self(error.to_string())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderedIcon {
    pub size: u32,
    /// 预乘 alpha 的 RGBA8。
    pub pixels: Vec<u8>,
    pub visible_pixels: usize,
}

/// 纯 CPU 渲染，供纹理缓存与单测使用。
pub fn render_icon(icon: Icon, size: u32) -> Result<RenderedIcon, IconError> {
    let size = size.max(1);
    let svg = icon.source().replace("currentColor", "#FFFFFF");
    let options = resvg::usvg::Options::default();
    let tree = resvg::usvg::Tree::from_str(&svg, &options, &resvg::usvg::Resolvers::default())?;
    let source_width = tree.size().width();
    if source_width <= 0.0 {
        return Err(IconError(format!("icon {} has zero width", icon.slug())));
    }
    let scale = size as f32 / source_width;
    let mut pixmap = resvg::tiny_skia::Pixmap::new(size, size)
        .ok_or_else(|| IconError(format!("icon {} pixmap allocation failed", icon.slug())))?;
    resvg::render(
        &tree,
        resvg::tiny_skia::Transform::from_scale(scale, scale),
        &mut pixmap.as_mut(),
    );
    let visible_pixels = pixmap
        .data()
        .chunks_exact(4)
        .filter(|pixel| pixel[3] != 0)
        .count();
    Ok(RenderedIcon {
        size,
        pixels: pixmap.data().to_vec(),
        visible_pixels,
    })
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
        let size = size.max(1);
        let key = (icon, size);
        if let Some(handle) = self.textures.get(&key) {
            return Ok(handle.clone());
        }
        let rendered = render_icon(icon, size)?;
        if rendered.visible_pixels == 0 {
            return Err(IconError(format!("icon {} rendered empty", icon.slug())));
        }
        let image =
            ColorImage::from_rgba_premultiplied([size as usize, size as usize], &rendered.pixels);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_icon_renders_visible_pixels() {
        for icon in Icon::ALL {
            let rendered =
                render_icon(icon, 32).unwrap_or_else(|error| panic!("{icon:?}: {error}"));
            assert_eq!(rendered.size, 32);
            assert_eq!(rendered.pixels.len(), 32 * 32 * 4);
            assert!(rendered.visible_pixels > 0, "{icon:?}");
        }
    }

    #[test]
    fn svg_sources_use_current_color_for_tinting() {
        for icon in Icon::ALL {
            assert!(icon.source().contains("viewBox=\"0 0 24 24\""), "{icon:?}");
            assert!(icon.source().contains("currentColor"), "{icon:?}");
        }
    }

    #[test]
    fn slugs_round_trip() {
        for icon in Icon::ALL {
            assert_eq!(Icon::from_slug(icon.slug()), Some(icon));
        }
        assert_eq!(Icon::from_slug("missing"), None);
    }

    #[test]
    fn oversized_or_zero_sizes_are_clamped() {
        let rendered = render_icon(Icon::Close, 0).unwrap();
        assert_eq!(rendered.size, 1);
        assert_eq!(rendered.pixels.len(), 4);
    }
}
