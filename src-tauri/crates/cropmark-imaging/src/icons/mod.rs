//! SVG 图标栅格化与覆盖率蒙版缓存（无 egui 依赖）。

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex, OnceLock};

macro_rules! icon_set {
    ($($icon:ident => $slug:literal,)*) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub enum Icon { $($icon,)* }

        impl Icon {
            pub const ALL: [Self; [$(stringify!($icon)),*].len()]=[$(Self::$icon,)*];
            pub fn slug(self)->&'static str {match self {$(Self::$icon=>$slug,)*}}
            pub fn from_slug(slug:&str)->Option<Self>{match slug {$($slug=>Some(Self::$icon),)*_=>None}}
            pub fn source(self)->&'static str {
                match self {$(Self::$icon=>include_str!(concat!("../../../../assets/icons/",$slug,".svg")),)*}
            }
        }
    };
}

macro_rules! icon_tiles {
    ($($name:literal,)*) => {
        pub fn tile_source(name:&str)->Option<&'static str>{
            match name {$($name=>Some(include_str!(concat!("../../../../assets/icons/",$name,".svg"))),)*_=>None}
        }
    };
}

include!("generated.rs");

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
    pub fn coverage(self, size: u32) -> Arc<[u8]> {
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

/// 纯 CPU 渲染，供纹理缓存、选区壳与单测使用。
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn icons_render_all_svgs_and_bound_coverage_cache() {
        for icon in Icon::ALL {
            assert_eq!(Icon::from_slug(icon.slug()), Some(icon));
            let rendered = render_icon(icon, 32).unwrap_or_else(|e| panic!("{icon:?}: {e}"));
            assert_eq!(rendered.size, 32);
            assert!(rendered.visible_pixels > 0, "{icon:?} has no visible pixels");
        }
        assert!(Icon::from_slug("unknown-slug").is_none());
        let mask = Icon::Ellipse.coverage(20);
        assert_eq!(mask.len(), 20 * 20);
        assert!(mask.iter().any(|&a| a > 0));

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
    }
}
