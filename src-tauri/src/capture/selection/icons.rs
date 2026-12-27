//! Native overlay symbols use the same SVG masters as the editor.
//! Rasterize once at the requested physical size, then reuse the alpha mask.
use super::composer::blend;
use super::{AnnotationTool, SelectionAction, ToolMode};
use crate::ui::icons::Icon as IconName;
#[cfg(test)]
use std::sync::Arc;

#[cfg(test)]
trait IconNameTestExt {
    fn tinted(self, size: u32, ink: [u8; 4]) -> Vec<u8>;
}

#[cfg(test)]
impl IconNameTestExt for IconName {
    fn tinted(self, size: u32, ink: [u8; 4]) -> Vec<u8> {
        self.coverage(size)
            .iter()
            .flat_map(|a| tint(*a, ink))
            .collect()
    }
}

pub fn icon_for_action(action: SelectionAction) -> IconName {
    match action {
        SelectionAction::Copy => IconName::Copy,
        SelectionAction::Save => IconName::Save,
        SelectionAction::QuickSave => IconName::QuickSave,
        SelectionAction::Pin => IconName::Pin,
        SelectionAction::Annotate => IconName::Edit,
        SelectionAction::Ocr => IconName::Ocr,
        SelectionAction::Qr => IconName::Qr,
        SelectionAction::Cancel => IconName::Close,
        SelectionAction::Tool(AnnotationTool::Rect) => IconName::Rect,
        SelectionAction::Tool(AnnotationTool::Ellipse) => IconName::Ellipse,
        SelectionAction::Tool(AnnotationTool::Arrow) => IconName::Arrow,
        SelectionAction::Tool(AnnotationTool::Number) => IconName::Number,
        SelectionAction::Tool(AnnotationTool::Text) => IconName::Text,
        SelectionAction::Tool(AnnotationTool::Highlighter) => IconName::Highlighter,
        SelectionAction::Tool(AnnotationTool::Mosaic) => IconName::Mosaic,
        SelectionAction::Tool(AnnotationTool::Spotlight) => IconName::Spotlight,
        SelectionAction::Tool(AnnotationTool::Magnifier) => IconName::Magnifier,
        SelectionAction::Tool(AnnotationTool::Bubble) => IconName::Bubble,
        SelectionAction::Tool(AnnotationTool::Sticker) => IconName::Sticker,
        SelectionAction::Tool(AnnotationTool::Erase) => IconName::Erase,
        SelectionAction::Mode(ToolMode::Arrow) => IconName::Arrow,
        SelectionAction::Mode(ToolMode::Line) => IconName::Line,
        SelectionAction::Mode(ToolMode::Highlighter) => IconName::Highlighter,
        SelectionAction::Mode(ToolMode::Pen) => IconName::Pen,
        SelectionAction::Mode(ToolMode::Mosaic) => IconName::Mosaic,
        SelectionAction::Mode(ToolMode::Blur) => IconName::Blur,
        SelectionAction::Undo => IconName::Undo,
        SelectionAction::Redo => IconName::Redo,
        SelectionAction::Delete => IconName::Trash,
        SelectionAction::More => IconName::More,
        SelectionAction::LongCapture => IconName::Long,
        SelectionAction::Recording => IconName::Video,
        SelectionAction::CopyColor => IconName::Eyedropper,
    }
}

fn tint(alpha: u8, ink: [u8; 4]) -> [u8; 4] {
    [
        ink[0],
        ink[1],
        ink[2],
        ((u16::from(alpha) * u16::from(ink[3]) + 127) / 255) as u8,
    ]
}

// 小尺寸线稿的边缘收窄到约一个像素。保留半覆盖与对称性，不改变线宽中心。
fn stroke_coverage(alpha: u8) -> u8 {
    let a = u32::from(alpha);
    let smooth = a * a * (765 - 2 * a);
    ((a * 65025 + smooth + 65025) / (2 * 65025)) as u8
}

