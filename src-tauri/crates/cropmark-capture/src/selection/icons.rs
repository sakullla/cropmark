//! Native overlay symbols use the same SVG masters as the editor.
//! Rasterize once at the requested physical size, then reuse the alpha mask.
use super::composer::blend;
use super::{AnnotationTool, SelectionAction, ToolMode};
use cropmark_imaging::icons::Icon as IconName;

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
        SelectionAction::ToggleRuler => IconName::Guide,
        SelectionAction::ToggleEyedropper => IconName::Eyedropper,
        SelectionAction::HistoryPrev => IconName::Left,
        SelectionAction::HistoryNext => IconName::Right,
        SelectionAction::CycleColorFormat => IconName::Magic,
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
