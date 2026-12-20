//! SVG 图标栅格化与 egui 纹理缓存。
//!
//! 图标源在 `assets/icons/*.svg`（24×24、圆头描边、`currentColor`）；运行时按
//! 需要的像素尺寸用 resvg 渲染成白色蒙版，绘制时用 `Image::tint(accent)` 着色，
//! 因此同一个尺寸的纹理可被所有强调色复用。

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::sync::{Arc, Mutex, OnceLock};

use egui::{ColorImage, TextureHandle, TextureOptions};

macro_rules! icon_set {
    ($($icon:ident => $slug:literal,)*) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub enum Icon { $($icon,)* }

        impl Icon {
            pub const ALL: [Self; [$(stringify!($icon)),*].len()]=[$(Self::$icon,)*];
            pub fn slug(self)->&'static str {match self {$(Self::$icon=>$slug,)*}}
            pub fn from_slug(slug:&str)->Option<Self>{match slug {$($slug=>Some(Self::$icon),)*_=>None}}
            pub fn source(self)->&'static str {
                match self {$(Self::$icon=>include_str!(concat!("../../../assets/icons/",$slug,".svg")),)*}
            }
        }
    };
}

macro_rules! icon_tiles {
    ($($name:literal,)*) => {
        pub(crate) fn tile_source(name:&str)->Option<&'static str>{
            match name {$($name=>Some(include_str!(concat!("../../../assets/icons/",$name,".svg"))),)*_=>None}
        }
    };
}

include!("icons/generated.rs");

type CoverageCache = HashMap<(Icon, u32), Arc<[u8]>>;
const MASK_LIMIT: usize = 256;

fn coverage_cache() -> &'static Mutex<CoverageCache> {
    static CACHE: OnceLock<Mutex<CoverageCache>> = OnceLock::new();
    CACHE.get_or_init(Default::default)
}

/// 清理不再被任何窗口或选区壳持有的闲置图标蒙版（`Arc::strong_count == 1`）。
pub fn trim_idle_masks() -> usize {
    let mut cache = coverage_cache()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let before = cache.len();
    cache.retain(|_, mask| Arc::strong_count(mask) > 1);
    if cache.is_empty() {
        cache.shrink_to_fit();
    }
    before.saturating_sub(cache.len())
}

fn cache_mask(cache: &mut CoverageCache, key: (Icon, u32), mask: &Arc<[u8]>) {
    // Keep masks still in use by another window or the native overlay.
    if cache.len() >= MASK_LIMIT {
        let idle = cache
            .iter()
            .find_map(|(key, value)| (Arc::strong_count(value) == 1).then_some(*key));
        let Some(idle) = idle else {
            return;
        };
        cache.remove(&idle);
    }
    cache.insert(key, Arc::clone(mask));
}

impl Icon {
    pub(crate) fn coverage(self, size: u32) -> Arc<[u8]> {
        let size = size.clamp(1, 128);
        let mut cache = coverage_cache()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(mask) = cache.get(&(self, size)) {
            return mask.clone();
        }
        const SUB: usize = 4;
        let n = size as usize;
        let image = render_icon(self, size * SUB as u32).expect("bundled SVG");
        let mut mask = vec![0u8; n * n];
        for (i, alpha) in mask.iter_mut().enumerate() {
            let (x, y) = (i % n, i / n);
            // Mirror the first quadrant of the optically symmetric ellipse.
            let (x, y) = if self == Self::Ellipse {
                (x.min(n - x - 1), y.min(n - y - 1))
            } else {
                (x, y)
            };
            let mut sum = 0usize;
            for dy in 0..SUB {
                let start = ((y * SUB + dy) * n + x) * SUB * 4;
                for dx in 0..SUB {
                    sum += image.pixels[start + dx * 4 + 3] as usize;
                }
            }
            *alpha = ((sum + SUB * SUB / 2) / (SUB * SUB)) as u8;
        }
        let mask: Arc<[u8]> = mask.into();
        cache_mask(&mut cache, (self, size), &mask);
        mask
    }

    pub(crate) fn image(self, size: u32) -> ColorImage {
        let size = size.clamp(1, 128);
        let pixels = self
            .coverage(size)
            .iter()
            .map(|&a| egui::Color32::from_white_alpha(a))
            .collect();
        ColorImage::new([size as usize; 2], pixels)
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
        let size = size.clamp(1, 128);
        let key = (icon, size);
        if let Some(handle) = self.textures.get(&key) {
            return Ok(handle.clone());
        }
        let image = icon.image(size);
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
    fn cache_pressure_preserves_live_masks_and_bounds_storage() {
        let mut cache = CoverageCache::new();
        let live: Arc<[u8]> = Arc::from([255u8]);
        for index in 0..MASK_LIMIT {
            cache_mask(&mut cache, (Icon::Copy, index as u32), &live);
        }
        let incoming = (Icon::Save, 24);
        cache_mask(&mut cache, incoming, &live);
        assert_eq!(cache.len(), MASK_LIMIT);
        assert!(!cache.contains_key(&incoming));
        let idle = (Icon::Copy, 7);
        cache.insert(idle, Arc::from([0u8]));
        cache_mask(&mut cache, incoming, &live);
        assert_eq!(cache.len(), MASK_LIMIT);
        assert!(!cache.contains_key(&idle));
        assert!(Arc::ptr_eq(&cache[&incoming], &live));
        assert!(Arc::ptr_eq(&cache[&(Icon::Copy, 20)], &live));
    }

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
    fn editor_and_selection_masks_match_at_fractional_dpi() {
        for icon in [Icon::Copy, Icon::Ocr, Icon::Arrow, Icon::Eyedropper] {
            for size in [20, 25, 30, 35, 40] {
                let image = icon.image(size);
                let mask = icon.coverage(size);
                assert_eq!(image.resolution(), [size as usize; 2]);
                assert!(image
                    .pixels()
                    .iter()
                    .map(|pixel| pixel.a())
                    .eq(mask.iter().copied()));
            }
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

    #[test]
    fn trim_idle_masks_reclaims_unreferenced_entries_and_keeps_live_ones() {
        let held = Icon::Copy.coverage(19);
        let _idle = Icon::Save.coverage(19);
        drop(_idle);
        let removed = trim_idle_masks();
        assert!(removed >= 1, "unreferenced mask should be trimmed");
        let again = Icon::Copy.coverage(19);
        assert!(Arc::ptr_eq(&held, &again), "live mask must be preserved");
    }
}