/// 按目标物理像素尺寸取任意 SVG 图标蒙版，以当前状态的前景色绘制。
#[allow(clippy::too_many_arguments)]
pub fn draw_icon(
    rgba: &mut [u8],
    w: u32,
    h: u32,
    name: IconName,
    cx: i32,
    cy: i32,
    size: i32,
    ink: [u8; 4],
) {
    let size = size.clamp(1, 128) as u32;
    let mask = name.coverage(size);
    let half = size as i32 / 2;
    for dy in 0..size as i32 {
        for dx in 0..size as i32 {
            let alpha = mask[(dy as u32 * size + dx as u32) as usize];
            let color = tint(stroke_coverage(alpha), ink);
            if color[3] == 0 {
                continue;
            }
            blend(rgba, w, h, cx - half + dx, cy - half + dy, color);
        }
    }
}

/// 按目标物理像素尺寸取 SVG 蒙版，以当前状态的前景色绘制。
#[allow(clippy::too_many_arguments)]
pub fn draw(
    rgba: &mut [u8],
    w: u32,
    h: u32,
    action: SelectionAction,
    cx: i32,
    cy: i32,
    size: i32,
    ink: [u8; 4],
) {
    draw_icon(rgba, w, h, icon_for_action(action), cx, cy, size, ink);
}

#[cfg(test)]
mod tests {
    use super::*;

    const INK: [u8; 4] = [255, 255, 255, 255];

    #[test]
    fn stroke_edges_keep_antialiasing_and_symmetry() {
        assert_eq!(stroke_coverage(0), 0);
        assert!(stroke_coverage(64) < 64);
        assert!(stroke_coverage(192) > 192);
        for a in 1..=255 {
            assert!(stroke_coverage(a) >= stroke_coverage(a - 1));
            assert_eq!(stroke_coverage(a), 255 - stroke_coverage(255 - a));
        }
    }

    #[test]
    fn all_symbols_have_visible_strokes_at_both_sizes() {
        for name in IconName::ALL {
            for tier in [24u8, 48] {
                let coverage = name.coverage(tier.into());
                assert_eq!(
                    coverage.len(),
                    u32::from(tier) as usize * u32::from(tier) as usize
                );
                let painted = coverage.iter().filter(|&&c| c > 0).count();
                assert!(
                    painted > tier as usize,
                    "{:?}@{tier} painted {painted}",
                    name
                );
            }
        }
    }

    #[test]
    fn coverage_cache_reuses_bitmap_per_tier() {
        let a = IconName::Rect.coverage(24);
        let b = IconName::Rect.coverage(24);
        assert!(Arc::ptr_eq(&a, &b));
    }

    #[test]
    fn masks_share_storage_across_tints_and_preserve_physical_sizes() {
        let mask = IconName::Copy.coverage(20);
        assert_eq!(mask.len(), 400);
        assert!(!Arc::ptr_eq(&mask, &IconName::Copy.coverage(36)));
        assert!(Arc::ptr_eq(&mask, &IconName::Copy.coverage(20)));
        assert_eq!(tint(128, [1, 2, 3, 128]), [1, 2, 3, 64]);
    }

    #[test]
    fn exact_size_at_fractional_scales() {
        for size in [16, 20, 24, 30, 36, 42, 48, 60, 72, 96] {
            assert_eq!(IconName::Arrow.coverage(size).len(), (size * size) as usize);
        }
    }

    /// 着色正确性:黑线稿 → 字形像素取墨色,覆盖度全透明处不落笔。
    #[test]
    fn tint_paints_ink_color_and_respects_coverage() {
        let size = 24u32;
        let glyph = IconName::Rect.tinted(size, [10, 200, 90, 255]);
        let mut painted = 0usize;
        for px in glyph.chunks_exact(4) {
            if px[3] == 0 {
                assert_eq!(px[0], 10);
                continue;
            }
            assert_eq!((px[0], px[1], px[2]), (10, 200, 90));
            painted += 1;
        }
        assert!(painted > size as usize);
        // 全透明外角:覆盖度位图本身在这些位置为 0。
        let corner = IconName::Rect.coverage(24)[0];
        assert_eq!(corner, 0, "icon corners are transparent");
    }

    /// 合成落笔:居中绘制在盒内产生非零像素;高 DPI 大尺寸(48px 档)同验。
    #[test]
    fn draw_paints_inside_its_box_at_both_tiers() {
        for size in [16i32, 36] {
            let (w, h) = (64u32, 64u32);
            let mut buf = vec![0u8; (w * h * 4) as usize];
            draw(&mut buf, w, h, SelectionAction::Save, 32, 32, size, INK);
            let painted = buf.chunks_exact(4).filter(|px| px[0] > 0).count();
            assert!(painted > 8, "size {size}: painted {painted}");
            assert!(
                painted <= (size * size) as usize,
                "ink must stay inside the {size}px box"
            );
        }
    }

    /// 下采样质量(盒式过滤):48→18 的细描边核心保持实色、不断裂发虚。
    #[test]
    fn downscale_keeps_stroke_cores_solid() {
        for name in [IconName::Rect, IconName::Line, IconName::Copy] {
            let glyph = name.tinted(18, INK);
            let max_cover = glyph.chunks_exact(4).map(|px| px[3]).max().unwrap_or(0);
            assert!(
                max_cover >= 200,
                "{name:?}@18 stroke core faded: {max_cover}"
            );
            let painted = glyph.chunks_exact(4).filter(|px| px[3] > 0).count();
            assert!(painted >= 30, "{name:?}@18 lost strokes: {painted}");
        }
        // 14px 菜单档同验(收缩最狠的目标尺寸)。
        let glyph = IconName::Rect.tinted(14, INK);
        let painted = glyph.chunks_exact(4).filter(|px| px[3] > 0).count();
        assert!(painted >= 20, "rect@14 lost strokes: {painted}");
    }

    /// 125%/150%/175% 下竖笔画穿过中线时，核心像素是满墨，两侧各至多一个过渡像素。
    /// 超采样之外再叠线性斜坡时，核心发灰、边缘摊成两三个灰像素，图标看起来发虚。
    #[test]
    fn fractional_dpi_strokes_keep_solid_cores_and_tight_edges() {
        for size in [30u32, 36, 42] {
            let glyph = IconName::Rect.tinted(size, INK);
            let y = size / 2;
            let row: Vec<u8> = (0..size)
                .map(|x| glyph[((y * size + x) * 4 + 3) as usize])
                .collect();
            let left: Vec<u8> = row[..size as usize / 2]
                .iter()
                .copied()
                .filter(|a| *a > 0)
                .collect();
            let solid = left.iter().filter(|a| **a == 255).count();
            let partial = left.iter().filter(|a| **a < 255).count();
            assert!(solid >= 2, "rect@{size} stroke core not solid: {row:?}");
            assert!(partial <= 2, "rect@{size} stroke edge too soft: {row:?}");
        }
    }

    #[test]
    fn every_icon_paints_pixels_at_toolbar_and_menu_sizes() {
        for name in IconName::ALL {
            let action = match name {
                IconName::Eyedropper => SelectionAction::CopyColor,
                IconName::Long => SelectionAction::LongCapture,
                IconName::Video => SelectionAction::Recording,
                IconName::Rect => SelectionAction::Tool(AnnotationTool::Rect),
                IconName::Ellipse => SelectionAction::Tool(AnnotationTool::Ellipse),
                IconName::Arrow => SelectionAction::Tool(AnnotationTool::Arrow),
                IconName::Text => SelectionAction::Tool(AnnotationTool::Text),
                IconName::Line => SelectionAction::Mode(ToolMode::Line),
                IconName::Number => SelectionAction::Tool(AnnotationTool::Number),
                IconName::Pen => SelectionAction::Mode(ToolMode::Pen),
                IconName::Highlighter => SelectionAction::Tool(AnnotationTool::Highlighter),
                IconName::Mosaic => SelectionAction::Tool(AnnotationTool::Mosaic),
                IconName::Blur => SelectionAction::Mode(ToolMode::Blur),
                IconName::Undo => SelectionAction::Undo,
                IconName::Redo => SelectionAction::Redo,
                IconName::Trash => SelectionAction::Delete,
                IconName::More => SelectionAction::More,
                IconName::Copy => SelectionAction::Copy,
                IconName::Save => SelectionAction::Save,
                IconName::QuickSave => SelectionAction::QuickSave,
                IconName::Close => SelectionAction::Cancel,
                IconName::Pin => SelectionAction::Pin,
                IconName::Ocr => SelectionAction::Ocr,
                IconName::Qr => SelectionAction::Qr,
                IconName::Edit => SelectionAction::Annotate,
                IconName::Spotlight => SelectionAction::Tool(AnnotationTool::Spotlight),
                IconName::Magnifier => SelectionAction::Tool(AnnotationTool::Magnifier),
                IconName::Bubble => SelectionAction::Tool(AnnotationTool::Bubble),
                IconName::Sticker => SelectionAction::Tool(AnnotationTool::Sticker),
                IconName::Erase => SelectionAction::Tool(AnnotationTool::Erase),
                _ => continue,
            };
            assert_eq!(icon_for_action(action), name);
            for size in [14i32, 18, 22] {
                let (w, h) = (48u32, 48u32);
                let mut buf = vec![0u8; (w * h * 4) as usize];
                draw(&mut buf, w, h, action, 24, 24, size, INK);
                let painted = buf.chunks_exact(4).filter(|px| px[0] > 0).count();
                assert!(painted > 4, "{name:?}@{size} painted {painted}");
            }
        }
    }

    /// 125%/150%/175% DPI(30/36/42px)下图标须保留平滑抗锯齿过渡且保持几何对称,
    /// 不得因非整数缩放退化为二值锯齿或偏心椭圆。
    #[test]
    fn fractional_dpi_icons_preserve_antialiasing_and_symmetry() {
        for size in [30u32, 36, 42, 88] {
            for name in [
                IconName::Arrow,
                IconName::Ellipse,
                IconName::Highlighter,
                IconName::Undo,
                IconName::Redo,
                IconName::Close,
                IconName::More,
            ] {
                let glyph = name.tinted(size, INK);
                let smooth_edges = glyph
                    .chunks_exact(4)
                    .filter(|px| px[3] > 16 && px[3] < 240)
                    .count();
                let solid_cores = glyph.chunks_exact(4).filter(|px| px[3] >= 240).count();
                assert!(
                    smooth_edges >= 12,
                    "{name:?}@{size} lacks smooth anti-aliased edge pixels: {smooth_edges}"
                );
                assert!(
                    solid_cores >= 8,
                    "{name:?}@{size} lacks solid stroke core pixels: {solid_cores}"
                );
            }
            let ellipse = IconName::Ellipse.tinted(size, INK);
            for y in 0..size {
                for x in 0..size {
                    let a = ellipse[((y * size + x) * 4 + 3) as usize];
                    let mx = ellipse[((y * size + (size - 1 - x)) * 4 + 3) as usize];
                    let my = ellipse[(((size - 1 - y) * size + x) * 4 + 3) as usize];
                    assert_eq!(a, mx, "ellipse@{size} x-asymmetry at ({x},{y})");
                    assert_eq!(a, my, "ellipse@{size} y-asymmetry at ({x},{y})");
                }
            }
        }
    }

    #[test]
    fn draw_stays_sharp_across_one_to_four_x_dpi() {
        for size in [20i32, 33, 44, 66, 88] {
            let canvas = (size + 16) as u32;
            let center = canvas as i32 / 2;
            let mut buf = vec![0u8; (canvas * canvas * 4) as usize];
            draw(&mut buf, canvas, canvas, SelectionAction::Copy, center, center, size, INK);
            let solid = buf.chunks_exact(4).filter(|px| px[3] >= 240).count();
            assert!(
                solid >= size as usize,
                "size {size} should keep solid stroke cores, got {solid}"
            );
        }
    }
}
