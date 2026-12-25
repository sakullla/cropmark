//! 冻结帧上的选区、取色器与标注工具栏。
//! 选区和编辑器共享主题及 SVG 图标。布局、命中测试与局部重绘使用同一套物理坐标。

use std::cell::RefCell;

use super::icons;
use super::text;
use super::{
    AnnotationOverlay, AnnotationTool, ColorFormat, EdgeKind, FeatureFlags, HandleKind, Scene,
    SelectionAction, ToolMode, WindowBarButton, WindowHudButton, WindowOverlay,
    WindowPickerAction, WindowPickerOverlay, WorkspaceWindow,
};
use crate::annotate::raster;
use crate::capture::buffer::{validate_frame, Frame};
use crate::capture::error::CaptureError;
use crate::capture::geometry::PhysicalRect;
use crate::capture::snap::SnapKind;
use crate::i18n;
use crate::ui::icons::Icon as IconName;

use crate::ui::theme::{Accent, Palette, Theme};

#[cfg(target_os = "macos")]
const MOD_LABEL: &str = "Cmd";
#[cfg(not(target_os = "macos"))]
const MOD_LABEL: &str = "Ctrl";

#[cfg(test)]
const ACCENT: [u8; 4] = [0x09, 0x74, 0xE6, 255];
#[cfg(test)]
const CHROME_BG: [u8; 4] = [255; 4];
#[cfg(test)]
const CHROME_TEXT: [u8; 4] = [0x17, 0x23, 0x37, 255];
/// 暗幕保留 52% 亮度(柔和 48% 遮罩,并对齐 Windows 壳测试契约)。
const DIM_KEEP: u16 = 52;

/// 手柄命中半径(物理像素,1.0 基准),比视觉环更宽容;随 scale 放大。
pub const HANDLE_HIT_RADIUS: i32 = 9;
/// 边缘拉伸命中带(物理像素,1.0 基准):选区边线 ±EDGE_HIT_RADIUS。
pub const EDGE_HIT_RADIUS: i32 = 6;
/// 手柄外环逻辑半径,× frame.scale,渲染半径保证 ≥5 物理 px。
const HANDLE_RADIUS: f32 = 5.0;

// 徽标不参与命中,尺寸随 frame.scale 等比放大(150% 下字号约 22.5 物理 px)。
const BADGE_FONT: f32 = 15.0;
const BADGE_PAD_X: i32 = 9;
const BADGE_PAD_Y: i32 = 5;
const BADGE_MARGIN: i32 = 6;

// ---- 统一横条、「更多」面板与右键菜单几何:与引擎 hitbox 共用;以下为
// 1.0 基准(逻辑)尺寸,实际物理尺寸统一经 `ChromeMetrics::for_scale` 派生。----
/// 统一横条按钮高度。40px 是下限;按钮变宽以放下图标和短名称,但不再变矮。
const BAR_BUTTON: i32 = 40;
/// 统一横条与选区间的间距。
const BAR_MARGIN: i32 = 12;
/// 统一横条按钮图标外接盒。从矢量源按物理像素生成。
const BAR_ICON: i32 = 22;
/// 横条短名称字号。和菜单同一阅读尺度,避免名称被裁进图标盒。
const BAR_FONT: f32 = 14.0;
/// 名称按钮左右内边距、图标与文字间距。
const BAR_PAD_X: i32 = 10;
const BAR_GAP: i32 = 6;

const MENU_ITEM_W: i32 = 148;
const MENU_ITEM_H: i32 = 34;
/// 菜单容器内边距。
const MENU_PAD: i32 = 4;
/// 菜单项图标中心相对项左缘的偏移(24px 图标,左侧留 6px)。
const MENU_ICON_CX: i32 = 18;
/// 菜单项文字起点。图标右缘在 30,再留 8px。
const MENU_TEXT_X: i32 = 38;
/// 「取消」前的 1px 分隔线高度。
const MENU_SEPARATOR_H: i32 = 1;
const MENU_FONT: f32 = 14.0;
/// 菜单项 hover 软底圆角(1.0 基准)。
const MENU_HOVER_RADIUS: i32 = 6;
/// 菜单项图标外接盒。与横条相同,走 24px 原稿,避免缩成细灰线。
const MENU_ICON: i32 = 20;
/// 浮层圆角逻辑半径(× scale,钳制 10..=40)。
const PANEL_RADIUS: f32 = 13.0;

// 1.0 基准下限:横条 40px、菜单行 34px。实际尺寸只随 DPI 放大,不缩到这以下。
const _: () = assert!(BAR_BUTTON >= 40 && MENU_ITEM_H >= 34 && MENU_ITEM_W >= 148);

/// chrome(菜单/操作条/徽标/手柄)的统一尺寸派生(ADR-15)。
///
/// `scale` 取冻结帧物理/逻辑比(Windows per-monitor v2、macOS backing scale、
/// X11 恒 1.0),钳制在 1.0–4.0:低于 1.0 保持 1.0 基准的物理下限,触达尺寸
/// 不缩水。布局、绘制与命中判定都经同一份 metrics 计算,保证所见即可点;
/// 高于 1.0 时所有尺寸/字号/图标/间距等比放大,文字与图标不因固定容器裁切。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ChromeMetrics {
    /// 生效缩放(chrome 基准下限 1.0,上限 4.0)。
    pub scale: f32,
    /// 统一横条按钮高度(不低于 40)。
    pub bar_button: i32,
    /// 统一横条与选区间距。
    pub bar_margin: i32,
    /// 统一横条按钮图标外接盒边长。
    pub bar_icon: i32,
    /// 横条短名称字号。
    pub bar_font: f32,
    /// 名称按钮水平内边距与图标/文字间距。
    pub bar_pad_x: i32,
    pub bar_gap: i32,
    pub menu_item_w: i32,
    pub menu_item_h: i32,
    pub menu_pad: i32,
    pub menu_icon_cx: i32,
    pub menu_text_x: i32,
    pub menu_separator_h: i32,
    pub menu_hover_radius: i32,
    pub menu_font: f32,
    pub menu_icon: i32,
    /// 手柄视觉外环半径(≥5 物理 px)。
    pub handle_radius: i32,
    /// 手柄命中半径(≥现行 9 物理 px)。
    pub handle_hit_radius: i32,
    /// 边缘拉伸命中半径(≥现行 6 物理 px)。
    pub edge_hit_radius: i32,
    pub badge_font: f32,
    pub badge_pad_x: i32,
    pub badge_pad_y: i32,
    pub badge_margin: i32,
    pub panel_radius: i32,
}

impl ChromeMetrics {
    /// 由冻结帧 scale 派生全部 chrome 尺寸;非法值按 1.0,超出范围钳制。
    pub fn for_scale(scale: f32) -> Self {
        let scale = if scale.is_finite() {
            scale.clamp(1.0, 4.0)
        } else {
            1.0
        };
        // 1.0 基准值即物理下限:缩放只放大,四舍五入后不低于基准。
        let scaled = |logical: i32| ((logical as f32) * scale).round().max(logical as f32) as i32;
        Self {
            scale,
            bar_button: scaled(BAR_BUTTON),
            bar_margin: scaled(BAR_MARGIN),
            bar_icon: scaled(BAR_ICON),
            bar_font: (BAR_FONT * scale).round(),
            bar_pad_x: scaled(BAR_PAD_X),
            bar_gap: scaled(BAR_GAP),
            menu_item_w: scaled(MENU_ITEM_W),
            menu_item_h: scaled(MENU_ITEM_H),
            menu_pad: scaled(MENU_PAD),
            menu_icon_cx: scaled(MENU_ICON_CX),
            menu_text_x: scaled(MENU_TEXT_X),
            menu_separator_h: scaled(MENU_SEPARATOR_H),
            menu_hover_radius: scaled(MENU_HOVER_RADIUS),
            menu_font: (MENU_FONT * scale).round(),
            menu_icon: scaled(MENU_ICON),
            handle_radius: scaled(HANDLE_RADIUS as i32),
            handle_hit_radius: scaled(HANDLE_HIT_RADIUS),
            edge_hit_radius: scaled(EDGE_HIT_RADIUS),
            badge_font: (BADGE_FONT * scale).round(),
            badge_pad_x: scaled(BADGE_PAD_X),
            badge_pad_y: scaled(BADGE_PAD_Y),
            badge_margin: scaled(BADGE_MARGIN),
            panel_radius: ((PANEL_RADIUS * scale).round() as i32).clamp(10, 40),
        }
    }
}

/// 放大镜:源采样窗口 (2*MAG_HALF+1)=21 物理 px 直径,MAG_ZOOM=5 倍最近邻
/// 放大(有效倍率 ~5x,像素格清晰可辨),放大区边长 21×5=105 ≤ MAG_MAX_EDGE。
const MAG_HALF: i32 = 10;
pub const MAG_ZOOM: i32 = 5;
const MAG_MAX_EDGE: i32 = 140;
/// 放大镜面板宽度上限(物理 px);读数字号过宽时自动收缩以守住上限。
const MAG_PANEL_MAX: i32 = 200;
const MAG_FONT: f32 = 13.0;
const MAG_OFFSET: i32 = 18;
const MAG_PAD: i32 = 6;
/// 单行读数 pill 的最坏情况宽度样本(面板宽度据此预留,与实际像素无关)。
const MAG_READOUT_SAMPLE: &str = "#FFFFFF";

pub const ALL_HANDLES: [HandleKind; 8] = [
    HandleKind::NorthWest,
    HandleKind::North,
    HandleKind::NorthEast,
    HandleKind::East,
    HandleKind::SouthEast,
    HandleKind::South,
    HandleKind::SouthWest,
    HandleKind::West,
];
const CORNER_HANDLES: [HandleKind; 4] = [
    HandleKind::NorthWest,
    HandleKind::NorthEast,
    HandleKind::SouthEast,
    HandleKind::SouthWest,
];
const EDGE_HANDLES: [HandleKind; 4] = [
    HandleKind::North,
    HandleKind::East,
    HandleKind::South,
    HandleKind::West,
];

/// i32 屏幕矩形(布局与命中计算)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IntRect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl IntRect {
    pub fn right(&self) -> i32 {
        self.x + self.width
    }

    pub fn bottom(&self) -> i32 {
        self.y + self.height
    }

    pub fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.x && y >= self.y && x < self.right() && y < self.bottom()
    }

    pub fn center(&self) -> (i32, i32) {
        (self.x + self.width / 2, self.y + self.height / 2)
    }

    pub fn is_empty(&self) -> bool {
        self.width <= 0 || self.height <= 0
    }

    pub fn union(self, other: Self) -> Self {
        if self.is_empty() {
            return other;
        }
        if other.is_empty() {
            return self;
        }
        let x = self.x.min(other.x);
        let y = self.y.min(other.y);
        Self {
            x,
            y,
            width: self.right().max(other.right()) - x,
            height: self.bottom().max(other.bottom()) - y,
        }
    }

    pub fn intersect(self, other: Self) -> Self {
        let x = self.x.max(other.x);
        let y = self.y.max(other.y);
        Self {
            x,
            y,
            width: (self.right().min(other.right()) - x).max(0),
            height: (self.bottom().min(other.bottom()) - y).max(0),
        }
    }

    pub fn inflate(self, by: i32) -> Self {
        Self {
            x: self.x - by,
            y: self.y - by,
            width: (self.width + by * 2).max(0),
            height: (self.height + by * 2).max(0),
        }
    }

    pub fn clamp_to(self, screen: (i32, i32)) -> Self {
        let x = self.x.clamp(0, screen.0.max(0));
        let y = self.y.clamp(0, screen.1.max(0));
        let right = self.right().clamp(x, screen.0.max(0));
        let bottom = self.bottom().clamp(y, screen.1.max(0));
        Self {
            x,
            y,
            width: right - x,
            height: bottom - y,
        }
    }
}

impl From<PhysicalRect> for IntRect {
    fn from(value: PhysicalRect) -> Self {
        Self {
            x: value.x as i32,
            y: value.y as i32,
            width: value.width as i32,
            height: value.height as i32,
        }
    }
}

/// 将 `compose_into_dirty*` 返回的冻结帧坐标脏矩形精确映射到 Wayland 表面坐标：
/// 表面像素 `(x, y)` 按 `fx = floor(x * fw / sw)`、`fy = floor(y * fh / sh)` 采样，
/// 故所有采样到 `[fx0, fx1) × [fy0, fy1)` 的表面像素恰好构成
/// `[ceil(fx0 * sw / fw), ceil(fx1 * sw / fw)) × [ceil(fy0 * sh / fh), ceil(fy1 * sh / fh))`。
#[cfg(any(test, target_os = "linux"))]
pub fn map_frame_dirty_to_surface(
    frame_dirty: IntRect,
    frame_size: (u32, u32),
    surface_size: (u32, u32),
) -> IntRect {
    let (fw, fh) = frame_size;
    let (sw, sh) = surface_size;
    if fw == 0 || fh == 0 || sw == 0 || sh == 0 {
        return IntRect {
            x: 0,
            y: 0,
            width: 0,
            height: 0,
        };
    }
    let clamped = frame_dirty.clamp_to((fw as i32, fh as i32));
    if clamped.is_empty() {
        return IntRect {
            x: 0,
            y: 0,
            width: 0,
            height: 0,
        };
    }
    if fw == sw && fh == sh {
        return clamped;
    }
    let ceil_div = |num: u64, den: u64| -> u64 { num.saturating_add(den - 1) / den };
    let sx0 = ceil_div(clamped.x as u64 * u64::from(sw), u64::from(fw)).min(u64::from(sw)) as i32;
    let sx1 =
        ceil_div(clamped.right() as u64 * u64::from(sw), u64::from(fw)).min(u64::from(sw)) as i32;
    let sy0 = ceil_div(clamped.y as u64 * u64::from(sh), u64::from(fh)).min(u64::from(sh)) as i32;
    let sy1 =
        ceil_div(clamped.bottom() as u64 * u64::from(sh), u64::from(fh)).min(u64::from(sh)) as i32;
    IntRect {
        x: sx0,
        y: sy0,
        width: (sx1 - sx0).max(0),
        height: (sy1 - sy0).max(0),
    }
}

/// 推导本次 Wayland 呈现所需的表面坐标脏矩形：首帧或表面尺寸变化时强制全量刷新。
#[cfg(any(test, target_os = "linux"))]
pub fn plan_surface_dirty_rect(
    frame_dirty: IntRect,
    frame_size: (u32, u32),
    surface_size: (u32, u32),
    force_full: bool,
) -> IntRect {
    let (sw, sh) = surface_size;
    if sw == 0 || sh == 0 {
        return IntRect {
            x: 0,
            y: 0,
            width: 0,
            height: 0,
        };
    }
    if force_full {
        return IntRect {
            x: 0,
            y: 0,
            width: sw as i32,
            height: sh as i32,
        };
    }
    map_frame_dirty_to_surface(frame_dirty, frame_size, surface_size)
}

/// 仅将 `surface_dirty` 内的冻结帧 RGBA 像素按 Wayland `Argb8888`（小端 BGRA 字节序）
/// 增量打包到持久化表面缓冲中，避免高分屏每帧全屏扫描。
#[cfg(any(test, target_os = "linux"))]
pub fn pack_rgba_to_argb8888_rect(
    src_rgba: &[u8],
    frame_size: (u32, u32),
    dst_bgra: &mut [u8],
    surface_size: (u32, u32),
    surface_dirty: IntRect,
) {
    let (fw, fh) = frame_size;
    let (sw, sh) = surface_size;
    if fw == 0 || fh == 0 || sw == 0 || sh == 0 {
        return;
    }
    let Some(src_expected) = (fw as usize)
        .checked_mul(fh as usize)
        .and_then(|p| p.checked_mul(4))
    else {
        return;
    };
    let Some(dst_expected) = (sw as usize)
        .checked_mul(sh as usize)
        .and_then(|p| p.checked_mul(4))
    else {
        return;
    };
    if src_rgba.len() < src_expected || dst_bgra.len() < dst_expected {
        return;
    }
    let rect = surface_dirty.clamp_to((sw as i32, sh as i32));
    if rect.is_empty() {
        return;
    }
    let x0 = rect.x as usize;
    let x1 = rect.right() as usize;
    let y0 = rect.y as usize;
    let y1 = rect.bottom() as usize;
    let sw_usize = sw as usize;
    let fw_usize = fw as usize;

    if fw == sw && fh == sh {
        for y in y0..y1 {
            let row_start = (y * sw_usize + x0) * 4;
            let row_end = (y * sw_usize + x1) * 4;
            let src_row = &src_rgba[row_start..row_end];
            let dst_row = &mut dst_bgra[row_start..row_end];
            for (s, d) in src_row.chunks_exact(4).zip(dst_row.chunks_exact_mut(4)) {
                d[0] = s[2];
                d[1] = s[1];
                d[2] = s[0];
                d[3] = s[3];
            }
        }
        return;
    }

    for y in y0..y1 {
        let fy = ((y as u64) * u64::from(fh) / u64::from(sh)) as usize;
        let src_row_off = fy * fw_usize;
        let dst_row_off = y * sw_usize;
        for x in x0..x1 {
            let fx = ((x as u64) * u64::from(fw) / u64::from(sw)) as usize;
            let src = (src_row_off + fx) * 4;
            let dst = (dst_row_off + x) * 4;
            dst_bgra[dst] = src_rgba[src + 2];
            dst_bgra[dst + 1] = src_rgba[src + 1];
            dst_bgra[dst + 2] = src_rgba[src];
            dst_bgra[dst + 3] = src_rgba[src + 3];
        }
    }
}

/// 仅按脏矩形行块将持久化 BGRA 表面像素复制到可复用的 `wl_shm` 缓冲中。
#[cfg(any(test, target_os = "linux"))]
pub fn copy_surface_rect(
    src_bgra: &[u8],
    dst_bgra: &mut [u8],
    surface_size: (u32, u32),
    surface_dirty: IntRect,
) {
    let (sw, sh) = surface_size;
    if sw == 0 || sh == 0 {
        return;
    }
    let Some(expected) = (sw as usize)
        .checked_mul(sh as usize)
        .and_then(|p| p.checked_mul(4))
    else {
        return;
    };
    if src_bgra.len() < expected || dst_bgra.len() < expected {
        return;
    }
    let rect = surface_dirty.clamp_to((sw as i32, sh as i32));
    if rect.is_empty() {
        return;
    }
    let x0 = rect.x as usize;
    let x1 = rect.right() as usize;
    let y0 = rect.y as usize;
    let y1 = rect.bottom() as usize;
    let sw_usize = sw as usize;
    for y in y0..y1 {
        let start = (y * sw_usize + x0) * 4;
        let end = (y * sw_usize + x1) * 4;
        dst_bgra[start..end].copy_from_slice(&src_bgra[start..end]);
    }
}

pub fn action_label(action: SelectionAction) -> String {
    i18n::t(match action {
        SelectionAction::Copy => "selection.action.copy",
        SelectionAction::Save => "selection.action.save",
        SelectionAction::QuickSave => "selection.action.quick_save",
        SelectionAction::Pin => "selection.action.pin",
        SelectionAction::Annotate => "selection.action.annotate",
        SelectionAction::Ocr => "selection.action.ocr",
        SelectionAction::Qr => "selection.action.qr",
        SelectionAction::Cancel => "selection.action.cancel",
        SelectionAction::CopyColor => "selection.action.copy_color",
        // 标注工具条按钮为纯图标;名称仍提供词条供辅助文本/后续提示复用。
        SelectionAction::Tool(tool) => match tool {
            AnnotationTool::Arrow => "selection.tool.arrow",
            AnnotationTool::Rect => "selection.tool.rect",
            AnnotationTool::Ellipse => "selection.tool.ellipse",
            AnnotationTool::Highlighter => "selection.tool.highlighter",
            AnnotationTool::Mosaic => "selection.tool.mosaic",
            AnnotationTool::Text => "selection.tool.text",
            AnnotationTool::Number => "selection.tool.number",
            AnnotationTool::Spotlight => "selection.tool.spotlight",
            AnnotationTool::Magnifier => "selection.tool.magnifier",
            AnnotationTool::Bubble => "selection.tool.bubble",
            AnnotationTool::Sticker => "selection.tool.sticker",
            AnnotationTool::Erase => "selection.tool.erase",
        },
        SelectionAction::Mode(mode) => mode.label_key(),
        SelectionAction::Undo => "selection.tool.undo",
        SelectionAction::Redo => "selection.tool.redo",
        SelectionAction::Delete => "selection.tool.delete",
        SelectionAction::More => "selection.toolbar.more",
        SelectionAction::LongCapture => "selection.action.long_capture",
        SelectionAction::Recording => "selection.action.recording",
    })
}

/// 工具与菜单项的快捷键提示文案;按当前平台使用 `MOD_LABEL`（macOS 为 `Cmd`，其余为 `Ctrl`）。
pub fn action_shortcut(action: SelectionAction) -> Option<String> {
    match action {
        SelectionAction::Copy => Some(format!("{MOD_LABEL}+C")),
        SelectionAction::Save => Some(format!("{MOD_LABEL}+S")),
        SelectionAction::QuickSave => Some(format!("{MOD_LABEL}+Shift+S")),
        SelectionAction::Tool(AnnotationTool::Arrow) => Some("A".to_string()),
        SelectionAction::Tool(AnnotationTool::Rect) => Some("R".to_string()),
        SelectionAction::Tool(AnnotationTool::Ellipse) => Some("E".to_string()),
        SelectionAction::Tool(AnnotationTool::Highlighter) => Some("H".to_string()),
        SelectionAction::Tool(AnnotationTool::Mosaic) => Some("M".to_string()),
        SelectionAction::Tool(AnnotationTool::Text) => Some("T".to_string()),
        SelectionAction::Tool(AnnotationTool::Number) => Some("N".to_string()),
        SelectionAction::Tool(AnnotationTool::Spotlight) => Some("S".to_string()),
        SelectionAction::Tool(AnnotationTool::Magnifier) => Some("G".to_string()),
        SelectionAction::Tool(AnnotationTool::Bubble) => Some("C".to_string()),
        SelectionAction::Tool(AnnotationTool::Sticker) => Some("K".to_string()),
        SelectionAction::Tool(AnnotationTool::Erase) => Some("X".to_string()),
        SelectionAction::Mode(ToolMode::Line) => Some("L".to_string()),
        SelectionAction::Mode(ToolMode::Pen) => Some("P".to_string()),
        SelectionAction::Mode(ToolMode::Blur) => Some("B".to_string()),
        SelectionAction::Undo => Some(format!("{MOD_LABEL}+Z")),
        SelectionAction::Redo => Some(format!("{MOD_LABEL}+Y")),
        SelectionAction::Delete => Some("Del".to_string()),
        SelectionAction::Cancel => Some("Esc".to_string()),
        SelectionAction::CopyColor => Some("C".to_string()),
        _ => None,
    }
}

/// 悬停提示文案:名称 + 快捷键提示(如有)。
pub fn tooltip_label(action: SelectionAction) -> String {
    let label = action_label(action);
    if let Some(shortcut) = action_shortcut(action) {
        format!("{label} · {shortcut}")
    } else {
        label
    }
}

/// 右键菜单动作过滤(顺序固定,保持现状):
/// Copy←`toolbar_copy`, Save←`toolbar_save`, Pin←`toolbar_pin && pin_entry`,
/// Annotate 恒在, LongCapture←`long_capture`(R1), Recording←`recording`(R3),
/// Ocr←`ocr_entry`, Qr 恒在(R4), Cancel 恒在。
fn capture_actions(flags: FeatureFlags) -> Vec<SelectionAction> {
    let mut actions = Vec::with_capacity(10);
    if flags.toolbar_copy {
        actions.push(SelectionAction::Copy);
    }
    if flags.toolbar_save {
        actions.push(SelectionAction::Save);
        if flags.toolbar_quick_save {
            actions.push(SelectionAction::QuickSave);
        }
    }
    if flags.toolbar_pin && flags.pin_entry {
        actions.push(SelectionAction::Pin);
    }
    actions.push(SelectionAction::Annotate);
    if flags.long_capture {
        actions.push(SelectionAction::LongCapture);
    }
    if flags.recording {
        actions.push(SelectionAction::Recording);
    }
    if flags.ocr_entry {
        actions.push(SelectionAction::Ocr);
    }
    if flags.qr_entry {
        actions.push(SelectionAction::Qr);
    }
    actions.push(SelectionAction::Cancel);
    actions
}

/// 悬浮工具岛主行动作(按高频标注组与核心输出组分层排布,还没按宽度溢出)。
/// 即时标注:高频标注工具(`AnnotationTool::PRIMARY` 6 项) + 撤销,以及核心输出组
/// (贴图、保存、复制、取消)。次级标注工具(`AnnotationTool::MORE`)、重做、删除与
/// 取字/二维码/长截图/录屏默认收纳进「更多」与右键菜单,显著缩短默认横条宽度。
/// 关闭即时标注时主行只留标注入口与核心输出组。
pub fn toolbar_buttons(flags: FeatureFlags, text_input: bool) -> Vec<SelectionAction> {
    let mut buttons = Vec::with_capacity(13);
    if flags.inline_annotation {
        for tool in AnnotationTool::PRIMARY {
            if !flags.tools.enabled(tool) {
                continue;
            }
            if tool != AnnotationTool::Text || text_input {
                buttons.push(SelectionAction::Tool(tool));
            }
        }
        buttons.push(SelectionAction::Undo);
    } else {
        buttons.push(SelectionAction::Annotate);
    }
    if flags.toolbar_pin && flags.pin_entry {
        buttons.push(SelectionAction::Pin);
    }
    if flags.toolbar_save {
        buttons.push(SelectionAction::Save);
        if flags.toolbar_quick_save {
            buttons.push(SelectionAction::QuickSave);
        }
    }
    if flags.toolbar_copy {
        buttons.push(SelectionAction::Copy);
    }
    // 整帧工作区直接暴露取字/二维码入口(Web 工作区动作条同构);普通区域
    // 仍只放在右键/「更多」菜单里,避免选区横条变宽。
    if flags.workspace_bar {
        if flags.ocr_entry {
            buttons.push(SelectionAction::Ocr);
        }
        if flags.qr_entry {
            buttons.push(SelectionAction::Qr);
        }
    }
    buttons.push(SelectionAction::Cancel);
    buttons
}

/// 不随宽度变化、默认收纳在「更多」/右键菜单里的次级动作:
/// 次级标注工具(`AnnotationTool::MORE`)、重做、删除,以及长截图/录屏/取字/二维码。
/// 直线/画笔/模糊是父工具的模式,由悬浮样式胶囊切换,不占菜单行。
fn pinned_menu_actions(flags: FeatureFlags) -> Vec<SelectionAction> {
    let mut actions = Vec::with_capacity(12);
    if flags.inline_annotation {
        for tool in AnnotationTool::MORE {
            if flags.tools.enabled(tool) {
                actions.push(SelectionAction::Tool(tool));
            }
        }
        actions.push(SelectionAction::Redo);
    }
    if flags.long_capture {
        actions.push(SelectionAction::LongCapture);
    }
    if flags.recording {
        actions.push(SelectionAction::Recording);
    }
    // 整帧工作区里取字/二维码已经在主行,不再重复塞进菜单;溢出时由
    // `fit_toolbar_row` 照常把它们挪进菜单。
    if flags.ocr_entry && !flags.workspace_bar {
        actions.push(SelectionAction::Ocr);
    }
    if flags.qr_entry && !flags.workspace_bar {
        actions.push(SelectionAction::Qr);
    }
    if flags.inline_annotation {
        actions.push(SelectionAction::Delete);
    }
    actions
}

/// 宽屏下放不下才溢出时,菜单就是固定项。供还没有选区几何的调用使用。
pub fn more_panel_buttons(flags: FeatureFlags) -> Vec<SelectionAction> {
    pinned_menu_actions(flags)
}

/// 没有选区几何时的右键菜单:固定项,不含随宽度溢出的主行按钮。
pub fn menu_items(flags: FeatureFlags) -> Vec<SelectionAction> {
    more_panel_buttons(flags)
}

/// 右键菜单的绘制、脏区和命中必须用这一份。
/// 有选区时取统一横条的 `menu`(含溢出项);没有选区几何时才退回固定项。
pub fn current_menu_items(
    metrics: ChromeMetrics,
    selection: Option<PhysicalRect>,
    screen: (u32, u32),
    flags: FeatureFlags,
    text_input: bool,
) -> Vec<SelectionAction> {
    if let Some(selection) = selection {
        if let Some(toolbar) = unified_toolbar(metrics, selection, screen, flags, text_input) {
            return toolbar.menu;
        }
    }
    menu_items(flags)
}

/// 主行只显示图标;名称保留在悬停提示和更多菜单中。
pub fn toolbar_button_width(metrics: ChromeMetrics, action: SelectionAction) -> i32 {
    if action == SelectionAction::Copy {
        // Keep the primary action legible in either language.
        metrics.bar_button * 2
    } else {
        metrics.bar_button
    }
}

fn row_width(metrics: ChromeMetrics, actions: &[SelectionAction]) -> i32 {
    actions
        .iter()
        .map(|action| toolbar_button_width(metrics, *action))
        .sum()
}

fn is_draw_tool(action: SelectionAction) -> bool {
    matches!(action, SelectionAction::Tool(_))
}

fn is_history(action: SelectionAction) -> bool {
    matches!(action, SelectionAction::Undo | SelectionAction::Redo)
}

fn is_completion(action: SelectionAction) -> bool {
    matches!(
        action,
        SelectionAction::Pin
            | SelectionAction::Save
            | SelectionAction::QuickSave
            | SelectionAction::Copy
    )
}

/// 把放不下的项从主行挪进菜单。优先挪走靠后的绘制工具,再挪撤销/重做,
/// 最后才挪贴图/保存/复制。取消留到最后。菜单里绘制工具(溢出高频 + 固定次级)
/// 始终分组排在最前,其后才是编辑/输出/采集动作。
fn fit_toolbar_row(
    metrics: ChromeMetrics,
    mut shown: Vec<SelectionAction>,
    menu: Vec<SelectionAction>,
    limit: i32,
) -> (Vec<SelectionAction>, Vec<SelectionAction>) {
    let limit = limit.max(0);
    let mut overflow_tools = Vec::new();
    let mut overflow_rest = Vec::new();
    let merge_menu = |mut tools: Vec<SelectionAction>,
                      mut rest: Vec<SelectionAction>,
                      base: Vec<SelectionAction>| {
        let (base_tools, base_rest): (Vec<_>, Vec<_>) =
            base.into_iter().partition(|action| is_draw_tool(*action));
        tools.extend(base_tools);
        tools.append(&mut rest);
        tools.extend(base_rest);
        tools
    };
    loop {
        let pending = !menu.is_empty() || !overflow_tools.is_empty() || !overflow_rest.is_empty();
        let mut row = shown.clone();
        if pending {
            row.push(SelectionAction::More);
        }
        if row_width(metrics, &row) <= limit || shown.len() <= 1 {
            let combined = merge_menu(overflow_tools, overflow_rest, menu);
            if !combined.is_empty() && !row.contains(&SelectionAction::More) {
                row.push(SelectionAction::More);
            }
            return (row, combined);
        }
        if let Some(index) = shown.iter().rposition(|action| is_draw_tool(*action)) {
            overflow_tools.insert(0, shown.remove(index));
            continue;
        }
        if let Some(index) = shown.iter().rposition(|action| is_history(*action)) {
            overflow_rest.insert(0, shown.remove(index));
            continue;
        }
        if let Some(index) = shown.iter().position(|action| is_completion(*action)) {
            overflow_rest.insert(0, shown.remove(index));
            continue;
        }
        let combined = merge_menu(overflow_tools, overflow_rest, menu);
        if !combined.is_empty() && !shown.contains(&SelectionAction::More) {
            shown.push(SelectionAction::More);
        }
        return (shown, combined);
    }
}

/// 两个面板是否相交。
fn intersects(a: IntRect, b: IntRect) -> bool {
    a.x < b.right() && b.x < a.right() && a.y < b.bottom() && b.y < a.bottom()
}

/// 统一横条布局:面板矩形 + 逐按钮矩形 + 没放进这一行的菜单项。
#[derive(Debug, Clone, PartialEq)]
pub struct UnifiedToolbar {
    pub panel: IntRect,
    pub buttons: Vec<(SelectionAction, IntRect)>,
    /// 带名称菜单里的项(溢出的主行项,加上取字/二维码/长截图/录屏/删除)。
    pub menu: Vec<SelectionAction>,
}

/// 单行面板。`true` 表示整块在选区外且在屏内。高度永远是一行。
fn place_toolbar_row(
    panel_w: i32,
    panel_h: i32,
    margin: i32,
    sel: IntRect,
    sw: i32,
    sh: i32,
) -> (IntRect, bool) {
    let panel_w = panel_w.max(1);
    let panel_h = panel_h.max(1);
    let clamp_x = |x: i32| x.clamp(0, (sw - panel_w).max(0));
    let clamp_y = |y: i32| y.clamp(0, (sh - panel_h).max(0));
    let centered_x = || clamp_x(sel.x + (sel.width - panel_w) / 2);
    let centered_y = || clamp_y(sel.y + (sel.height - panel_h) / 2);
    let below = IntRect {
        x: centered_x(),
        y: clamp_y(sel.bottom() + margin),
        width: panel_w,
        height: panel_h,
    };
    let above = IntRect {
        x: centered_x(),
        y: clamp_y(sel.y - margin - panel_h),
        width: panel_w,
        height: panel_h,
    };
    let right = IntRect {
        x: clamp_x(sel.right() + margin),
        y: centered_y(),
        width: panel_w,
        height: panel_h,
    };
    let left = IntRect {
        x: clamp_x(sel.x - margin - panel_w),
        y: centered_y(),
        width: panel_w,
        height: panel_h,
    };
    let fits = |panel: IntRect| {
        panel.x >= 0 && panel.y >= 0 && panel.right() <= sw && panel.bottom() <= sh
    };
    let clear = |panel: IntRect| !intersects(panel, sel);
    let overlap_area = |panel: IntRect| -> i64 {
        let x = (panel.right().min(sel.right()) - panel.x.max(sel.x)).max(0);
        let y = (panel.bottom().min(sel.bottom()) - panel.y.max(sel.y)).max(0);
        i64::from(x) * i64::from(y)
    };
    let free_right = sw - sel.right();
    let free_left = sel.x;
    // 侧面只接受「一行高度」能放在选区旁边的候选,不再把按钮收成竖条。
    let candidates = [below, above, right, left];
    let usable: Vec<(usize, IntRect)> = candidates
        .iter()
        .copied()
        .enumerate()
        .filter(|(_, panel)| fits(*panel) && clear(*panel))
        .collect();
    if let Some((_, panel)) = usable
        .iter()
        .find(|(index, _)| *index == 0)
        .or_else(|| usable.iter().find(|(index, _)| *index == 1))
        .or_else(|| {
            usable
                .iter()
                .filter(|(index, _)| *index >= 2)
                .max_by_key(|(index, _)| {
                    let free = if *index == 2 { free_right } else { free_left };
                    (free, -(*index as i64))
                })
        })
    {
        return (*panel, true);
    }
    let fallback = candidates
        .into_iter()
        .filter(|panel| fits(*panel))
        .min_by_key(|panel| overlap_area(*panel))
        .unwrap_or(below);
    (fallback, false)
}

fn layout_buttons(
    metrics: ChromeMetrics,
    panel: IntRect,
    actions: &[SelectionAction],
) -> Vec<(SelectionAction, IntRect)> {
    let mut x = panel.x;
    actions
        .iter()
        .map(|action| {
            let width = toolbar_button_width(metrics, *action);
            let rect = IntRect {
                x,
                y: panel.y,
                width,
                height: metrics.bar_button,
            };
            x += width;
            (*action, rect)
        })
        .collect()
}

/// 统一横条:永远一行,优先贴选区下缘,放不下改上缘。
/// 一行仍宽于可用宽度时,多出来的项进入 `menu`,不换行,也不收成侧面竖条。
/// 上下都没有外侧空间时,才把这一行放到左右剩余宽度里(高度仍是一行)。
pub fn unified_toolbar(
    metrics: ChromeMetrics,
    selection: PhysicalRect,
    screen: (u32, u32),
    flags: FeatureFlags,
    text_input: bool,
) -> Option<UnifiedToolbar> {
    let preferred = toolbar_buttons(flags, text_input);
    if preferred.is_empty() && pinned_menu_actions(flags).is_empty() {
        return None;
    }
    let sw = screen.0 as i32;
    let sh = screen.1 as i32;
    let sel = IntRect::from(selection);
    let margin = metrics.bar_margin;
    let height = metrics.bar_button;
    let menu_seed = pinned_menu_actions(flags);
    let (row, menu) = fit_toolbar_row(metrics, preferred, menu_seed, sw);
    if row.is_empty() {
        return None;
    }
    let mut width = row_width(metrics, &row);
    let (below_ok, above_ok) = {
        let below_y = sel.bottom() + margin;
        let above_y = sel.y - margin - height;
        (
            below_y >= 0 && below_y + height <= sh,
            above_y >= 0 && above_y + height <= sh,
        )
    };
    // 上下都贴不住时,按侧面剩余宽度再溢出,让这一行仍能放在选区外。
    let (row, menu) = if !below_ok && !above_ok {
        let side = (sw - sel.right()).max(sel.x).saturating_sub(margin);
        if side > 0 && width > side {
            fit_toolbar_row(
                metrics,
                row.into_iter()
                    .filter(|action| *action != SelectionAction::More)
                    .collect(),
                menu,
                side,
            )
        } else {
            (row, menu)
        }
    } else {
        (row, menu)
    };
    width = row_width(metrics, &row);
    let (panel, _) = place_toolbar_row(width, height, margin, sel, sw, sh);
    Some(UnifiedToolbar {
        panel,
        buttons: layout_buttons(metrics, panel, &row),
        menu,
    })
}

/// 菜单行宽跟最长标签 + 右侧快捷键提示走,避免留白过大或文字与快捷键碰撞。
pub fn menu_row_width(metrics: ChromeMetrics, items: &[SelectionAction]) -> i32 {
    let mut text_w = 0i32;
    let mut shortcut_w = 0i32;
    let shortcut_font = (metrics.menu_font * 0.84).round().max(10.0);
    for action in items {
        let label = action_label(*action);
        let measured = text::measure_ui_width(&label, metrics.menu_font)
            .unwrap_or(metrics.menu_font * label.chars().count() as f32);
        text_w = text_w.max(measured.ceil() as i32);
        if let Some(shortcut) = action_shortcut(*action) {
            let sw = text::measure_ui_width(&shortcut, shortcut_font)
                .unwrap_or(shortcut_font * 0.65 * shortcut.len() as f32);
            shortcut_w = shortcut_w.max(sw.ceil() as i32);
        }
    }
    let shortcut_col = if shortcut_w > 0 {
        (12.0 * metrics.scale).round() as i32 + shortcut_w
    } else {
        0
    };
    (metrics.menu_text_x + text_w + shortcut_col + metrics.menu_pad * 2)
        .max((118.0 * metrics.scale).round() as i32)
}

/// 优先朝远离选区的方向展开。空间不足时先省去间距，再考虑反向。
pub fn more_panel(
    metrics: ChromeMetrics,
    selection: Option<PhysicalRect>,
    anchor: IntRect,
    toolbar: Option<IntRect>,
    screen: (u32, u32),
    items: &[SelectionAction],
) -> IntRect {
    let width = menu_row_width(metrics, items) + metrics.menu_pad * 2;
    let content_h = items.len() as i32 * metrics.menu_item_h + metrics.menu_pad * 2;
    // 超出屏幕时面板停在屏内,列表内部再滚动;名称不被裁到面板外。
    let height = content_h
        .min(screen.1 as i32)
        .max(metrics.menu_item_h + metrics.menu_pad * 2);
    let mut panel = IntRect {
        x: (anchor.right() - width).clamp(0, (screen.0 as i32 - width).max(0)),
        y: (anchor.y - height).clamp(0, (screen.1 as i32 - height).max(0)),
        width,
        height,
    };
    if let Some(toolbar) = toolbar {
        let below = selection.is_some_and(|rect| toolbar.y >= IntRect::from(rect).bottom());
        let gap = (6.0 * metrics.scale).round() as i32;
        for down in [below, !below] {
            let room = if down {
                screen.1 as i32 - toolbar.bottom()
            } else {
                toolbar.y
            };
            if room >= height {
                let space = gap.min(room - height);
                panel.y = if down {
                    toolbar.bottom() + space
                } else {
                    toolbar.y - height - space
                };
                break;
            }
        }
    }
    panel
}

/// 「更多」面板逐动作矩形,顺序与 `items` 一致(与绘制共用,保证 hitbox 一致)。
pub fn more_item_rects(
    metrics: ChromeMetrics,
    panel: IntRect,
    items: &[SelectionAction],
) -> Vec<(SelectionAction, IntRect)> {
    scrolled_action_rects(metrics, panel, items, 0, false)
}

/// `scroll` 为列表内部滚动(像素,向下为正)。只返回完整落在面板内的行,名称不被裁切。
pub fn scrolled_action_rects(
    metrics: ChromeMetrics,
    panel: IntRect,
    items: &[SelectionAction],
    scroll: i32,
    separate_last: bool,
) -> Vec<(SelectionAction, IntRect)> {
    let last = items.len().saturating_sub(1);
    let width = menu_row_width(metrics, items);
    items
        .iter()
        .enumerate()
        .filter_map(|(index, action)| {
            let extra = if separate_last && index == last {
                metrics.menu_separator_h
            } else {
                0
            };
            let rect = IntRect {
                x: panel.x + metrics.menu_pad,
                y: panel.y + metrics.menu_pad + index as i32 * metrics.menu_item_h + extra - scroll,
                width,
                height: metrics.menu_item_h,
            };
            (rect.y >= panel.y && rect.bottom() <= panel.bottom()).then_some((*action, rect))
        })
        .collect()
}

pub fn menu_scroll_max(metrics: ChromeMetrics, items: &[SelectionAction], panel: IntRect) -> i32 {
    let content = items.len() as i32 * metrics.menu_item_h + metrics.menu_pad * 2;
    (content - panel.height).max(0)
}

pub fn menu_panel(
    metrics: ChromeMetrics,
    anchor: (i32, i32),
    screen: (u32, u32),
    items: &[SelectionAction],
) -> IntRect {
    let width = menu_row_width(metrics, items) + metrics.menu_pad * 2;
    let separate = items.last() == Some(&SelectionAction::Cancel);
    let content = items.len() as i32 * metrics.menu_item_h
        + metrics.menu_pad * 2
        + if separate {
            metrics.menu_separator_h
        } else {
            0
        };
    let height = content
        .min(screen.1 as i32)
        .max(metrics.menu_item_h + metrics.menu_pad * 2);
    IntRect {
        x: anchor.0.clamp(0, (screen.0 as i32 - width).max(0)),
        y: anchor.1.clamp(0, (screen.1 as i32 - height).max(0)),
        width,
        height,
    }
}

pub fn menu_item_rects(
    metrics: ChromeMetrics,
    panel: IntRect,
    items: &[SelectionAction],
) -> Vec<(SelectionAction, IntRect)> {
    let separate = items.last() == Some(&SelectionAction::Cancel);
    scrolled_action_rects(metrics, panel, items, 0, separate)
}

/// 「取消」分隔线的 y 坐标(菜单至少含取消项时才有意义)。
pub fn menu_separator_y(metrics: ChromeMetrics, panel: IntRect, items: &[SelectionAction]) -> i32 {
    panel.y + metrics.menu_pad + items.len().saturating_sub(1) as i32 * metrics.menu_item_h
}

/// 圆角放大镜取色卡的一次布局派生:采样窗口、放大块、色块/HEX 行与 C 键复制提示
/// 随 `scale` (1.0–4.0) 同步缩放,保证高分屏下视觉体量与文字清晰度一致。
#[derive(Debug, Clone, Copy)]
struct MagLayout {
    scale: f32,
    /// 源采样半径(物理像素)。
    half: i32,
    /// 单个源像素放大后的块边长(物理像素,随 scale 等比)。
    block: i32,
    /// 放大区边长 = (2*half+1)*block。
    edge: i32,
    pad: i32,
    gap: i32,
    row_gap: i32,
    viewport_radius: i32,
    panel_max: i32,
    swatch: i32,
    swatch_gap: i32,
    hex_row_w: i32,
    hex_row_h: i32,
    rgb_row_w: i32,
    rgb_row_h: i32,
    rgb_font: f32,
    hint_w: i32,
    hint_row_h: i32,
    font: f32,
    hint_font: f32,
    offset: i32,
}

fn mag_layout(scale: f32) -> MagLayout {
    let scale = if scale.is_finite() {
        scale.clamp(1.0, 4.0)
    } else {
        1.0
    };
    let block = ((MAG_ZOOM as f32) * scale).round().max(MAG_ZOOM as f32) as i32;
    let max_edge = ((MAG_MAX_EDGE as f32) * scale).round() as i32;
    let half = MAG_HALF
        .min((max_edge / block).saturating_sub(1) / 2)
        .max(1);
    let edge = (half * 2 + 1) * block;
    let pad = (8.0 * scale).round().max(6.0) as i32;
    let gap = (6.0 * scale).round().max(4.0) as i32;
    let row_gap = (3.0 * scale).round().max(2.0) as i32;
    let viewport_radius = (8.0 * scale).round().max(6.0) as i32;
    let panel_max = ((MAG_PANEL_MAX as f32) * scale).round() as i32;
    let inner_max = (panel_max - pad * 2).max(edge);
    let swatch_gap = (7.0 * scale).round().max(5.0) as i32;

    let mut font = (MAG_FONT * scale).round().clamp(10.0, 52.0);
    let (swatch, hex_row_w) = loop {
        let text = text::measure_ui_stable_width(MAG_READOUT_SAMPLE, font)
            .unwrap_or(font * 0.72 * MAG_READOUT_SAMPLE.len() as f32);
        let swatch = (font.round() as i32).max((12.0 * scale).round() as i32);
        let width = swatch + swatch_gap + text.ceil() as i32;
        if width <= inner_max || font <= 9.0 {
            break (swatch, width);
        }
        font -= 1.0;
    };
    let hex_row_h = (text::line_height(font).ceil() as i32).max(swatch);

    const RGB_SAMPLE: &str = "RGB 255, 255, 255";
    let mut rgb_font = (11.0 * scale).round().clamp(9.0, 44.0);
    let rgb_row_w = loop {
        let measured = text::measure_ui_stable_width(RGB_SAMPLE, rgb_font)
            .unwrap_or(rgb_font * 0.62 * RGB_SAMPLE.len() as f32);
        let width = measured.ceil() as i32;
        if width <= inner_max || rgb_font <= 8.5 {
            break width;
        }
        rgb_font -= 0.5;
    };
    let rgb_row_h = text::line_height(rgb_font).ceil() as i32;

    let hint = i18n::t("selection.picker.copy_hint");
    let mut hint_font = (10.5 * scale).round().clamp(9.0, 42.0);
    let hint_w = loop {
        let measured = text::measure_ui_width(&hint, hint_font)
            .unwrap_or(hint_font * 0.75 * hint.chars().count() as f32);
        let width = measured.ceil() as i32;
        if width <= inner_max || hint_font <= 8.0 {
            break width;
        }
        hint_font -= 1.0;
    };
    let hint_row_h = text::line_height(hint_font).ceil() as i32;
    let offset = ((MAG_OFFSET as f32) * scale).round().max(MAG_OFFSET as f32) as i32;

    MagLayout {
        scale,
        half,
        block,
        edge,
        pad,
        gap,
        row_gap,
        viewport_radius,
        panel_max,
        swatch,
        swatch_gap,
        hex_row_w,
        hex_row_h,
        rgb_row_w,
        rgb_row_h,
        rgb_font,
        hint_w,
        hint_row_h,
        font,
        hint_font,
        offset,
    }
}

/// 放大镜取色卡面板矩形:光标右下角偏移,贴近屏幕边缘时翻转,整体钳制屏内。
pub fn magnifier_rect(cursor: (i32, i32), screen: (u32, u32), scale: f32) -> IntRect {
    let layout = mag_layout(scale);
    let content_w = layout
        .edge
        .max(layout.hex_row_w)
        .max(layout.rgb_row_w)
        .max(layout.hint_w);
    let width = (content_w + layout.pad * 2).min(layout.panel_max);
    let height = layout.pad * 2
        + layout.edge
        + layout.gap
        + layout.hex_row_h
        + layout.row_gap
        + layout.rgb_row_h
        + layout.row_gap
        + layout.hint_row_h;
    let mut x = cursor.0 + layout.offset;
    if x + width > screen.0 as i32 {
        x = cursor.0 - width - layout.offset;
    }
    let mut y = cursor.1 + layout.offset;
    if y + height > screen.1 as i32 {
        y = cursor.1 - height - layout.offset;
    }
    IntRect {
        x: x.clamp(0, (screen.0 as i32 - width).max(0)),
        y: y.clamp(0, (screen.1 as i32 - height).max(0)),
        width,
        height,
    }
}

/// 放大镜面板命中(光标提示用;复用 `magnifier_rect` 布局,不重算)。
pub fn magnifier_hit(cursor: (i32, i32), screen: (u32, u32), scale: f32, x: i32, y: i32) -> bool {
    magnifier_rect(cursor, screen, scale).contains(x, y)
}

fn magnifier_visible(scene: &Scene) -> bool {
    scene.cursor_valid
        && scene.flags.magnifier
        && !scene.toolbar_visible
        && !scene.menu_open
        && !scene.more_open
}

fn cursor_over(scene: &Scene, rect: IntRect) -> bool {
    scene.cursor_valid && rect.contains(scene.cursor.0, scene.cursor.1)
}

pub fn handle_anchor(rect: PhysicalRect, kind: HandleKind) -> (i32, i32) {
    let x0 = rect.x as i32;
    let y0 = rect.y as i32;
    let x1 = x0 + rect.width as i32 - 1;
    let y1 = y0 + rect.height as i32 - 1;
    match kind {
        HandleKind::NorthWest => (x0, y0),
        HandleKind::North => ((x0 + x1) / 2, y0),
        HandleKind::NorthEast => (x1, y0),
        HandleKind::East => (x1, (y0 + y1) / 2),
        HandleKind::SouthEast => (x1, y1),
        HandleKind::South => ((x0 + x1) / 2, y1),
        HandleKind::SouthWest => (x0, y1),
        HandleKind::West => (x0, (y0 + y1) / 2),
    }
}

/// 8 向手柄命中(命中半径经 metrics 随 scale 派生);角手柄优先于边手柄。
pub fn handle_hit(
    metrics: ChromeMetrics,
    rect: PhysicalRect,
    x: i32,
    y: i32,
) -> Option<HandleKind> {
    let radius = metrics.handle_hit_radius;
    for kind in CORNER_HANDLES {
        let (hx, hy) = handle_anchor(rect, kind);
        if (x - hx).abs() <= radius && (y - hy).abs() <= radius {
            return Some(kind);
        }
    }
    for kind in EDGE_HANDLES {
        let (hx, hy) = handle_anchor(rect, kind);
        if (x - hx).abs() <= radius && (y - hy).abs() <= radius {
            return Some(kind);
        }
    }
    None
}

/// 边缘拉伸命中:边线 ±edge_hit_radius 的整条边带(调用方保证手柄优先判定,
/// 因此角/边中手柄区域不会落到这里)。拖动=沿该边法向轴 resize。
pub fn edge_hit(metrics: ChromeMetrics, rect: PhysicalRect, x: i32, y: i32) -> Option<EdgeKind> {
    let radius = metrics.edge_hit_radius;
    let r = IntRect::from(rect);
    let x1 = r.right() - 1;
    let y1 = r.bottom() - 1;
    let in_x = x >= r.x - radius && x <= x1 + radius;
    let in_y = y >= r.y - radius && y <= y1 + radius;
    if (y - r.y).abs() <= radius && in_x {
        return Some(EdgeKind::North);
    }
    if (y - y1).abs() <= radius && in_x {
        return Some(EdgeKind::South);
    }
    if (x - r.x).abs() <= radius && in_y {
        return Some(EdgeKind::West);
    }
    if (x - x1).abs() <= radius && in_y {
        return Some(EdgeKind::East);
    }
    None
}

/// 尺寸徽标文本:「宽 × 高 · 左, 上」,例如 "123 × 45 · 10, 20"。
pub fn size_readout(rect: PhysicalRect) -> String {
    format!("{} × {} · {}, {}", rect.width, rect.height, rect.x, rect.y)
}

/// 尺寸徽标放在目标矩形的哪一只角外侧:离光标热点最远,且整块仍在画面内。
/// `avoid` 是不透明横条。不压光标且仍在屏内的角里,先排除与横条相交的候选,
/// 再取离光标最远的角。没有横条时与原先一致。四角都放不下时,把最远角钳进画面。
/// 距离相同优先左上。
#[allow(clippy::too_many_arguments)]
pub fn place_size_badge(
    target: PhysicalRect,
    cursor: (i32, i32),
    screen: (u32, u32),
    width: i32,
    height: i32,
    margin: i32,
    avoid: Option<IntRect>,
) -> IntRect {
    let sel = IntRect::from(target);
    let sw = screen.0 as i32;
    let sh = screen.1 as i32;
    // 顺序即平局优先级:左上、右上、左下、右下。
    let anchors = [
        (
            (sel.x, sel.y),
            IntRect {
                x: sel.x,
                y: sel.y - height - margin,
                width,
                height,
            },
        ),
        (
            (sel.right(), sel.y),
            IntRect {
                x: sel.right() - width,
                y: sel.y - height - margin,
                width,
                height,
            },
        ),
        (
            (sel.x, sel.bottom()),
            IntRect {
                x: sel.x,
                y: sel.bottom() + margin,
                width,
                height,
            },
        ),
        (
            (sel.right(), sel.bottom()),
            IntRect {
                x: sel.right() - width,
                y: sel.bottom() + margin,
                width,
                height,
            },
        ),
    ];
    let distance = |point: (i32, i32)| {
        let dx = i64::from(point.0) - i64::from(cursor.0);
        let dy = i64::from(point.1) - i64::from(cursor.1);
        dx * dx + dy * dy
    };
    let inside = |panel: IntRect| {
        panel.width > 0
            && panel.height > 0
            && panel.x >= 0
            && panel.y >= 0
            && panel.right() <= sw
            && panel.bottom() <= sh
    };
    let blocked = |panel: IntRect| avoid.is_some_and(|bar| intersects(panel, bar));
    let pick = |avoid_cursor: bool, avoid_bar: bool| {
        let mut best: Option<(i64, usize, IntRect)> = None;
        for (rank, (point, panel)) in anchors.iter().copied().enumerate() {
            if !inside(panel) || (avoid_cursor && panel.contains(cursor.0, cursor.1)) {
                continue;
            }
            if avoid_bar && blocked(panel) {
                continue;
            }
            let dist = distance(point);
            let replace = match best {
                None => true,
                Some((best_dist, best_rank, _)) => {
                    dist > best_dist || (dist == best_dist && rank < best_rank)
                }
            };
            if replace {
                best = Some((dist, rank, panel));
            }
        }
        best
    };
    if let Some((_, _, panel)) = pick(true, true)
        .or_else(|| pick(true, false))
        .or_else(|| pick(false, false))
    {
        return panel;
    }
    let mut farthest = 0usize;
    let mut best_dist = -1i64;
    for (rank, (point, _)) in anchors.iter().enumerate() {
        let dist = distance(*point);
        if dist > best_dist {
            best_dist = dist;
            farthest = rank;
        }
    }
    clamp_badge(anchors[farthest].1, sw, sh)
}

fn clamp_badge(mut panel: IntRect, sw: i32, sh: i32) -> IntRect {
    if sw <= 0 || sh <= 0 {
        return IntRect {
            x: 0,
            y: 0,
            width: 0,
            height: 0,
        };
    }
    panel.width = panel.width.min(sw).max(0);
    panel.height = panel.height.min(sh).max(0);
    panel.x = panel.x.clamp(0, sw - panel.width);
    panel.y = panel.y.clamp(0, sh - panel.height);
    panel
}

/// 光标物理坐标读数,例如 "10, 20"。
pub fn coordinate_readout(x: i32, y: i32) -> String {
    format!("{}, {}", x, y)
}

pub fn rgb_readout(pixel: [u8; 4]) -> String {
    format!("R {} G {} B {}", pixel[0], pixel[1], pixel[2])
}

pub fn hex_readout(pixel: [u8; 4]) -> String {
    format!("#{:02X}{:02X}{:02X}", pixel[0], pixel[1], pixel[2])
}

/// 将 sRGB 8 位通道转换为 HSL `(hue 0..360, saturation 0..=100, lightness 0..=100)`。
pub fn rgb_to_hsl(r: u8, g: u8, b: u8) -> (u16, u8, u8) {
    let rf = f64::from(r) / 255.0;
    let gf = f64::from(g) / 255.0;
    let bf = f64::from(b) / 255.0;
    let max = rf.max(gf).max(bf);
    let min = rf.min(gf).min(bf);
    let delta = max - min;
    let l = (max + min) * 0.5;
    let (h, s) = if delta < f64::EPSILON {
        (0.0, 0.0)
    } else {
        let denom = 1.0 - (2.0 * l - 1.0).abs();
        let s = if denom > f64::EPSILON {
            (delta / denom).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let raw_h = if (max - rf).abs() < f64::EPSILON {
            ((gf - bf) / delta).rem_euclid(6.0)
        } else if (max - gf).abs() < f64::EPSILON {
            (bf - rf) / delta + 2.0
        } else {
            (rf - gf) / delta + 4.0
        };
        ((raw_h * 60.0).rem_euclid(360.0), s)
    };
    let h_deg = (h.round() as u16) % 360;
    let s_pct = (s * 100.0).round().clamp(0.0, 100.0) as u8;
    let l_pct = (l * 100.0).round().clamp(0.0, 100.0) as u8;
    (h_deg, s_pct, l_pct)
}

pub fn hsl_readout(pixel: [u8; 4]) -> String {
    let (h, s, l) = rgb_to_hsl(pixel[0], pixel[1], pixel[2]);
    format!("hsl({h}, {s}%, {l}%)")
}

/// 按当前激活格式格式化像素色值，供放大镜显示与 C 键复制共用。
pub fn format_color(pixel: [u8; 4], format: ColorFormat) -> String {
    match format {
        ColorFormat::Hex => hex_readout(pixel),
        ColorFormat::Rgb => format!("rgb({}, {}, {})", pixel[0], pixel[1], pixel[2]),
        ColorFormat::Hsl => hsl_readout(pixel),
    }
}

/// 放大镜读数只保留 HEX。RGB 与坐标和色值重复,小字号下又糊又占宽。
pub fn magnifier_readout_line(_cursor: (i32, i32), pixel: [u8; 4]) -> String {
    hex_readout(pixel)
}

/// 冻结帧像素采样(越界钳制到边缘,返回 RGBA)。
pub fn sample_pixel(frame: &Frame, x: i32, y: i32) -> [u8; 4] {
    let x = x.clamp(0, frame.width as i32 - 1) as u32;
    let y = y.clamp(0, frame.height as i32 - 1) as u32;
    let i = ((y * frame.width + x) * 4) as usize;
    let mut pixel = [0u8; 4];
    if i + 3 < frame.rgba.len() {
        pixel.copy_from_slice(&frame.rgba[i..i + 4]);
    }
    pixel
}

/// 已确认标注在选区内的烘焙结果缓存;revision + 选区矩形变化即失效。
struct AnnotationCache {
    revision: u64,
    selection: PhysicalRect,
    region: Vec<u8>,
}

/// CPU 合成器:持有冻结帧原件与预计算的暗幕帧;chrome 尺寸随 frame.scale 等比。
pub struct Composer {
    width: u32,
    height: u32,
    scale: f32,
    /// 全部 chrome 的物理尺寸(布局/绘制/命中同源,ADR-15)。
    metrics: ChromeMetrics,
    palette: Palette,
    original: Vec<u8>,
    dimmed: Vec<u8>,
    /// 即时标注的选区烘焙缓存(逐笔重绘不重复应用已确认图元)。
    annotation_cache: RefCell<Option<AnnotationCache>>,
    /// 样式条位于主行外侧,工具切换/关闭时必须同时擦除上一帧的位置。
    previous_style_bounds: RefCell<Option<IntRect>>,
    /// 窗口模式上一帧的视觉包围盒（用于增量脏矩形擦除与跨模式切换零残影）。
    previous_window_bounds: RefCell<Option<IntRect>>,
    /// 上一帧是否处于像素标尺或选定态独立取色模式（退出时触发整帧刷新消除残影）。
    previous_probe_active: std::cell::Cell<bool>,
    /// 整帧工作区(Fullscreen):不铺暗幕、不挖洞、不画裁剪手柄/徽标,只在
    /// 原图上叠加即时标注与动作条(ADR-2 / Web 工作区 `fixed` 同构)。
    workspace_fixed: bool,
}

/// 跟当前工具走的样式控件。没选中工具时不出现。
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum StyleChip {
    Mode(ToolMode),
    Color(&'static str),
    Width(f64),
    TextSize(f64),
    /// 序号起始值步进(正负)。
    NumberStep(i32),
    /// 序号当前步数只读显示。
    NumberValue,
    Zoom(f64),
    Dim(f64),
    Sticker(&'static str),
    Erase(Option<&'static str>),
}

impl StyleChip {
    fn selected(self, overlay: &AnnotationOverlay) -> bool {
        match self {
            Self::Mode(mode) => overlay.mode == Some(mode),
            Self::Color(color) => overlay.options.color == color,
            Self::Width(width) => overlay.options.stroke_width.unwrap_or(3.0) == width,
            Self::TextSize(size) => overlay.options.text_size == Some(size),
            Self::Zoom(zoom) => overlay.magnifier_zoom == zoom,
            Self::Dim(dim) => overlay.spotlight_dim == dim,
            Self::Sticker(id) => overlay.sticker_id == id,
            Self::Erase(color) => overlay.erase_color == color,
            Self::NumberStep(_) | Self::NumberValue => false,
        }
    }
}

/// 与预览编辑器 `registry::STYLE_COLORS` 对齐的 7 色板（含紫与纯白）。
const STYLE_COLORS: [&str; 7] = crate::ui::annotation::registry::STYLE_COLORS;
const STYLE_WIDTHS: [f64; 3] = [2.0, 3.0, 5.0];
const STYLE_TEXT_SIZES: [f64; 3] = [12.0, 16.0, 22.0];
const STYLE_ZOOMS: [f64; 4] = [2.0, 3.0, 4.0, 6.0];
const STYLE_DIMS: [f64; 3] = [0.35, 0.55, 0.75];

/// 箭头要颜色和线宽,不要字号;文字才有字号;序号才有起始值与当前步数。
/// 倍率、暗度、贴纸、擦除只在对应工具上出现。
pub fn style_chips(tool: AnnotationTool) -> Vec<StyleChip> {
    let mut chips = Vec::new();
    match tool {
        AnnotationTool::Arrow => {
            chips.push(StyleChip::Mode(ToolMode::Arrow));
            chips.push(StyleChip::Mode(ToolMode::Line));
            push_colors(&mut chips);
            push_widths(&mut chips);
        }
        AnnotationTool::Rect | AnnotationTool::Ellipse => {
            push_colors(&mut chips);
            push_widths(&mut chips);
        }
        AnnotationTool::Highlighter => {
            chips.push(StyleChip::Mode(ToolMode::Highlighter));
            chips.push(StyleChip::Mode(ToolMode::Pen));
            push_colors(&mut chips);
            push_widths(&mut chips);
        }
        AnnotationTool::Mosaic => {
            chips.push(StyleChip::Mode(ToolMode::Mosaic));
            chips.push(StyleChip::Mode(ToolMode::Blur));
        }
        AnnotationTool::Text | AnnotationTool::Bubble => {
            push_colors(&mut chips);
            for size in STYLE_TEXT_SIZES {
                chips.push(StyleChip::TextSize(size));
            }
        }
        AnnotationTool::Number => {
            push_colors(&mut chips);
            chips.push(StyleChip::NumberStep(-1));
            chips.push(StyleChip::NumberValue);
            chips.push(StyleChip::NumberStep(1));
        }
        AnnotationTool::Spotlight => {
            for dim in STYLE_DIMS {
                chips.push(StyleChip::Dim(dim));
            }
        }
        AnnotationTool::Magnifier => {
            push_colors(&mut chips);
            for zoom in STYLE_ZOOMS {
                chips.push(StyleChip::Zoom(zoom));
            }
        }
        AnnotationTool::Sticker => {
            for (id, _) in crate::annotate::stickers::STICKERS {
                chips.push(StyleChip::Sticker(id));
            }
        }
        AnnotationTool::Erase => {
            chips.push(StyleChip::Erase(None));
            for color in STYLE_COLORS {
                chips.push(StyleChip::Erase(Some(color)));
            }
        }
    }
    chips
}

fn push_colors(chips: &mut Vec<StyleChip>) {
    for color in STYLE_COLORS {
        chips.push(StyleChip::Color(color));
    }
}

fn push_widths(chips: &mut Vec<StyleChip>) {
    for width in STYLE_WIDTHS {
        chips.push(StyleChip::Width(width));
    }
}

fn style_chip_label(chip: StyleChip) -> String {
    match chip {
        StyleChip::Mode(mode) => action_label(SelectionAction::Mode(mode)),
        StyleChip::Color(color) | StyleChip::Erase(Some(color)) => color.to_string(),
        StyleChip::Erase(None) => i18n::t("selection.style.erase_auto"),
        StyleChip::Width(width) => format!("{width:.0}"),
        StyleChip::TextSize(size) => format!("{size:.0}"),
        StyleChip::NumberStep(step) => {
            if step < 0 {
                "−".to_string()
            } else {
                "+".to_string()
            }
        }
        StyleChip::NumberValue => "999".to_string(),
        StyleChip::Zoom(zoom) => format!("{zoom:.0}×"),
        StyleChip::Dim(dim) => format!("{:.0}%", dim * 100.0),
        StyleChip::Sticker(id) => crate::ui::annotation::registry::sticker_label(id),
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct StyleStrip {
    pub panel: IntRect,
    pub chips: Vec<(StyleChip, IntRect)>,
}

fn style_chip_group(chip: StyleChip) -> u8 {
    match chip {
        StyleChip::Mode(_) => 0,
        StyleChip::Erase(None) => 1,
        StyleChip::Color(_) | StyleChip::Erase(Some(_)) => 2,
        StyleChip::Width(_)
        | StyleChip::TextSize(_)
        | StyleChip::NumberStep(_)
        | StyleChip::NumberValue
        | StyleChip::Zoom(_)
        | StyleChip::Dim(_)
        | StyleChip::Sticker(_) => 3,
    }
}

/// 二级样式条(现代悬浮胶囊):比主工具岛更紧凑,带胶囊两端留白并贴在工具条外侧,
/// 不压选区也不压主行按钮;窄屏时按顺序裁减放不下的项。
pub fn style_strip(
    metrics: ChromeMetrics,
    toolbar: IntRect,
    selection: PhysicalRect,
    screen: (u32, u32),
    tool: AnnotationTool,
) -> Option<StyleStrip> {
    let chips = style_chips(tool);
    if chips.is_empty() {
        return None;
    }
    let height = ((metrics.bar_button as f32) * 0.85)
        .round()
        .max((34.0 * metrics.scale).round()) as i32;
    let cap_pad = (6.0 * metrics.scale).round().max(4.0) as i32;
    let gap = (8.0 * metrics.scale).round().max(6.0) as i32;
    let font = (metrics.bar_font * 0.92).round().max(11.0);
    let sticker_icon = (16.0 * metrics.scale).round().max(14.0) as i32;
    let sticker_gap = (5.0 * metrics.scale).round().max(4.0) as i32;
    let widths: Vec<i32> = chips
        .iter()
        .map(|chip| {
            if matches!(chip, StyleChip::Color(_) | StyleChip::Erase(Some(_))) {
                return ((height as f32) * 0.88).round() as i32;
            }
            if matches!(chip, StyleChip::Width(_)) {
                return ((height as f32) * 0.94).round() as i32;
            }
            if matches!(chip, StyleChip::NumberValue) {
                let measured = text::measure_ui_stable_width("999", font).unwrap_or(font * 2.0);
                return (measured.ceil() as i32 + (10.0 * metrics.scale).round() as i32)
                    .max((30.0 * metrics.scale).round() as i32);
            }
            let label = style_chip_label(*chip);
            let measured = text::measure_ui_width(&label, font)
                .unwrap_or(font * label.chars().count() as f32);
            if matches!(chip, StyleChip::Sticker(_)) {
                return (sticker_icon + sticker_gap + measured.ceil() as i32 + metrics.bar_pad_x * 2)
                    .max(height);
            }
            (measured.ceil() as i32 + metrics.bar_pad_x * 2).max(height)
        })
        .collect();
    let sw = screen.0 as i32;
    let sh = screen.1 as i32;
    let sel = IntRect::from(selection);
    let mut count = chips.len();
    while count > 0 {
        let width: i32 = cap_pad * 2 + widths.iter().take(count).sum::<i32>();
        if width > sw {
            count -= 1;
            continue;
        }
        let mut panel = IntRect {
            x: (toolbar.center().0 - width / 2).clamp(0, (sw - width).max(0)),
            y: 0,
            width,
            height,
        };
        let below = toolbar.bottom() + gap;
        let above = toolbar.y - gap - height;
        if below + height <= sh && !intersects(shift_y(panel, below), sel) {
            panel.y = below;
        } else if above >= 0 && !intersects(shift_y(panel, above), sel) {
            panel.y = above;
        } else {
            count -= 1;
            continue;
        }
        if intersects(panel, toolbar) || intersects(panel, sel) {
            count -= 1;
            continue;
        }
        let mut x = panel.x + cap_pad;
        let placed = chips
            .iter()
            .zip(widths.iter())
            .take(count)
            .map(|(chip, chip_w)| {
                let rect = IntRect {
                    x,
                    y: panel.y,
                    width: *chip_w,
                    height,
                };
                x += chip_w;
                (*chip, rect)
            })
            .collect();
        return Some(StyleStrip {
            panel,
            chips: placed,
        });
    }
    None
}

fn shift_y(mut rect: IntRect, y: i32) -> IntRect {
    rect.y = y;
    rect
}

impl Composer {
    pub fn new(frame: &Frame) -> Result<Self, CaptureError> {
        validate_frame(frame)?;
        let mut dimmed = frame.rgba.clone();
        for px in dimmed.chunks_exact_mut(4) {
            px[0] = (px[0] as u16 * DIM_KEEP / 100) as u8;
            px[1] = (px[1] as u16 * DIM_KEEP / 100) as u8;
            px[2] = (px[2] as u16 * DIM_KEEP / 100) as u8;
        }
        let scale = if frame.scale.is_finite() && frame.scale > 0.25 {
            (frame.scale as f32).min(4.0)
        } else {
            1.0
        };
        Ok(Self {
            width: frame.width,
            height: frame.height,
            scale,
            metrics: ChromeMetrics::for_scale(scale),
            palette: crate::context::get()
                .map(|context| {
                    let theme = Theme::from_settings(&context.settings());
                    theme.palette(system_prefers_dark().unwrap_or(false))
                })
                .unwrap_or_else(|| Palette::new(Accent::Cobalt, false)),
            original: frame.rgba.clone(),
            dimmed,
            annotation_cache: RefCell::new(None),
            previous_style_bounds: RefCell::new(None),
            previous_window_bounds: RefCell::new(None),
            previous_probe_active: std::cell::Cell::new(false),
            workspace_fixed: false,
        })
    }

    /// R3: 计算选区像素标尺当前读数（手动拉线优先，否则取光标四向高对比边缘自动间距）。
    pub fn ruler_readout(
        &self,
        cursor: (i32, i32),
        line: Option<((i32, i32), (i32, i32))>,
        scale: f32,
    ) -> Option<String> {
        let sf = f64::from(scale.max(1.0));
        if let Some((a, b)) = line {
            let dx = f64::from(b.0 - a.0);
            let dy = f64::from(b.1 - a.1);
            if dx.hypot(dy) >= 1.0 {
                return Some(crate::annotate::format_ruler_label(dx, dy, sf));
            }
        }
        let edges = crate::annotate::measure_contrast_edges(
            &self.original,
            self.width,
            self.height,
            cursor.0,
            cursor.1,
        )?;
        let w = crate::annotate::format_ruler_label(f64::from(edges.horizontal_px()), 0.0, sf);
        let h = crate::annotate::format_ruler_label(0.0, f64::from(edges.vertical_px()), sf);
        Some(format!("{w} × {h}"))
    }

    /// 离屏渲染使用指定的主题。
    pub(crate) fn with_palette(mut self, palette: Palette) -> Self {
        self.palette = palette;
        self
    }

    pub fn with_workspace_fixed(mut self, fixed: bool) -> Self {
        self.workspace_fixed = fixed;
        self
    }

    pub fn workspace_fixed(&self) -> bool {
        self.workspace_fixed
    }

    fn background(&self) -> &[u8] {
        if self.workspace_fixed {
            &self.original
        } else {
            &self.dimmed
        }
    }

    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// 采样冻结帧原件(物理像素坐标,越界钳制)。
    pub fn sample(&self, x: i32, y: i32) -> [u8; 4] {
        let x = x.clamp(0, self.width as i32 - 1);
        let y = y.clamp(0, self.height as i32 - 1);
        let i = ((y as u32 * self.width + x as u32) * 4) as usize;
        let mut pixel = [0u8; 4];
        if i + 3 < self.original.len() {
            pixel.copy_from_slice(&self.original[i..i + 4]);
        }
        pixel
    }

    /// 合成完整一帧(长度等于冻结帧的 RGBA 缓冲)。
    pub fn compose(&self, scene: &Scene) -> Vec<u8> {
        let mut out = self.background().to_vec();
        self.compose_into(scene, &mut out);
        out
    }

    /// 合成完整一帧并叠加即时标注层(R21):已确认图元 + 草稿 + 文本编辑 +
    /// 标注工具条。渲染复用 `annotate::raster` 的图元绘制,与最终
    /// `rasterize` 同几何/颜色,保证所见即所得。
    pub fn compose_with_overlay(&self, scene: &Scene, overlay: &AnnotationOverlay) -> Vec<u8> {
        let mut out = self.background().to_vec();
        self.compose_into_with_overlay(scene, overlay, &mut out);
        out
    }

    /// 就地合成;`out` 长度必须与冻结帧一致(先整体写为暗幕)。
    /// 合成顺序:暗幕→开洞→标注内容→描边→手柄→徽标→R7 悬停吸附高亮
    /// (尚无选区时)→统一横条/菜单→放大镜→hover 提示。
    pub fn compose_into(&self, scene: &Scene, out: &mut [u8]) {
        self.compose_into_inner(scene, None, out, None);
    }

    /// 叠加标注层版本的就地合成;标注层先于全部 chrome 绘制(见 `compose_into`)。
    pub fn compose_into_with_overlay(
        &self,
        scene: &Scene,
        overlay: &AnnotationOverlay,
        out: &mut [u8],
    ) {
        self.compose_into_inner(scene, Some(overlay), out, None);
    }

    /// 完整合成窗口模式一帧（聚光灯聚焦 + 信息胶囊 + 底部 Window HUD + 锁定动作条 / 速搜抽屉）。
    pub fn compose_window(&self, scene: &Scene, window: &WindowOverlay) -> Vec<u8> {
        let mut out = self.dimmed.clone();
        self.compose_into_window(scene, window, &mut out);
        out
    }

    /// 就地完整合成窗口模式一帧（整帧暗幕底 + 聚光灯开洞 + 全部窗口 chrome）。
    pub fn compose_into_window(&self, scene: &Scene, window: &WindowOverlay, out: &mut [u8]) {
        out.copy_from_slice(&self.dimmed);
        self.draw_window_overlay(scene, window, out, None);
    }

    /// 窗口模式增量脏矩形合成：仅恢复上一帧与当前帧视觉包围盒的并集，
    /// 保证与 `compose_window` 逐字节完全等价。
    pub fn compose_into_dirty_window(
        &self,
        scene: &Scene,
        window: &WindowOverlay,
        out: &mut [u8],
        prev: Option<&Scene>,
    ) -> IntRect {
        let screen = (self.width as i32, self.height as i32);
        let full = IntRect {
            x: 0,
            y: 0,
            width: screen.0,
            height: screen.1,
        };
        let current_bounds = self.window_visual_bounds(scene, window, screen);
        let prev_bounds = self.previous_window_bounds.replace(Some(current_bounds));
        if prev.is_none() || prev_bounds.is_none() {
            self.compose_into_window(scene, window, out);
            return full;
        }
        let dirty = prev_bounds
            .unwrap_or(IntRect {
                x: 0,
                y: 0,
                width: 0,
                height: 0,
            })
            .union(current_bounds)
            .clamp_to(screen);
        if dirty.is_empty() {
            return dirty;
        }
        restore_rect(out, &self.dimmed, self.width as usize, dirty);
        self.draw_window_overlay(scene, window, out, Some(dirty));
        dirty
    }

    /// 兼容旧壳入口：转发至新的聚光灯单窗合成（已彻底移除满屏未悬停杂乱线框）。
    pub fn compose_into_workspace(
        &self,
        scene: &Scene,
        _overlay: &AnnotationOverlay,
        windows: &[WorkspaceWindow],
        hovered: Option<usize>,
        out: &mut [u8],
    ) {
        let window = WindowOverlay {
            windows,
            focused: hovered,
            locked: false,
            overlap_stack: None,
            shadow_enabled: scene.flags.window_shadow,
            allow_region_switch: scene.flags.allow_window_switch,
            picker: None,
        };
        self.compose_into_window(scene, &window, out);
    }

    /// 兼容旧壳脏矩形入口：转发至新窗口模式聚光灯合成。
    pub fn compose_into_dirty_workspace(
        &self,
        scene: &Scene,
        _overlay: &AnnotationOverlay,
        windows: &[WorkspaceWindow],
        hovered: Option<usize>,
        out: &mut [u8],
    ) -> IntRect {
        let window = WindowOverlay {
            windows,
            focused: hovered,
            locked: false,
            overlap_stack: None,
            shadow_enabled: scene.flags.window_shadow,
            allow_region_switch: scene.flags.allow_window_switch,
            picker: None,
        };
        self.compose_into_dirty_window(scene, &window, out, None)
    }

    fn draw_window_overlay(
        &self,
        scene: &Scene,
        window: &WindowOverlay,
        out: &mut [u8],
        dirty: Option<IntRect>,
    ) {
        let (w, h) = (self.width, self.height);
        let hud = window_hud(
            self.metrics,
            (w, h),
            window.shadow_enabled,
            window.allow_region_switch,
        );
        let focused_window = window
            .focused
            .and_then(|idx| window.windows.get(idx))
            .filter(|win| win.rect.is_some());
        let action_bar = if window.locked && window.picker.is_none() {
            focused_window.and_then(|win| {
                win.rect.map(|rect| {
                    window_action_bar(
                        self.metrics,
                        rect,
                        (w, h),
                        scene.flags,
                        window.shadow_enabled,
                        Some(hud.panel),
                    )
                })
            })
        } else {
            None
        };

        if let Some(win) = focused_window {
            if let Some(rect) = win.rect {
                // 聚光灯挖洞：目标窗内部 100% 原始清晰度，窗外保持柔和暗幕。
                punch_hole(out, &self.original, w as usize, rect, dirty);
                self.draw_window_spotlight_border(out, w, h, rect, window.locked);
                if window.picker.is_none() {
                    self.draw_window_info_capsule(
                        out,
                        w,
                        h,
                        rect,
                        win,
                        window.overlap_stack,
                        window.locked,
                        action_bar.as_ref().map(|bar| bar.panel),
                        Some(hud.panel),
                    );
                }
            }
        }

        if let Some(picker) = window.picker.as_ref() {
            self.draw_window_picker(out, w, h, scene, window, picker);
        } else {
            if let Some(bar) = action_bar.as_ref() {
                self.draw_window_action_bar(out, w, h, scene, bar, window.shadow_enabled);
            }
            self.draw_window_hud(out, w, h, scene, &hud, window.shadow_enabled);
            if let Some(bar) = action_bar.as_ref() {
                if let Some((button, rect)) = bar
                    .buttons
                    .iter()
                    .copied()
                    .find(|(_, rect)| cursor_over(scene, *rect))
                {
                    let tip = window_bar_tooltip(button, window.shadow_enabled);
                    self.draw_text_tooltip(out, w, h, &tip, rect);
                }
            }
        }
    }

    fn window_visual_bounds(
        &self,
        scene: &Scene,
        window: &WindowOverlay,
        screen: (i32, i32),
    ) -> IntRect {
        let mut bounds = IntRect {
            x: 0,
            y: 0,
            width: 0,
            height: 0,
        };
        let shadow_pad = panel_shadow_pad(self.metrics.scale);
        let (w, h) = (self.width, self.height);
        let hud = window_hud(
            self.metrics,
            (w, h),
            window.shadow_enabled,
            window.allow_region_switch,
        );
        let focused_window = window
            .focused
            .and_then(|idx| window.windows.get(idx))
            .filter(|win| win.rect.is_some());
        let action_bar = if window.locked && window.picker.is_none() {
            focused_window.and_then(|win| {
                win.rect.map(|rect| {
                    window_action_bar(
                        self.metrics,
                        rect,
                        (w, h),
                        scene.flags,
                        window.shadow_enabled,
                        Some(hud.panel),
                    )
                })
            })
        } else {
            None
        };
        if let Some(win) = focused_window {
            if let Some(rect) = win.rect {
                let border_pad = outline_thickness(self.metrics.scale) * 3 + 6;
                bounds = bounds.union(IntRect::from(rect).inflate(border_pad));
                if window.picker.is_none() {
                    if let Some(capsule) = window_info_capsule_rect(
                        self.metrics,
                        rect,
                        win,
                        window.overlap_stack,
                        window.locked,
                        (w, h),
                        action_bar.as_ref().map(|bar| bar.panel),
                        Some(hud.panel),
                    ) {
                        bounds = bounds.union(capsule.inflate(shadow_pad));
                    }
                }
            }
        }
        if let Some(picker) = window.picker.as_ref() {
            let layout = window_picker_layout(
                self.metrics,
                (w, h),
                picker.filtered.len(),
                picker.scroll,
                window.shadow_enabled,
                scene.flags,
            );
            bounds = bounds.union(layout.panel.inflate(shadow_pad));
        } else {
            bounds = bounds.union(hud.panel.inflate(shadow_pad));
            if let Some(bar) = action_bar.as_ref() {
                bounds = bounds.union(bar.panel.inflate(shadow_pad));
                if let Some((button, rect)) = bar
                    .buttons
                    .iter()
                    .copied()
                    .find(|(_, rect)| cursor_over(scene, *rect))
                {
                    let tip = window_bar_tooltip(button, window.shadow_enabled);
                    if let Some(tip_rect) = self.text_tooltip_rect(&tip, rect, w, h) {
                        bounds = bounds.union(tip_rect.inflate(shadow_pad));
                    }
                }
            }
        }
        bounds.clamp_to(screen)
    }

    /// 聚光灯双层高对比强调光圈（锁定态线宽略增，呈现稳固质感）。
    fn draw_window_spotlight_border(
        &self,
        rgba: &mut [u8],
        w: u32,
        h: u32,
        rect: PhysicalRect,
        locked: bool,
    ) {
        let base = outline_thickness(self.metrics.scale);
        let border = if locked { base + 1 } else { base };
        let glow_w = (2.0 * self.metrics.scale).round().max(2.0) as i32;
        let x0 = rect.x as i32;
        let y0 = rect.y as i32;
        let x1 = x0 + rect.width as i32 - 1;
        let y1 = y0 + rect.height as i32 - 1;
        let accent = self.palette.accent.to_array();
        let glow = [accent[0], accent[1], accent[2], if locked { 88 } else { 56 }];
        paint_outline_band_blend(
            rgba,
            w,
            h,
            x0 - border - glow_w,
            y0 - border - glow_w,
            x1 + border + glow_w,
            y1 + border + glow_w,
            glow_w,
            glow,
        );
        paint_outline_band(
            rgba,
            w,
            h,
            x0 - border,
            y0 - border,
            x1 + border,
            y1 + border,
            border,
            halo_for_palette(self.palette),
        );
        paint_outline_band(rgba, w, h, x0, y0, x1, y1, border, accent);
        // 内侧 1px 柔和提亮护边，提升深色窗口上的边缘层次感。
        if rect.width as i32 > border * 2 + 2 && rect.height as i32 > border * 2 + 2 {
            paint_outline_band_blend(
                rgba,
                w,
                h,
                x0 + border,
                y0 + border,
                x1 - border,
                y1 - border,
                1,
                [255, 255, 255, if locked { 64 } else { 42 }],
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_window_info_capsule(
        &self,
        rgba: &mut [u8],
        w: u32,
        h: u32,
        target: PhysicalRect,
        window: &WorkspaceWindow,
        overlap_stack: Option<(usize, usize)>,
        locked: bool,
        avoid_bar: Option<IntRect>,
        avoid_hud: Option<IntRect>,
    ) {
        let Some(layout) = window_info_capsule_layout(
            self.metrics,
            target,
            window,
            overlap_stack,
            locked,
            (w, h),
            avoid_bar,
            avoid_hud,
        ) else {
            return;
        };
        let scale = self.metrics.scale;
        let panel = layout.panel;
        draw_panel_chrome(rgba, w, h, panel, panel.height / 2, self.palette, scale);
        let cy = panel.center().1;
        let dot_r = (3.5 * scale).round().max(3.0) as i32;
        fill_circle(
            rgba,
            w,
            h,
            layout.dot_cx,
            cy,
            dot_r,
            self.palette.accent.to_array(),
        );
        let font = layout.font;
        let y_text = text::y_for_center(cy as f32, font);
        if !layout.app_label.is_empty() {
            text::draw_text_bold(
                rgba,
                w,
                h,
                layout.app_x as f32,
                y_text,
                &layout.app_label,
                font,
                self.palette.ink.to_array(),
            );
        }
        if let Some((sep_x, title_x, title)) = layout.title_part.as_ref() {
            text::draw_ui_text(
                rgba,
                w,
                h,
                *sep_x as f32,
                y_text,
                "·",
                font,
                self.palette.muted.to_array(),
            );
            text::draw_ui_text(
                rgba,
                w,
                h,
                *title_x as f32,
                y_text,
                title,
                font,
                self.palette.muted.to_array(),
            );
        }
        if let Some((sep_x, dim_x, dims)) = layout.dims_part.as_ref() {
            text::draw_ui_text(
                rgba,
                w,
                h,
                *sep_x as f32,
                y_text,
                "·",
                font,
                self.palette.muted.to_array(),
            );
            text::draw_ui_text(
                rgba,
                w,
                h,
                *dim_x as f32,
                y_text,
                dims,
                font,
                self.palette.muted.to_array(),
            );
        }
        if let Some((pill_rect, pill_text, pill_font)) = layout.badge_pill.as_ref() {
            fill_round_blend(
                rgba,
                w,
                h,
                *pill_rect,
                pill_rect.height / 2,
                self.palette.accent_soft.to_array(),
            );
            let accent = self.palette.accent.to_array();
            stroke_round_blend(
                rgba,
                w,
                h,
                *pill_rect,
                pill_rect.height / 2,
                [accent[0], accent[1], accent[2], 90],
            );
            let tw = text::measure_ui_width(pill_text, *pill_font).unwrap_or_default();
            text::draw_ui_text(
                rgba,
                w,
                h,
                pill_rect.center().0 as f32 - tw * 0.5,
                text::y_for_center(pill_rect.center().1 as f32, *pill_font),
                pill_text,
                *pill_font,
                accent,
            );
        }
    }

    fn draw_window_action_bar(
        &self,
        rgba: &mut [u8],
        w: u32,
        h: u32,
        scene: &Scene,
        bar: &WindowActionBar,
        shadow_enabled: bool,
    ) {
        let metrics = self.metrics;
        let scale = metrics.scale;
        draw_panel_chrome(
            rgba,
            w,
            h,
            bar.panel,
            metrics.panel_radius,
            self.palette,
            scale,
        );
        let btn_inset = (4.5 * scale).round() as i32;
        let radius = (8.0 * scale).round() as i32;
        let font = (metrics.bar_font * 0.94).round().max(11.0);
        let icon_size = (20.0 * scale).round().max(16.0) as i32;
        let mut previous: Option<WindowBarButton> = None;
        for &(button, rect) in &bar.buttons {
            let group_break = matches!(
                (previous, button),
                (
                    Some(
                        WindowBarButton::Copy
                            | WindowBarButton::Save
                            | WindowBarButton::QuickSave
                            | WindowBarButton::Pin
                            | WindowBarButton::Preview
                    ),
                    WindowBarButton::Ocr | WindowBarButton::Qr | WindowBarButton::ShadowToggle
                ) | (
                    Some(WindowBarButton::Ocr | WindowBarButton::Qr),
                    WindowBarButton::ShadowToggle
                )
            );
            if group_break {
                for y in rect.y + rect.height / 4..rect.bottom() - rect.height / 4 {
                    blend(rgba, w, h, rect.x, y, self.palette.line.to_array());
                }
            }
            previous = Some(button);

            let hover = cursor_over(scene, rect);
            let pill = inset(rect, btn_inset);
            let primary = button == WindowBarButton::Preview;
            let shadow_active = button == WindowBarButton::ShadowToggle && shadow_enabled;
            let ink = if primary {
                self.palette.on_accent
            } else if shadow_active {
                self.palette.accent
            } else {
                self.palette.ink
            }
            .to_array();
            if primary {
                let fill = if hover {
                    self.palette.accent_hover()
                } else {
                    self.palette.accent
                };
                fill_round_blend(rgba, w, h, pill, radius, fill.to_array());
            } else if shadow_active {
                fill_round_blend(
                    rgba,
                    w,
                    h,
                    pill,
                    radius,
                    if hover {
                        self.palette.accent_soft.gamma_multiply(1.08)
                    } else {
                        self.palette.accent_soft
                    }
                    .to_array(),
                );
                let accent = self.palette.accent.to_array();
                stroke_round_blend(
                    rgba,
                    w,
                    h,
                    pill,
                    radius,
                    [accent[0], accent[1], accent[2], 96],
                );
            } else if hover {
                fill_round(rgba, w, h, pill, radius, self.palette.hover.to_array());
            }

            let icon = match button {
                WindowBarButton::Copy => IconName::Copy,
                WindowBarButton::Save => IconName::Save,
                WindowBarButton::QuickSave => IconName::QuickSave,
                WindowBarButton::Pin => IconName::Pin,
                WindowBarButton::Preview => IconName::Edit,
                WindowBarButton::Ocr => IconName::Ocr,
                WindowBarButton::Qr => IconName::Qr,
                WindowBarButton::ShadowToggle => IconName::Screen,
            };
            let label = match button {
                WindowBarButton::Preview => Some(i18n::t("selection.action.annotate")),
                WindowBarButton::ShadowToggle => Some(i18n::t(if shadow_enabled {
                    "selection.window.shadow_short_on"
                } else {
                    "selection.window.shadow_short_off"
                })),
                _ => None,
            };
            let cy = rect.center().1;
            if let Some(label) = label {
                let text_w = text::measure_ui_width(&label, font).unwrap_or_default();
                let gap = (5.0 * scale).round() as i32;
                let total = icon_size + gap + text_w.ceil() as i32;
                if total + btn_inset * 2 <= rect.width {
                    let start = rect.center().0 - total / 2;
                    icons::draw_icon(
                        rgba,
                        w,
                        h,
                        icon,
                        start + icon_size / 2,
                        cy,
                        icon_size,
                        ink,
                    );
                    text::draw_ui_text(
                        rgba,
                        w,
                        h,
                        (start + icon_size + gap) as f32,
                        text::y_for_center(cy as f32, font),
                        &label,
                        font,
                        ink,
                    );
                } else {
                    icons::draw_icon(rgba, w, h, icon, rect.center().0, cy, icon_size, ink);
                }
            } else {
                icons::draw_icon(rgba, w, h, icon, rect.center().0, cy, icon_size, ink);
            }
        }
    }

    fn draw_window_hud(
        &self,
        rgba: &mut [u8],
        w: u32,
        h: u32,
        scene: &Scene,
        hud: &WindowHud,
        shadow_enabled: bool,
    ) {
        let scale = self.metrics.scale;
        draw_panel_chrome(
            rgba,
            w,
            h,
            hud.panel,
            hud.panel.height / 2,
            self.palette,
            scale,
        );
        let font = hud.font;
        let icon_size = hud.icon_size;
        let pad_v = (4.0 * scale).round().max(3.0) as i32;
        for (idx, &(button, rect)) in hud.buttons.iter().enumerate() {
            if idx > 0 {
                for y in rect.y + rect.height / 4..rect.bottom() - rect.height / 4 {
                    blend(rgba, w, h, rect.x, y, self.palette.line.to_array());
                }
            }
            let hover = cursor_over(scene, rect);
            let pill = IntRect {
                x: rect.x + (3.0 * scale).round() as i32,
                y: rect.y + pad_v,
                width: (rect.width - (6.0 * scale).round() as i32).max(1),
                height: (rect.height - pad_v * 2).max(1),
            };
            let is_shadow_on = button == WindowHudButton::ShadowToggle && shadow_enabled;
            let danger_hover = button == WindowHudButton::Cancel && hover;
            if danger_hover {
                fill_round_blend(
                    rgba,
                    w,
                    h,
                    pill,
                    pill.height / 2,
                    self.palette.danger_soft.to_array(),
                );
            } else if is_shadow_on {
                fill_round_blend(
                    rgba,
                    w,
                    h,
                    pill,
                    pill.height / 2,
                    self.palette.accent_soft.to_array(),
                );
            } else if hover {
                fill_round_blend(
                    rgba,
                    w,
                    h,
                    pill,
                    pill.height / 2,
                    self.palette.hover.to_array(),
                );
            }
            let ink = if danger_hover {
                self.palette.danger
            } else if is_shadow_on || (hover && button == WindowHudButton::AllWindows) {
                self.palette.accent
            } else if button == WindowHudButton::Cancel {
                self.palette.muted
            } else {
                self.palette.ink
            }
            .to_array();
            let icon = match button {
                WindowHudButton::ShadowToggle => Some(IconName::Screen),
                WindowHudButton::AllWindows => Some(IconName::Search),
                WindowHudButton::SwitchToRegion => Some(IconName::Crop),
                WindowHudButton::Cancel => None,
            };
            let label = hud
                .labels
                .get(idx)
                .map(String::as_str)
                .unwrap_or_default();
            let gap = (5.0 * scale).round() as i32;
            let max_text_w = (pill.width
                - (12.0 * scale).round() as i32
                - if icon.is_some() { icon_size + gap } else { 0 })
            .max(0) as f32;
            let drawn = text::truncate_with_ellipsis(label, font, max_text_w);
            let text_w = text::measure_ui_width(&drawn, font).unwrap_or_default();
            let total_w = if icon.is_some() {
                icon_size + gap + text_w.ceil() as i32
            } else {
                text_w.ceil() as i32
            };
            let start_x = pill.center().0 - total_w / 2;
            let cy = pill.center().1;
            let text_x = if let Some(icon) = icon {
                icons::draw_icon(
                    rgba,
                    w,
                    h,
                    icon,
                    start_x + icon_size / 2,
                    cy,
                    icon_size,
                    ink,
                );
                start_x + icon_size + gap
            } else {
                start_x
            };
            text::draw_ui_text(
                rgba,
                w,
                h,
                text_x as f32,
                text::y_for_center(cy as f32, font),
                &drawn,
                font,
                ink,
            );
        }
    }

    fn draw_window_picker(
        &self,
        rgba: &mut [u8],
        w: u32,
        h: u32,
        scene: &Scene,
        window: &WindowOverlay,
        picker: &WindowPickerOverlay,
    ) {
        let scale = self.metrics.scale;
        let layout = window_picker_layout(
            self.metrics,
            (w, h),
            picker.filtered.len(),
            picker.scroll,
            window.shadow_enabled,
            scene.flags,
        );
        let radius = ((16.0 * scale).round() as i32).clamp(12, 42);
        draw_panel_chrome(rgba, w, h, layout.panel, radius, self.palette, scale);

        // 1. 顶部搜索栏
        let search = layout.search_rect;
        let search_cy = search.center().1;
        let search_icon_sz = (18.0 * scale).round().max(14.0) as i32;
        let search_pad = (16.0 * scale).round() as i32;
        icons::draw_icon(
            rgba,
            w,
            h,
            IconName::Search,
            search.x + search_pad + search_icon_sz / 2,
            search_cy,
            search_icon_sz,
            self.palette.muted.to_array(),
        );
        let search_font = (15.0 * scale).round().max(12.0);
        let input_x = search.x + search_pad + search_icon_sz + (10.0 * scale).round() as i32;
        let input_max_w = (layout.close_rect.x - input_x - (14.0 * scale).round() as i32).max(24);
        let input_y = text::y_for_center(search_cy as f32, search_font);
        if picker.query.is_empty() && picker.composition.is_empty() {
            let placeholder = text::truncate_with_ellipsis(
                &i18n::t("selection.window.picker_placeholder"),
                search_font,
                input_max_w as f32,
            );
            text::draw_ui_text(
                rgba,
                w,
                h,
                input_x as f32,
                input_y,
                &placeholder,
                search_font,
                self.palette.muted.to_array(),
            );
        } else {
            let committed_w = text::measure_ui_width(&picker.query, search_font).unwrap_or(0.0);
            let drawn_query =
                text::truncate_with_ellipsis(&picker.query, search_font, input_max_w as f32);
            text::draw_ui_text(
                rgba,
                w,
                h,
                input_x as f32,
                input_y,
                &drawn_query,
                search_font,
                self.palette.ink.to_array(),
            );
            if !picker.composition.is_empty() {
                let comp_x = input_x as f32 + committed_w.min(input_max_w as f32);
                let comp_avail = (input_max_w as f32 - committed_w).max(0.0);
                if comp_avail > 8.0 {
                    let drawn_comp = text::truncate_with_ellipsis(
                        &picker.composition,
                        search_font,
                        comp_avail,
                    );
                    let comp_w = text::measure_ui_width(&drawn_comp, search_font).unwrap_or(0.0);
                    text::draw_ui_text(
                        rgba,
                        w,
                        h,
                        comp_x,
                        input_y,
                        &drawn_comp,
                        search_font,
                        self.palette.accent.to_array(),
                    );
                    // 预编辑下划线
                    let under_y = (input_y + text::line_height(search_font) - 1.0).round() as i32;
                    let under_h = (1.5 * scale).round().max(1.0) as i32;
                    fill_rect(
                        rgba,
                        w,
                        h,
                        IntRect {
                            x: comp_x.round() as i32,
                            y: under_y,
                            width: comp_w.ceil() as i32,
                            height: under_h,
                        },
                        self.palette.accent.to_array(),
                    );
                }
            }
        }
        // 搜索光标
        let (caret_x, caret_y) = window_picker_caret(
            self.metrics,
            (w, h),
            &picker.query,
            &picker.composition,
        );
        let (_, caret_h) = text::caret_span(search_font);
        let caret_w = (2.0 * scale).round().max(2.0) as i32;
        fill_rect(
            rgba,
            w,
            h,
            IntRect {
                x: caret_x.clamp(input_x, layout.close_rect.x - (6.0 * scale).round() as i32),
                y: caret_y,
                width: caret_w,
                height: caret_h.round().max(12.0) as i32,
            },
            self.palette.accent.to_array(),
        );

        // 右侧匹配计数 + Esc 关闭徽标
        let close_hover = cursor_over(scene, layout.close_rect);
        let close_fill = if close_hover {
            self.palette.danger_soft
        } else {
            self.palette.hover
        };
        fill_round_blend(
            rgba,
            w,
            h,
            layout.close_rect,
            (6.0 * scale).round() as i32,
            close_fill.to_array(),
        );
        let close_font = (11.5 * scale).round().max(10.0);
        let close_w = text::measure_ui_width("Esc", close_font).unwrap_or_default();
        text::draw_ui_text(
            rgba,
            w,
            h,
            layout.close_rect.center().0 as f32 - close_w * 0.5,
            text::y_for_center(layout.close_rect.center().1 as f32, close_font),
            "Esc",
            close_font,
            if close_hover {
                self.palette.danger
            } else {
                self.palette.muted
            }
            .to_array(),
        );

        // 搜索栏底部分隔线
        for x in layout.panel.x + 1..layout.panel.right() - 1 {
            blend(rgba, w, h, x, search.bottom(), self.palette.line.to_array());
        }

        // 2. 中部可滚动窗口列表
        let list = layout.list_rect;
        if picker.filtered.is_empty() {
            let empty_font = (14.0 * scale).round().max(12.0);
            let empty_text = i18n::t("selection.window.picker_empty");
            let ew = text::measure_ui_width(&empty_text, empty_font).unwrap_or_default();
            text::draw_ui_text(
                rgba,
                w,
                h,
                list.center().0 as f32 - ew * 0.5,
                text::y_for_center(list.center().1 as f32, empty_font),
                &empty_text,
                empty_font,
                self.palette.muted.to_array(),
            );
        } else {
            let row_radius = (9.0 * scale).round() as i32;
            let row_font = (13.5 * scale).round().max(11.0);
            let meta_font = (12.0 * scale).round().max(10.0);
            let icon_sz = (18.0 * scale).round().max(14.0) as i32;
            let pad_x = (12.0 * scale).round() as i32;
            let gap = (8.0 * scale).round() as i32;
            for &(filtered_pos, row_rect) in &layout.rows {
                let Some(&win_idx) = picker.filtered.get(filtered_pos) else {
                    continue;
                };
                let Some(win) = window.windows.get(win_idx) else {
                    continue;
                };
                let selected = filtered_pos == picker.selected;
                let hovered = picker.hovered_row == Some(filtered_pos) || cursor_over(scene, row_rect);
                if selected {
                    fill_round_blend(
                        rgba,
                        w,
                        h,
                        row_rect,
                        row_radius,
                        self.palette.accent_soft.to_array(),
                    );
                    let accent = self.palette.accent.to_array();
                    stroke_round_blend(
                        rgba,
                        w,
                        h,
                        row_rect,
                        row_radius,
                        [accent[0], accent[1], accent[2], 96],
                    );
                } else if hovered {
                    fill_round_blend(
                        rgba,
                        w,
                        h,
                        row_rect,
                        row_radius,
                        self.palette.hover.to_array(),
                    );
                }
                let cy = row_rect.center().1;
                let icon_cx = row_rect.x + pad_x + icon_sz / 2;
                icons::draw_icon(
                    rgba,
                    w,
                    h,
                    IconName::Window,
                    icon_cx,
                    cy,
                    icon_sz,
                    if selected {
                        self.palette.accent
                    } else {
                        self.palette.muted
                    }
                    .to_array(),
                );

                // 右侧区域：尺寸 + 显示器徽标（跨屏窗口高亮显示）
                let (rw, rh) = win.dimensions();
                let dims_str = format!("{rw} × {rh}");
                let dims_w = text::measure_ui_stable_width(&dims_str, meta_font)
                    .unwrap_or(meta_font * 0.65 * dims_str.len() as f32)
                    .ceil() as i32;
                let mut right_cursor = row_rect.right() - pad_x;
                let dims_x = right_cursor - dims_w;
                text::draw_ui_text(
                    rgba,
                    w,
                    h,
                    dims_x as f32,
                    text::y_for_center(cy as f32, meta_font),
                    &dims_str,
                    meta_font,
                    self.palette.muted.to_array(),
                );
                right_cursor = dims_x - gap;

                let is_cross_screen = win.rect.is_none();
                let monitor_text = if !win.monitor_label.trim().is_empty() {
                    win.monitor_label.trim().to_string()
                } else if is_cross_screen {
                    i18n::t("selection.window.other_display")
                } else {
                    String::new()
                };
                if !monitor_text.is_empty() {
                    let badge_font = (11.0 * scale).round().max(9.5);
                    let badge_text = text::truncate_with_ellipsis(
                        &monitor_text,
                        badge_font,
                        (110.0 * scale).round(),
                    );
                    let bt_w = text::measure_ui_width(&badge_text, badge_font)
                        .unwrap_or(badge_font * 0.65 * badge_text.chars().count() as f32)
                        .ceil() as i32;
                    let badge_pad_x = (7.0 * scale).round() as i32;
                    let badge_h = (22.0 * scale).round().max(18.0) as i32;
                    let badge_w = bt_w + badge_pad_x * 2;
                    let badge_rect = IntRect {
                        x: right_cursor - badge_w,
                        y: cy - badge_h / 2,
                        width: badge_w,
                        height: badge_h,
                    };
                    if badge_rect.x > row_rect.x + pad_x + icon_sz + (90.0 * scale).round() as i32 {
                        let (bg, fg) = if is_cross_screen {
                            (self.palette.accent_soft, self.palette.accent)
                        } else {
                            (self.palette.hover, self.palette.muted)
                        };
                        fill_round_blend(
                            rgba,
                            w,
                            h,
                            badge_rect,
                            badge_rect.height / 2,
                            bg.to_array(),
                        );
                        text::draw_ui_text(
                            rgba,
                            w,
                            h,
                            (badge_rect.x + badge_pad_x) as f32,
                            text::y_for_center(cy as f32, badge_font),
                            &badge_text,
                            badge_font,
                            fg.to_array(),
                        );
                        right_cursor = badge_rect.x - gap;
                    }
                }

                // 左侧名称区域：加粗应用名 · 自动截断窗口标题
                let text_left = row_rect.x + pad_x + icon_sz + gap;
                let text_avail = (right_cursor - text_left).max(0) as f32;
                if text_avail > 16.0 {
                    let primary = win.primary_label();
                    let secondary = win.secondary_title();
                    let app_max = if secondary.is_some() {
                        (text_avail * 0.45).max(60.0 * scale).min(text_avail)
                    } else {
                        text_avail
                    };
                    let drawn_app = text::truncate_with_ellipsis(primary, row_font, app_max);
                    let app_w = text::measure_ui_width(&drawn_app, row_font).unwrap_or(0.0);
                    text::draw_text_bold(
                        rgba,
                        w,
                        h,
                        text_left as f32,
                        text::y_for_center(cy as f32, row_font),
                        &drawn_app,
                        row_font,
                        if selected {
                            self.palette.accent
                        } else {
                            self.palette.ink
                        }
                        .to_array(),
                    );
                    if let Some(title) = secondary {
                        let sep = " · ";
                        let sep_w = text::measure_ui_width(sep, row_font).unwrap_or(10.0);
                        let rem = text_avail - app_w - sep_w;
                        if rem > 20.0 {
                            text::draw_ui_text(
                                rgba,
                                w,
                                h,
                                text_left as f32 + app_w,
                                text::y_for_center(cy as f32, row_font),
                                sep,
                                row_font,
                                self.palette.muted.to_array(),
                            );
                            let drawn_title = text::truncate_with_ellipsis(title, row_font, rem);
                            text::draw_ui_text(
                                rgba,
                                w,
                                h,
                                text_left as f32 + app_w + sep_w,
                                text::y_for_center(cy as f32, row_font),
                                &drawn_title,
                                row_font,
                                self.palette.muted.to_array(),
                            );
                        }
                    }
                }
            }

            // 细滚动条指示
            if picker.filtered.len() > layout.visible_rows && layout.visible_rows > 0 {
                let track_w = (4.0 * scale).round().max(3.0) as i32;
                let track_margin = (5.0 * scale).round() as i32;
                let track_h = (list.height - track_margin * 2).max(16);
                let total = picker.filtered.len() as f32;
                let vis = layout.visible_rows as f32;
                let thumb_h = ((track_h as f32 * (vis / total)).round() as i32).max(18);
                let max_scroll = picker.filtered.len().saturating_sub(layout.visible_rows).max(1);
                let ratio = (picker.scroll.min(max_scroll) as f32) / (max_scroll as f32);
                let thumb_y =
                    list.y + track_margin + ((track_h - thumb_h) as f32 * ratio).round() as i32;
                fill_round_blend(
                    rgba,
                    w,
                    h,
                    IntRect {
                        x: layout.panel.right() - track_w - track_margin,
                        y: thumb_y,
                        width: track_w,
                        height: thumb_h,
                    },
                    track_w / 2,
                    self.palette.line_strong.to_array(),
                );
            }
        }

        // 3. 底部快捷操作栏
        let footer = layout.footer_rect;
        for x in layout.panel.x + 1..layout.panel.right() - 1 {
            blend(rgba, w, h, x, footer.y, self.palette.line.to_array());
        }
        let has_selection = !picker.filtered.is_empty();
        let footer_font = (12.5 * scale).round().max(10.5);
        let footer_icon = (15.0 * scale).round().max(13.0) as i32;
        let btn_radius = (8.0 * scale).round() as i32;
        for &(action, rect) in &layout.actions {
            let hover = cursor_over(scene, rect);
            let primary = action == WindowPickerAction::Preview && has_selection;
            let shadow_on = action == WindowPickerAction::ShadowToggle && window.shadow_enabled;
            let disabled = !has_selection && action != WindowPickerAction::ShadowToggle;
            if primary {
                let fill = if hover {
                    self.palette.accent_hover()
                } else {
                    self.palette.accent
                };
                fill_round_blend(rgba, w, h, rect, btn_radius, fill.to_array());
            } else if shadow_on {
                fill_round_blend(
                    rgba,
                    w,
                    h,
                    rect,
                    btn_radius,
                    self.palette.accent_soft.to_array(),
                );
            } else if hover && !disabled {
                fill_round_blend(
                    rgba,
                    w,
                    h,
                    rect,
                    btn_radius,
                    self.palette.hover.to_array(),
                );
            }
            let ink = if primary {
                self.palette.on_accent
            } else if disabled {
                self.palette.muted
            } else if shadow_on {
                self.palette.accent
            } else {
                self.palette.ink
            }
            .to_array();
            let icon = match action {
                WindowPickerAction::Copy => IconName::Copy,
                WindowPickerAction::Save => IconName::Save,
                WindowPickerAction::Pin => IconName::Pin,
                WindowPickerAction::Preview => IconName::Edit,
                WindowPickerAction::ShadowToggle => IconName::Screen,
                WindowPickerAction::Close => IconName::Close,
            };
            let label = picker_action_label(action, window.shadow_enabled);
            let gap = (5.0 * scale).round() as i32;
            let text_w = text::measure_ui_width(&label, footer_font).unwrap_or_default();
            let total = footer_icon + gap + text_w.ceil() as i32;
            let cy = rect.center().1;
            if total + (8.0 * scale).round() as i32 <= rect.width {
                let start = rect.center().0 - total / 2;
                icons::draw_icon(
                    rgba,
                    w,
                    h,
                    icon,
                    start + footer_icon / 2,
                    cy,
                    footer_icon,
                    ink,
                );
                text::draw_ui_text(
                    rgba,
                    w,
                    h,
                    (start + footer_icon + gap) as f32,
                    text::y_for_center(cy as f32, footer_font),
                    &label,
                    footer_font,
                    ink,
                );
            } else {
                icons::draw_icon(rgba, w, h, icon, rect.center().0, cy, footer_icon, ink);
            }
        }
    }

    fn text_tooltip_rect(&self, label: &str, anchor: IntRect, w: u32, h: u32) -> Option<IntRect> {
        let metrics = self.metrics;
        let font = metrics.menu_font;
        let text_width = text::measure_ui_width(label, font)?;
        let pad_x = metrics.badge_pad_x.max(8);
        let pad_y = metrics.badge_pad_y.max(4);
        let gap = metrics.badge_margin.max(6);
        let width = (text_width.ceil() as i32 + pad_x * 2).max(24);
        let height = text::line_height(font).ceil() as i32 + pad_y * 2;
        place_tooltip(anchor, width, height, gap, (w as i32, h as i32))
    }

    fn draw_text_tooltip(&self, rgba: &mut [u8], w: u32, h: u32, label: &str, anchor: IntRect) {
        let Some(panel) = self.text_tooltip_rect(label, anchor, w, h) else {
            return;
        };
        let metrics = self.metrics;
        let font = metrics.menu_font;
        let pad_x = metrics.badge_pad_x.max(8);
        draw_panel_chrome(
            rgba,
            w,
            h,
            panel,
            panel.height / 2,
            self.palette,
            metrics.scale,
        );
        text::draw_ui_text(
            rgba,
            w,
            h,
            (panel.x + pad_x) as f32,
            text::y_for_center(panel.center().1 as f32, font),
            label,
            font,
            self.palette.ink.to_array(),
        );
    }

    /// 脏矩形合成:只从暗幕恢复 `prev` 与当前场景的视觉差集,再重绘 chrome。
    /// `out` 必须仍是上一帧合成结果(或首帧未初始化时 `prev=None` 走整帧)。
    /// 返回需要呈现的脏矩形(已钳制在屏内)。
    pub fn compose_into_dirty(
        &self,
        scene: &Scene,
        overlay: &AnnotationOverlay,
        out: &mut [u8],
        prev: Option<&Scene>,
    ) -> IntRect {
        let screen = (self.width as i32, self.height as i32);
        let shadow_pad = panel_shadow_pad(self.metrics.scale);
        let probe_active = overlay.ruler_active || overlay.eyedropper_active;
        let prev_probe = self.previous_probe_active.replace(probe_active);
        if probe_active || prev_probe {
            let full = IntRect {
                x: 0,
                y: 0,
                width: screen.0,
                height: screen.1,
            };
            self.compose_into_inner(scene, Some(overlay), out, None);
            return full;
        }
        let annotating = overlay.draft.is_some() || overlay.text.is_some();
        let prev_window = self.previous_window_bounds.replace(None);
        let mut dirty = self.dirty_rect(scene, Some(overlay), prev, screen, annotating);
        if let Some(prev_win) = prev_window {
            dirty = dirty.union(prev_win).clamp_to(screen);
        }
        let style_bounds = self.style_bounds(scene, overlay);
        for bounds in [
            self.previous_style_bounds.replace(style_bounds),
            style_bounds,
        ]
        .into_iter()
        .flatten()
        {
            dirty = dirty.union(bounds.inflate(shadow_pad)).clamp_to(screen);
        }
        let cursor_follow = !annotating
            && prev_window.is_none()
            && !self.workspace_fixed
            && prev.is_some_and(|prev| {
                prev.selection == scene.selection
                    && prev.snap_highlight == scene.snap_highlight
                    && prev.snap_kind == scene.snap_kind
                    && prev.toolbar_visible == scene.toolbar_visible
                    && prev.menu_open == scene.menu_open
                    && prev.menu_anchor == scene.menu_anchor
                    && prev.more_open == scene.more_open
                    && prev.menu_scroll == scene.menu_scroll
                    && prev.flags == scene.flags
                    && prev.cursor_valid == scene.cursor_valid
                    && prev.color_format == scene.color_format
            });
        if cursor_follow {
            let chrome = self.scene_visual_bounds(scene, Some(overlay), screen);
            if !chrome.intersect(dirty).is_empty() {
                dirty = dirty.union(chrome).inflate(shadow_pad).clamp_to(screen);
            }
            restore_rect(out, self.background(), self.width as usize, dirty);
            if let Some(selection) = scene.selection {
                punch_hole(
                    out,
                    &self.original,
                    self.width as usize,
                    selection,
                    Some(dirty),
                );
                // 光标跟随也会开洞/恢复暗幕;不重贴标注层就会把刚画的矩形擦掉,
                // 最终复制仍走完整合成所以导出图上有、屏幕上一闪而过。
                self.draw_annotations(out, selection, overlay);
                if !chrome.intersect(dirty).is_empty() {
                    outline_selection(
                        out,
                        self.width,
                        self.height,
                        selection,
                        self.palette,
                        self.metrics.scale,
                    );
                    self.draw_handles(out, self.width, self.height, selection);
                    if scene.cursor_valid {
                        self.draw_size_badge(
                            out,
                            self.width,
                            self.height,
                            selection,
                            scene.cursor,
                            self.size_badge_obstacle(scene, selection, overlay.text_input),
                            scene.flags.record_fps,
                            None,
                        );
                    }
                    if scene.toolbar_visible {
                        self.draw_unified_toolbar(
                            out,
                            self.width,
                            self.height,
                            selection,
                            scene,
                            Some(overlay),
                        );
                    }
                }
            } else if let Some(rect) = scene.snap_highlight {
                // R7:恢复暗幕会擦掉高亮,按同一矩形重绘(含尺寸徽标)。
                self.draw_snap_highlight(out, self.width, self.height, rect, scene.snap_kind);
                if scene.cursor_valid {
                    self.draw_size_badge(
                        out,
                        self.width,
                        self.height,
                        rect,
                        scene.cursor,
                        None,
                        0,
                        scene.snap_kind,
                    );
                }
            }
            if scene.menu_open {
                self.draw_menu(out, self.width, self.height, scene, Some(overlay));
            }
            if magnifier_visible(scene) {
                self.draw_magnifier(out, self.width, self.height, scene.cursor, scene.color_format);
            }
            if !scene.more_open {
                if let Some((action, rect)) =
                    self.hovered_icon(scene, Some(overlay), self.width, self.height)
                {
                    self.draw_hover_tooltip(out, self.width, self.height, action, rect);
                }
            }
        } else {
            self.compose_into_inner(scene, Some(overlay), out, Some(dirty));
        }
        dirty
    }

    /// 合成实现:标注是选区**内容**,在开洞后、全部 chrome 之前绘制——
    /// 整块选区重贴(原件 + 标注)不得擦掉描边/手柄/徽标/横条/菜单/放大镜
    /// (ADR-14:所见即可点)。其余 chrome 的相对次序保持不变。
    fn compose_into_inner(
        &self,
        scene: &Scene,
        overlay: Option<&AnnotationOverlay>,
        out: &mut [u8],
        dirty: Option<IntRect>,
    ) {
        let (w, h) = (self.width, self.height);
        let background = self.background();
        if let Some(dirty) = dirty {
            restore_rect(out, background, w as usize, dirty);
        } else {
            out.copy_from_slice(background);
        }
        if let Some(selection) = scene.selection {
            if self.workspace_fixed {
                // 整帧工作区:帧已定,不再开洞/描边/手柄/尺寸徽标;标注直接
                // 画在原图上,动作条照常悬浮。
                if let Some(overlay) = overlay {
                    self.draw_annotations(out, selection, overlay);
                }
                if scene.toolbar_visible {
                    self.draw_unified_toolbar(out, w, h, selection, scene, overlay);
                }
            } else {
                punch_hole(out, &self.original, w as usize, selection, dirty);
                if let Some(overlay) = overlay {
                    self.draw_annotations(out, selection, overlay);
                }
                outline_selection(out, w, h, selection, self.palette, self.metrics.scale);
                self.draw_handles(out, w, h, selection);
                let text_input = overlay.map(|overlay| overlay.text_input).unwrap_or(false);
                if scene.cursor_valid {
                    self.draw_size_badge(
                        out,
                        w,
                        h,
                        selection,
                        scene.cursor,
                        self.size_badge_obstacle(scene, selection, text_input),
                        scene.flags.record_fps,
                        None,
                    );
                }
                if scene.toolbar_visible {
                    self.draw_unified_toolbar(out, w, h, selection, scene, overlay);
                }
            }
        } else if let Some(rect) = scene.snap_highlight {
            // R7:尚无选区时的悬停吸附高亮(窗口/控件边界 + 尺寸徽标)。
            self.draw_snap_highlight(out, w, h, rect, scene.snap_kind);
            if scene.cursor_valid {
                self.draw_size_badge(
                    out,
                    w,
                    h,
                    rect,
                    scene.cursor,
                    None,
                    0,
                    scene.snap_kind,
                );
            }
        }
        if scene.menu_open {
            self.draw_menu(out, w, h, scene, overlay);
        }
        let force_magnifier =
            overlay.is_some_and(|o| o.eyedropper_active) && scene.cursor_valid && scene.flags.magnifier;
        if (magnifier_visible(scene) && !self.workspace_fixed) || force_magnifier {
            self.draw_magnifier(out, w, h, scene.cursor, scene.color_format);
        }
        if let Some(ov) = overlay {
            if ov.ruler_active && scene.cursor_valid {
                self.draw_pixel_ruler(out, scene, ov);
            }
        }
        if !scene.more_open {
            if let Some((action, rect)) = self.hovered_icon(scene, overlay, w, h) {
                self.draw_hover_tooltip(out, w, h, action, rect);
            }
        }
    }

    /// R3: 在选区覆盖层绘制像素标尺（手动拉线或四向对比度边缘自动测距 + 物理/逻辑读数胶囊）。
    fn draw_pixel_ruler(&self, out: &mut [u8], scene: &Scene, overlay: &AnnotationOverlay) {
        let (w, h) = (self.width, self.height);
        let sf = f64::from(self.scale.max(1.0));
        let accent = self.palette.accent.to_array();
        if let Some((a, b)) = overlay.ruler_line {
            let dx = f64::from(b.0 - a.0);
            let dy = f64::from(b.1 - a.1);
            if dx.hypot(dy) >= 2.0 {
                let hex = format!("#{:02x}{:02x}{:02x}", accent[0], accent[1], accent[2]);
                let op = crate::annotate::Annotation::Ruler {
                    x1: f64::from(a.0),
                    y1: f64::from(a.1),
                    x2: f64::from(b.0),
                    y2: f64::from(b.1),
                    color: hex,
                    scale_factor: sf,
                };
                let _ = crate::annotate::raster::apply_annotation(out, w, h, sf, &op);
                return;
            }
        }
        let Some(edges) = crate::annotate::measure_contrast_edges(
            &self.original,
            w,
            h,
            scene.cursor.0,
            scene.cursor.1,
        ) else {
            return;
        };
        let tick = (6.0 * self.scale.max(1.0)).round() as i32;
        let thick = (2.0 * self.scale.max(1.0)).round().max(2.0) as i32;
        let line_color = [accent[0], accent[1], accent[2], 255];
        let pill_bg = [17, 24, 39, 230];
        let pill_fg = [255, 255, 255, 255];
        let font_size = (12.0 * self.scale.max(1.0)).clamp(11.0, 28.0);
        let pad_x = (6.0 * self.scale.max(1.0)).round() as i32;
        let pad_y = (3.0 * self.scale.max(1.0)).round() as i32;

        // 水平标尺
        if edges.horizontal_px() >= 2 {
            fill_rect(
                out,
                w,
                h,
                IntRect {
                    x: edges.left_x,
                    y: edges.origin_y - thick / 2,
                    width: edges.right_x - edges.left_x + 1,
                    height: thick,
                },
                line_color,
            );
            for end_x in [edges.left_x, edges.right_x] {
                fill_rect(
                    out,
                    w,
                    h,
                    IntRect {
                        x: end_x - thick / 2,
                        y: edges.origin_y - tick,
                        width: thick,
                        height: tick * 2 + 1,
                    },
                    line_color,
                );
            }
            let label = crate::annotate::format_ruler_label(
                f64::from(edges.horizontal_px()),
                0.0,
                sf,
            );
            let tw = text::measure_width(&label, font_size).unwrap_or(48.0).ceil() as i32;
            let th = text::line_height(font_size).ceil() as i32;
            let pill_w = tw + pad_x * 2;
            let pill_h = th + pad_y * 2;
            let px = ((edges.left_x + edges.right_x) / 2 - pill_w / 2)
                .clamp(2, (w as i32 - pill_w - 2).max(2));
            let py = (edges.origin_y - pill_h - tick - 2)
                .clamp(2, (h as i32 - pill_h - 2).max(2));
            fill_rect(
                out,
                w,
                h,
                IntRect {
                    x: px,
                    y: py,
                    width: pill_w,
                    height: pill_h,
                },
                pill_bg,
            );
            text::draw_text(
                out,
                w,
                h,
                (px + pad_x) as f32,
                (py + pad_y) as f32,
                &label,
                font_size,
                pill_fg,
            );
        }

        // 垂直标尺
        if edges.vertical_px() >= 2 {
            fill_rect(
                out,
                w,
                h,
                IntRect {
                    x: edges.origin_x - thick / 2,
                    y: edges.top_y,
                    width: thick,
                    height: edges.bottom_y - edges.top_y + 1,
                },
                line_color,
            );
            for end_y in [edges.top_y, edges.bottom_y] {
                fill_rect(
                    out,
                    w,
                    h,
                    IntRect {
                        x: edges.origin_x - tick,
                        y: end_y - thick / 2,
                        width: tick * 2 + 1,
                        height: thick,
                    },
                    line_color,
                );
            }
            let label = crate::annotate::format_ruler_label(
                0.0,
                f64::from(edges.vertical_px()),
                sf,
            );
            let tw = text::measure_width(&label, font_size).unwrap_or(48.0).ceil() as i32;
            let th = text::line_height(font_size).ceil() as i32;
            let pill_w = tw + pad_x * 2;
            let pill_h = th + pad_y * 2;
            let px = (edges.origin_x + tick + 4).clamp(2, (w as i32 - pill_w - 2).max(2));
            let py = ((edges.top_y + edges.bottom_y) / 2 - pill_h / 2)
                .clamp(2, (h as i32 - pill_h - 2).max(2));
            fill_rect(
                out,
                w,
                h,
                IntRect {
                    x: px,
                    y: py,
                    width: pill_w,
                    height: pill_h,
                },
                pill_bg,
            );
            text::draw_text(
                out,
                w,
                h,
                (px + pad_x) as f32,
                (py + pad_y) as f32,
                &label,
                font_size,
                pill_fg,
            );
        }
    }

    /// 两帧之间需要重绘的屏内矩形。选区几何未变时含放大镜、hover 提示,
    /// 以及随光标换角的尺寸徽标。
    fn dirty_rect(
        &self,
        scene: &Scene,
        overlay: Option<&AnnotationOverlay>,
        prev: Option<&Scene>,
        screen: (i32, i32),
        annotating: bool,
    ) -> IntRect {
        let full = IntRect {
            x: 0,
            y: 0,
            width: screen.0,
            height: screen.1,
        };
        let Some(prev) = prev else {
            return full;
        };
        let shadow_pad = panel_shadow_pad(self.metrics.scale);
        let cursor_only = !annotating
            && prev.selection == scene.selection
            && prev.snap_highlight == scene.snap_highlight
            && prev.snap_kind == scene.snap_kind
            && prev.toolbar_visible == scene.toolbar_visible
            && prev.menu_open == scene.menu_open
            && prev.menu_anchor == scene.menu_anchor
            && prev.more_open == scene.more_open
            && prev.menu_scroll == scene.menu_scroll
            && prev.flags == scene.flags
            && prev.cursor_valid == scene.cursor_valid
            && prev.color_format == scene.color_format;
        let mut dirty = if cursor_only {
            IntRect {
                x: 0,
                y: 0,
                width: 0,
                height: 0,
            }
        } else {
            self.scene_visual_bounds(prev, overlay, screen)
                .union(self.scene_visual_bounds(scene, overlay, screen))
        };
        for sample in [prev, scene] {
            if magnifier_visible(sample) {
                dirty = dirty.union(
                    magnifier_rect(sample.cursor, (self.width, self.height), self.scale)
                        .inflate(shadow_pad),
                );
            }
        }
        dirty = dirty
            .union(self.hover_bounds(prev, overlay, screen))
            .union(self.hover_bounds(scene, overlay, screen));
        if prev.cursor != scene.cursor || prev.cursor_valid != scene.cursor_valid {
            let text_input = overlay.map(|overlay| overlay.text_input).unwrap_or(false);
            for scene_ref in [scene, prev] {
                if !scene_ref.cursor_valid {
                    continue;
                }
                let (Some(rect), fps, snap_kind) = (
                    scene_ref.selection.or(scene_ref.snap_highlight),
                    if scene_ref.selection.is_some() {
                        scene_ref.flags.record_fps
                    } else {
                        0
                    },
                    if scene_ref.selection.is_some() {
                        None
                    } else {
                        scene_ref.snap_kind
                    },
                ) else {
                    continue;
                };
                let avoid = scene_ref.selection.and_then(|selection| {
                    self.size_badge_obstacle(scene_ref, selection, text_input)
                });
                if let Some(badge) =
                    self.size_badge_rect(rect, scene_ref.cursor, avoid, fps, snap_kind)
                {
                    dirty = dirty.union(badge.inflate(shadow_pad));
                }
            }
        }
        if dirty.is_empty() {
            return full;
        }
        dirty.inflate(shadow_pad).clamp_to(screen)
    }

    fn scene_visual_bounds(
        &self,
        scene: &Scene,
        overlay: Option<&AnnotationOverlay>,
        screen: (i32, i32),
    ) -> IntRect {
        let mut bounds = IntRect {
            x: 0,
            y: 0,
            width: 0,
            height: 0,
        };
        let shadow_pad = panel_shadow_pad(self.metrics.scale);
        let text_input = overlay.map(|overlay| overlay.text_input).unwrap_or(false);
        if let Some(selection) = scene.selection {
            let pad = (self.metrics.handle_hit_radius + 2)
                .max(outline_thickness(self.metrics.scale) * 2 + 2)
                .max(self.metrics.bar_button + self.metrics.bar_margin + shadow_pad)
                .max(self.metrics.badge_margin + 36 + shadow_pad);
            bounds = bounds.union(IntRect::from(selection).inflate(pad));
            let avoid = self.size_badge_obstacle(scene, selection, text_input);
            if scene.cursor_valid {
                if let Some(badge) = self.size_badge_rect(
                    selection,
                    scene.cursor,
                    avoid,
                    scene.flags.record_fps,
                    None,
                ) {
                    bounds = bounds.union(badge.inflate(shadow_pad));
                }
            }
            if scene.toolbar_visible {
                if let Some(toolbar) = unified_toolbar(
                    self.metrics,
                    selection,
                    (self.width, self.height),
                    scene.flags,
                    text_input,
                ) {
                    bounds = bounds.union(toolbar.panel.inflate(shadow_pad));
                    if let Some(strip) =
                        overlay.and_then(|overlay| self.style_bounds(scene, overlay))
                    {
                        bounds = bounds.union(strip.inflate(shadow_pad));
                    }
                    if scene.more_open {
                        let items = toolbar.menu.clone();
                        if !items.is_empty() {
                            if let Some(more_rect) = toolbar
                                .buttons
                                .iter()
                                .rev()
                                .find(|(action, _)| *action == SelectionAction::More)
                                .map(|(_, rect)| *rect)
                            {
                                let panel = more_panel(
                                    self.metrics,
                                    Some(selection),
                                    more_rect,
                                    Some(toolbar.panel),
                                    (self.width, self.height),
                                    &items,
                                );
                                bounds = bounds.union(panel.inflate(shadow_pad));
                            }
                        }
                    }
                }
            }
        } else if let Some(rect) = scene.snap_highlight {
            // R7:悬停高亮本身 + 其尺寸徽标(徽标在矩形上方/下方,留出余量)。
            let pad = (self.metrics.badge_margin + 40 + shadow_pad)
                .max(outline_thickness(self.metrics.scale) * 2 + 4);
            bounds = bounds.union(IntRect::from(rect).inflate(pad));
            if scene.cursor_valid {
                if let Some(badge) =
                    self.size_badge_rect(rect, scene.cursor, None, 0, scene.snap_kind)
                {
                    bounds = bounds.union(badge.inflate(shadow_pad));
                }
            }
        }
        if scene.menu_open {
            let items = current_menu_items(
                self.metrics,
                scene.selection,
                (self.width, self.height),
                scene.flags,
                text_input,
            );
            bounds = bounds.union(
                menu_panel(
                    self.metrics,
                    scene.menu_anchor,
                    (self.width, self.height),
                    &items,
                )
                .inflate(shadow_pad),
            );
        }
        bounds.clamp_to(screen)
    }

    fn hover_bounds(
        &self,
        scene: &Scene,
        overlay: Option<&AnnotationOverlay>,
        screen: (i32, i32),
    ) -> IntRect {
        let mut bounds = IntRect {
            x: 0,
            y: 0,
            width: 0,
            height: 0,
        };
        if !scene.cursor_valid {
            return bounds;
        }
        let shadow_pad = panel_shadow_pad(self.metrics.scale);
        let tip_reach = ((110.0 * self.metrics.scale).round() as i32).max(80) + shadow_pad;
        if let Some((_, anchor)) = self.hovered_icon(scene, overlay, self.width, self.height) {
            bounds = bounds.union(anchor.inflate(tip_reach));
        }
        if let Some(overlay) = overlay {
            if let Some(strip_panel) = self.hovered_style_panel(scene, overlay) {
                bounds = bounds.union(strip_panel.inflate(shadow_pad));
            }
        }
        let text_input = overlay.map(|overlay| overlay.text_input).unwrap_or(false);
        if scene.menu_open {
            let items = current_menu_items(
                self.metrics,
                scene.selection,
                (self.width, self.height),
                scene.flags,
                text_input,
            );
            let panel = menu_panel(
                self.metrics,
                scene.menu_anchor,
                (self.width, self.height),
                &items,
            );
            if cursor_over(scene, panel) {
                bounds = bounds.union(panel.inflate(shadow_pad));
            }
        }
        if scene.more_open && scene.toolbar_visible {
            if let Some(selection) = scene.selection {
                if let Some(toolbar) = unified_toolbar(
                    self.metrics,
                    selection,
                    (self.width, self.height),
                    scene.flags,
                    text_input,
                ) {
                    if let Some((_, more_rect)) = toolbar
                        .buttons
                        .iter()
                        .rev()
                        .find(|(action, _)| *action == SelectionAction::More)
                    {
                        if !toolbar.menu.is_empty() {
                            let panel = more_panel(
                                self.metrics,
                                Some(selection),
                                *more_rect,
                                Some(toolbar.panel),
                                (self.width, self.height),
                                &toolbar.menu,
                            );
                            if cursor_over(scene, panel) {
                                bounds = bounds.union(panel.inflate(shadow_pad));
                            }
                        }
                    }
                }
            }
        }
        bounds.clamp_to(screen)
    }

    fn hovered_style_panel(&self, scene: &Scene, overlay: &AnnotationOverlay) -> Option<IntRect> {
        if !scene.cursor_valid || !scene.toolbar_visible || scene.more_open || scene.menu_open {
            return None;
        }
        let selection = scene.selection?;
        let tool = overlay.tool?;
        let toolbar = unified_toolbar(
            self.metrics,
            selection,
            (self.width, self.height),
            scene.flags,
            overlay.text_input,
        )?;
        let strip = style_strip(
            self.metrics,
            toolbar.panel,
            selection,
            (self.width, self.height),
            tool,
        )?;
        cursor_over(scene, strip.panel).then_some(strip.panel)
    }

    /// 标注层:在选区内烘焙已确认图元(带缓存)、叠加草稿与文本编辑态,
    /// 再整体贴回合成缓冲。区内像素取自冻结帧原件,与最终裁剪裁剪一致。
    fn draw_annotations(
        &self,
        rgba: &mut [u8],
        selection: PhysicalRect,
        overlay: &AnnotationOverlay,
    ) {
        if selection.width == 0 || selection.height == 0 {
            return;
        }
        if overlay.annotations.is_empty() && overlay.draft.is_none() && overlay.text.is_none() {
            return;
        }
        let cached = self.baked_region(selection, overlay);
        if overlay.draft.is_none() && overlay.text.is_none() {
            self.blit_region(rgba, selection, &cached);
            return;
        }
        // 只有草稿/文字编辑会修改缓存副本;普通悬停直接借用已烘焙像素。
        let mut region = cached.to_vec();
        if let Some(draft) = overlay.draft {
            let local =
                crate::annotate::translated(draft, -(selection.x as f64), -(selection.y as f64));
            let _ = raster::apply_annotation(
                &mut region,
                selection.width,
                selection.height,
                f64::from(self.scale),
                &local,
            );
        }
        if let Some(edit) = overlay.text {
            self.draw_text_edit(&mut region, selection, overlay, edit);
        }
        self.blit_region(rgba, selection, &region);
    }

    /// 选区区域的已确认图元烘焙:revision + 选区矩形不变时复用缓存。
    fn baked_region(
        &self,
        selection: PhysicalRect,
        overlay: &AnnotationOverlay,
    ) -> std::cell::Ref<'_, Vec<u8>> {
        let valid = self
            .annotation_cache
            .borrow()
            .as_ref()
            .is_some_and(|cache| {
                cache.revision == overlay.revision && cache.selection == selection
            });
        if valid {
            return std::cell::Ref::map(self.annotation_cache.borrow(), |cache| {
                &cache.as_ref().unwrap().region
            });
        }
        let mut region = self.copy_selection(selection);
        if !overlay.annotations.is_empty() {
            let translated = crate::annotate::translated_all(
                overlay.annotations,
                -(selection.x as f64),
                -(selection.y as f64),
            );
            let _ = raster::apply_annotations(
                &mut region,
                selection.width,
                selection.height,
                f64::from(self.scale),
                &translated,
            );
        }
        *self.annotation_cache.borrow_mut() = Some(AnnotationCache {
            revision: overlay.revision,
            selection,
            region,
        });
        std::cell::Ref::map(self.annotation_cache.borrow(), |cache| {
            &cache.as_ref().unwrap().region
        })
    }

    /// 从冻结帧原件取出选区像素。
    fn copy_selection(&self, selection: PhysicalRect) -> Vec<u8> {
        let row_bytes = selection.width as usize * 4;
        let stride = self.width as usize * 4;
        let mut region = Vec::with_capacity(row_bytes * selection.height as usize);
        for row in 0..selection.height as usize {
            let start = (selection.y as usize + row) * stride + selection.x as usize * 4;
            region.extend_from_slice(&self.original[start..start + row_bytes]);
        }
        region
    }

    fn blit_region(&self, rgba: &mut [u8], selection: PhysicalRect, region: &[u8]) {
        let row_bytes = selection.width as usize * 4;
        let stride = self.width as usize * 4;
        for row in 0..selection.height as usize {
            let src = row * row_bytes;
            let dst = (selection.y as usize + row) * stride + selection.x as usize * 4;
            if dst + row_bytes <= rgba.len() && src + row_bytes <= region.len() {
                rgba[dst..dst + row_bytes].copy_from_slice(&region[src..src + row_bytes]);
            }
        }
    }

    /// 文本编辑态:支持多行 `\n` 折行、光标插在任意 UTF-8 位置与行内 IME 组合串预览。
    fn draw_text_edit(
        &self,
        region: &mut [u8],
        selection: PhysicalRect,
        overlay: &AnnotationOverlay,
        edit: &super::TextEdit,
    ) {
        let x = edit.x as f32 - selection.x as f32;
        let y = edit.y as f32 - selection.y as f32;
        let size = overlay.text_size;
        let lh = text::line_height(size);
        let cursor = edit.clamped_cursor();
        let before = &edit.text[..cursor];
        let after = &edit.text[cursor..];

        let before_lines: Vec<&str> = before.split('\n').collect();
        let caret_line_idx = before_lines.len().saturating_sub(1);
        for (idx, line) in before_lines.iter().take(caret_line_idx).enumerate() {
            text::draw_text(
                region,
                selection.width,
                selection.height,
                x,
                y + idx as f32 * lh,
                line.trim_end_matches('\r'),
                size,
                overlay.color,
            );
        }

        let caret_line_y = y + caret_line_idx as f32 * lh;
        let before_tail = before_lines
            .last()
            .copied()
            .unwrap_or("")
            .trim_end_matches('\r');
        text::draw_text(
            region,
            selection.width,
            selection.height,
            x,
            caret_line_y,
            before_tail,
            size,
            overlay.color,
        );
        let before_w = text::measure_width(before_tail, size).unwrap_or(0.0);
        let mut cursor_x = x + before_w;
        if !edit.preedit.is_empty() {
            text::draw_text(
                region,
                selection.width,
                selection.height,
                cursor_x,
                caret_line_y,
                &edit.preedit,
                size,
                self.palette.accent.to_array(),
            );
            let preedit_w = text::measure_width(&edit.preedit, size).unwrap_or(0.0);
            cursor_x += preedit_w;
        }

        let mut after_lines = after.split('\n');
        if let Some(after_head) = after_lines.next() {
            let cleaned = after_head.trim_end_matches('\r');
            if !cleaned.is_empty() {
                text::draw_text(
                    region,
                    selection.width,
                    selection.height,
                    cursor_x,
                    caret_line_y,
                    cleaned,
                    size,
                    overlay.color,
                );
            }
        }
        for (offset, line) in after_lines.enumerate() {
            text::draw_text(
                region,
                selection.width,
                selection.height,
                x,
                caret_line_y + (offset + 1) as f32 * lh,
                line.trim_end_matches('\r'),
                size,
                overlay.color,
            );
        }

        let caret_x = cursor_x.round() as i32;
        // 光标贴合参考字墨迹框,保持与字面同高,不按整行行框绘制。
        let (caret_top, caret_height) = text::caret_span(size);
        let caret_start = (caret_line_y + caret_top).round() as i32;
        let caret_h = caret_height.round().max(1.0) as i32;
        let caret_w = (1.5 * self.metrics.scale).round().max(1.0) as i32;
        for dy in 0..caret_h {
            for dx in 0..caret_w {
                put(
                    region,
                    selection.width,
                    selection.height,
                    caret_x + dx,
                    caret_start + dy,
                    self.palette.accent.to_array(),
                );
            }
        }
    }

    fn style_bounds(&self, scene: &Scene, overlay: &AnnotationOverlay) -> Option<IntRect> {
        if !scene.toolbar_visible {
            return None;
        }
        let selection = scene.selection?;
        let screen = (self.width, self.height);
        let toolbar = unified_toolbar(
            self.metrics,
            selection,
            screen,
            scene.flags,
            overlay.text_input,
        )?;
        style_strip(
            self.metrics,
            toolbar.panel,
            selection,
            screen,
            overlay.tool?,
        )
        .map(|strip| strip.panel.union(toolbar.panel))
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_style_strip(
        &self,
        rgba: &mut [u8],
        w: u32,
        h: u32,
        toolbar: IntRect,
        selection: PhysicalRect,
        scene: &Scene,
        overlay: &AnnotationOverlay,
    ) {
        let Some(tool) = overlay.tool else {
            return;
        };
        let Some(strip) = style_strip(self.metrics, toolbar, selection, (w, h), tool) else {
            return;
        };
        let scale = self.metrics.scale;
        draw_panel_chrome(
            rgba,
            w,
            h,
            strip.panel,
            strip.panel.height / 2,
            self.palette,
            scale,
        );
        let palette = self.palette;
        let font = (self.metrics.bar_font * 0.92).round().max(11.0);
        let chip_inset = (3.5 * scale).round().max(3.0) as i32;
        let mut previous_group: Option<u8> = None;
        for (chip, rect) in strip.chips {
            let group = style_chip_group(chip);
            if previous_group.is_some_and(|prev| prev != group) {
                let div_pad = (rect.height / 4).max(4);
                for y in rect.y + div_pad..rect.bottom() - div_pad {
                    blend(rgba, w, h, rect.x, y, palette.line.to_array());
                }
            }
            previous_group = Some(group);
            let selected = chip.selected(overlay);
            let hover = cursor_over(scene, rect);
            let (x, y) = rect.center();
            let ink = if selected {
                palette.accent
            } else {
                palette.ink
            }
            .to_array();
            if let StyleChip::Color(hex) | StyleChip::Erase(Some(hex)) = chip {
                let color = crate::annotate::parse_hex_color(hex).unwrap_or(ink);
                let radius = (7.5 * scale).round().max(6.0) as i32;
                if selected {
                    fill_circle(
                        rgba,
                        w,
                        h,
                        x,
                        y,
                        radius + (3.5 * scale).round().max(3.0) as i32,
                        palette.accent.to_array(),
                    );
                    fill_circle(
                        rgba,
                        w,
                        h,
                        x,
                        y,
                        radius + (2.0 * scale).round().max(2.0) as i32,
                        palette.elevated.to_array(),
                    );
                } else if hover {
                    fill_circle(
                        rgba,
                        w,
                        h,
                        x,
                        y,
                        radius + (3.0 * scale).round().max(2.0) as i32,
                        palette.hover.to_array(),
                    );
                }
                fill_circle(
                    rgba,
                    w,
                    h,
                    x,
                    y,
                    radius + 1,
                    palette.line_strong.to_array(),
                );
                fill_circle(rgba, w, h, x, y, radius, color);
                continue;
            }
            if matches!(chip, StyleChip::NumberValue) {
                let value = overlay.options.number_start.to_string();
                let width = text::measure_ui_width(&value, font).unwrap_or_default();
                text::draw_text_bold(
                    rgba,
                    w,
                    h,
                    x as f32 - width * 0.5,
                    text::y_for_center(y as f32, font),
                    &value,
                    font,
                    palette.ink.to_array(),
                );
                continue;
            }
            let pill_rect = inset(rect, chip_inset);
            let pill_radius = (pill_rect.height / 2).max(6);
            if selected {
                fill_round(
                    rgba,
                    w,
                    h,
                    pill_rect,
                    pill_radius,
                    palette.accent_soft.to_array(),
                );
            } else if hover {
                fill_round(
                    rgba,
                    w,
                    h,
                    pill_rect,
                    pill_radius,
                    palette.hover.to_array(),
                );
            }
            if let StyleChip::Width(value) = chip {
                let width = (15.0 * scale).round() as i32;
                let height = (value * scale as f64).round().max(2.0) as i32;
                fill_round(
                    rgba,
                    w,
                    h,
                    IntRect {
                        x: x - width / 2,
                        y: y - height / 2,
                        width,
                        height,
                    },
                    height / 2,
                    ink,
                );
            } else if let StyleChip::Sticker(id) = chip {
                let label = style_chip_label(chip);
                let icon_sz = (16.0 * scale).round().max(14.0) as i32;
                let gap = (5.0 * scale).round().max(4.0) as i32;
                let text_w = text::measure_ui_width(&label, font).unwrap_or_default();
                let total_w = icon_sz + gap + text_w.ceil() as i32;
                let start_x = x - total_w / 2;
                if let Some(sticker_img) = crate::annotate::stickers::image(id) {
                    blit_sticker_thumb(
                        rgba,
                        w,
                        h,
                        sticker_img,
                        IntRect {
                            x: start_x,
                            y: y - icon_sz / 2,
                            width: icon_sz,
                            height: icon_sz,
                        },
                    );
                }
                text::draw_ui_text(
                    rgba,
                    w,
                    h,
                    (start_x + icon_sz + gap) as f32,
                    text::y_for_center(y as f32, font),
                    &label,
                    font,
                    ink,
                );
            } else {
                let label = style_chip_label(chip);
                let width = text::measure_ui_width(&label, font).unwrap_or_default();
                text::draw_ui_text(
                    rgba,
                    w,
                    h,
                    x as f32 - width * 0.5,
                    text::y_for_center(y as f32, font),
                    &label,
                    font,
                    ink,
                );
            }
        }
    }

    /// 悬浮工具岛:按高频标注组与核心输出组分层排布,仅复制为实心主操作;
    /// 当前工具使用强调色浅底,取消悬停用危险语义色,更多菜单优先向选区外展开。
    fn draw_unified_toolbar(
        &self,
        rgba: &mut [u8],
        w: u32,
        h: u32,
        selection: PhysicalRect,
        scene: &Scene,
        overlay: Option<&AnnotationOverlay>,
    ) {
        let metrics = self.metrics;
        let text_input = overlay.map(|overlay| overlay.text_input).unwrap_or(false);
        let Some(toolbar) = unified_toolbar(metrics, selection, (w, h), scene.flags, text_input)
        else {
            return;
        };
        draw_panel_chrome(
            rgba,
            w,
            h,
            toolbar.panel,
            metrics.panel_radius,
            self.palette,
            metrics.scale,
        );
        let btn_inset = (4.5 * metrics.scale).round() as i32;
        let radius = (8.0 * metrics.scale).round() as i32;
        let mut previous: Option<SelectionAction> = None;
        for (action, rect) in toolbar.buttons.iter() {
            let hover = cursor_over(scene, *rect);
            let more_has_active_tool = *action == SelectionAction::More
                && overlay.is_some_and(|overlay| {
                    overlay
                        .tool
                        .is_some_and(|tool| toolbar.menu.contains(&SelectionAction::Tool(tool)))
                });
            let selected_tool = match (action, overlay) {
                (SelectionAction::Tool(tool), Some(overlay)) => overlay.tool == Some(*tool),
                (SelectionAction::Mode(mode), Some(overlay)) => {
                    overlay.tool == Some(mode.tool()) && overlay.mode == Some(*mode)
                }
                (SelectionAction::More, _) => more_has_active_tool,
                (_, _) => false,
            };
            // 只有复制是实心主操作。当前工具用浅底,避免第二个实心强调。
            let primary = *action == SelectionAction::Copy;
            let danger_hover = *action == SelectionAction::Cancel && hover;
            let active = selected_tool || (*action == SelectionAction::More && scene.more_open);
            let ink = if primary {
                self.palette.on_accent
            } else if danger_hover {
                self.palette.danger
            } else if active {
                self.palette.accent
            } else {
                self.palette.ink
            }
            .to_array();
            let mut icon_cx = rect.center().0;
            let icon_cy = rect.center().1;
            let pill = inset(*rect, btn_inset);
            if primary {
                let fill = if hover {
                    self.palette.accent_hover()
                } else {
                    self.palette.accent
                };
                fill_round_blend(rgba, w, h, pill, radius, fill.to_array());
                let label = action_label(*action);
                let text_w = text::measure_ui_width(&label, metrics.bar_font).unwrap_or_default();
                let gap = (4.0 * metrics.scale).round() as i32;
                let start = rect.center().0 - (metrics.bar_icon + gap + text_w.round() as i32) / 2;
                icon_cx = start + metrics.bar_icon / 2;
                text::draw_ui_text(
                    rgba,
                    w,
                    h,
                    (start + metrics.bar_icon + gap) as f32,
                    text::y_for_center(icon_cy as f32, metrics.bar_font),
                    &label,
                    metrics.bar_font,
                    ink,
                );
            } else if danger_hover {
                fill_round(rgba, w, h, pill, radius, self.palette.danger_soft.to_array());
            } else if active || hover {
                let fill = if active {
                    self.palette.accent_soft
                } else {
                    self.palette.hover
                };
                fill_round(rgba, w, h, pill, radius, fill.to_array());
                if active {
                    // A short underline keeps the current tool distinct from hover at every scale.
                    let half = (7.0 * metrics.scale).round() as i32;
                    let marker = IntRect {
                        x: rect.center().0 - half,
                        y: pill.bottom() - (3.0 * metrics.scale).round() as i32,
                        width: half * 2,
                        height: (2.0 * metrics.scale).round().max(1.0) as i32,
                    };
                    fill_round(
                        rgba,
                        w,
                        h,
                        marker,
                        marker.height / 2,
                        self.palette.accent.to_array(),
                    );
                }
            }
            self.draw_action_icon(rgba, w, h, *action, icon_cx, icon_cy, metrics.bar_icon, ink);
            if more_has_active_tool {
                let dot_r = (2.5 * metrics.scale).round().max(2.0) as i32;
                fill_circle(
                    rgba,
                    w,
                    h,
                    pill.right() - dot_r - (2.0 * metrics.scale).round() as i32,
                    pill.y + dot_r + (2.0 * metrics.scale).round() as i32,
                    dot_r,
                    self.palette.accent.to_array(),
                );
            }
            let group_break = matches!(
                (previous, *action),
                (Some(SelectionAction::Tool(_)), SelectionAction::Undo)
                    | (
                        Some(
                            SelectionAction::Tool(_)
                                | SelectionAction::Undo
                                | SelectionAction::Redo
                                | SelectionAction::Annotate
                        ),
                        SelectionAction::Pin
                            | SelectionAction::Save
                            | SelectionAction::QuickSave
                            | SelectionAction::Copy
                            | SelectionAction::Ocr
                            | SelectionAction::Qr
                            | SelectionAction::Cancel
                    )
                    | (
                        Some(
                            SelectionAction::Pin
                                | SelectionAction::Save
                                | SelectionAction::QuickSave
                                | SelectionAction::Copy
                                | SelectionAction::Ocr
                                | SelectionAction::Qr
                                | SelectionAction::Cancel
                        ),
                        SelectionAction::More
                    )
            );
            if group_break {
                for y in rect.y + rect.height / 4..rect.bottom() - rect.height / 4 {
                    blend(rgba, w, h, rect.x, y, self.palette.line.to_array());
                }
            }
            previous = Some(*action);
        }
        if let Some(overlay) = overlay {
            if !scene.more_open && !scene.menu_open {
                self.draw_style_strip(rgba, w, h, toolbar.panel, selection, scene, overlay);
            }
        }
        // 「更多」展开:带名称与快捷键提示的列表,内容和右键菜单相同。
        if !scene.more_open {
            return;
        }
        let items = toolbar.menu.clone();
        let Some((_, more_rect)) = toolbar
            .buttons
            .iter()
            .rev()
            .find(|(action, _)| *action == SelectionAction::More)
        else {
            return;
        };
        if items.is_empty() {
            return;
        }
        let panel = more_panel(
            metrics,
            Some(selection),
            *more_rect,
            Some(toolbar.panel),
            (w, h),
            &items,
        );
        draw_panel_chrome(
            rgba,
            w,
            h,
            panel,
            metrics.panel_radius,
            self.palette,
            metrics.scale,
        );
        self.draw_menu_rows(rgba, w, h, scene, overlay, panel, &items, false);
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_menu_rows(
        &self,
        rgba: &mut [u8],
        w: u32,
        h: u32,
        scene: &Scene,
        overlay: Option<&AnnotationOverlay>,
        panel: IntRect,
        items: &[SelectionAction],
        separate_last: bool,
    ) {
        let metrics = self.metrics;
        let shortcut_font = (metrics.menu_font * 0.84).round().max(10.0);
        for (action, rect) in
            scrolled_action_rects(metrics, panel, items, scene.menu_scroll, separate_last)
        {
            let hover = cursor_over(scene, rect);
            let active = match (action, overlay) {
                (SelectionAction::Tool(tool), Some(overlay)) => overlay.tool == Some(tool),
                (SelectionAction::Mode(mode), Some(overlay)) => {
                    overlay.tool == Some(mode.tool()) && overlay.mode == Some(mode)
                }
                _ => false,
            };
            let danger = matches!(action, SelectionAction::Cancel | SelectionAction::Delete);
            if hover {
                let fill = if danger {
                    self.palette.danger_soft
                } else {
                    self.palette.accent_soft
                };
                fill_round_blend(
                    rgba,
                    w,
                    h,
                    rect,
                    metrics.menu_hover_radius,
                    fill.to_array(),
                );
            } else if active {
                fill_round_blend(
                    rgba,
                    w,
                    h,
                    rect,
                    metrics.menu_hover_radius,
                    self.palette.accent_soft.to_array(),
                );
            }
            let color = if hover && danger {
                self.palette.danger
            } else if hover || active {
                self.palette.accent
            } else {
                self.palette.ink
            }
            .to_array();
            let (_, cy) = rect.center();
            self.draw_action_icon(
                rgba,
                w,
                h,
                action,
                rect.x + metrics.menu_icon_cx,
                cy,
                metrics.menu_icon,
                color,
            );
            let label = action_label(action);
            text::draw_text_bold(
                rgba,
                w,
                h,
                (rect.x + metrics.menu_text_x) as f32,
                text::y_for_center(cy as f32, metrics.menu_font),
                &label,
                metrics.menu_font,
                color,
            );
            if let Some(shortcut) = action_shortcut(action) {
                let sw = text::measure_ui_width(&shortcut, shortcut_font)
                    .unwrap_or(shortcut_font * 0.65 * shortcut.len() as f32);
                let sx = (rect.right() - metrics.menu_pad * 2) as f32 - sw;
                let shortcut_color = if hover && danger {
                    self.palette.danger
                } else if hover || active {
                    self.palette.accent
                } else {
                    self.palette.muted
                }
                .to_array();
                text::draw_ui_text(
                    rgba,
                    w,
                    h,
                    sx,
                    text::y_for_center(cy as f32, shortcut_font),
                    &shortcut,
                    shortcut_font,
                    shortcut_color,
                );
            }
        }
    }

    /// 精致圆点手柄:微阴影外晕 + 强调环 + 纯白内芯,亮暗背景均锐利可辨。
    fn draw_handles(&self, rgba: &mut [u8], w: u32, h: u32, rect: PhysicalRect) {
        let outer = self.metrics.handle_radius;
        let ring = (2.0 * self.metrics.scale).round().max(2.0) as i32;
        let core = (outer - ring).max(2);
        let shadow = [0, 0, 0, self.palette.floating_shadow_alpha];
        let accent = self.palette.accent.to_array();
        let knob = self.palette.knob_fill().to_array();
        for kind in ALL_HANDLES {
            let (cx, cy) = handle_anchor(rect, kind);
            fill_circle(rgba, w, h, cx, cy, outer + 1, shadow);
            fill_circle(rgba, w, h, cx, cy, outer, accent);
            fill_circle(rgba, w, h, cx, cy, core, knob);
        }
    }

    /// 可见横条的面板。横条关闭或没有按钮时,徽标不需要避开它。
    fn size_badge_obstacle(
        &self,
        scene: &Scene,
        selection: PhysicalRect,
        text_input: bool,
    ) -> Option<IntRect> {
        if !scene.toolbar_visible {
            return None;
        }
        unified_toolbar(
            self.metrics,
            selection,
            (self.width, self.height),
            scene.flags,
            text_input,
        )
        .map(|toolbar| toolbar.panel)
    }

    /// 徽标尺寸与落点。文字量不到时不画。
    fn size_badge_rect(
        &self,
        rect: PhysicalRect,
        cursor: (i32, i32),
        avoid: Option<IntRect>,
        fps: u32,
        snap_kind: Option<SnapKind>,
    ) -> Option<IntRect> {
        self.size_badge_layout(rect, cursor, avoid, fps, snap_kind)
            .map(|(_, panel)| panel)
    }

    fn size_badge_layout(
        &self,
        rect: PhysicalRect,
        cursor: (i32, i32),
        avoid: Option<IntRect>,
        fps: u32,
        snap_kind: Option<SnapKind>,
    ) -> Option<(String, IntRect)> {
        let metrics = self.metrics;
        let font = metrics.badge_font;
        let mut label = size_readout(rect);
        if fps > 0 {
            label = format!(
                "{label} · {}",
                crate::i18n::tp("record.bar.fps", &[("fps", &fps.to_string())])
            );
        }
        if let Some(kind) = snap_kind {
            let kind_label = i18n::t(match kind {
                SnapKind::Window => "selection.snap.window",
                SnapKind::Control => "selection.snap.control",
            });
            label = format!("{kind_label} · {label}");
        }
        // 数字采用等宽槽测宽,拖选或缩放时胶囊宽度稳定不抖动。
        let text_width = text::measure_ui_stable_width(&label, font)?;
        let dot_extra = if snap_kind.is_some() {
            (10.0 * metrics.scale).round() as i32
        } else {
            0
        };
        let width = text_width.ceil() as i32 + dot_extra + metrics.badge_pad_x * 2;
        let height = text::line_height(font).ceil() as i32 + metrics.badge_pad_y * 2;
        let panel = place_size_badge(
            rect,
            cursor,
            (self.width, self.height),
            width,
            height,
            metrics.badge_margin,
            avoid,
        );
        Some((label, panel))
    }

    /// 等宽尺寸徽标胶囊:接入 Palette 浮层令牌,落在不压光标、不与横条重叠的最远角外侧。
    #[allow(clippy::too_many_arguments)]
    fn draw_size_badge(
        &self,
        rgba: &mut [u8],
        w: u32,
        h: u32,
        rect: PhysicalRect,
        cursor: (i32, i32),
        avoid: Option<IntRect>,
        fps: u32,
        snap_kind: Option<SnapKind>,
    ) {
        let metrics = self.metrics;
        let font = metrics.badge_font;
        let Some((label, panel)) = self.size_badge_layout(rect, cursor, avoid, fps, snap_kind)
        else {
            return;
        };
        draw_panel_chrome(
            rgba,
            w,
            h,
            panel,
            panel.height / 2,
            self.palette,
            metrics.scale,
        );
        let actual_w = text::measure_ui_width(&label, font).unwrap_or_default();
        let text_x = if snap_kind.is_some() {
            let dot_r = (3.0 * metrics.scale).round().max(2.0) as i32;
            let dot_gap = (6.0 * metrics.scale).round().max(4.0) as i32;
            let content_w = (dot_r * 2 + dot_gap) as f32 + actual_w;
            let start_x = panel.center().0 as f32 - content_w * 0.5;
            fill_circle(
                rgba,
                w,
                h,
                (start_x + dot_r as f32).round() as i32,
                panel.center().1,
                dot_r,
                self.palette.accent.to_array(),
            );
            start_x + (dot_r * 2 + dot_gap) as f32
        } else {
            panel.center().0 as f32 - actual_w * 0.5
        };
        text::draw_text_bold(
            rgba,
            w,
            h,
            text_x,
            text::y_for_center(panel.center().1 as f32, font),
            &label,
            font,
            self.palette.ink.to_array(),
        );
    }

    /// R7:窗口/控件智能吸附高亮轮廓——低透明强调色漫射 + 高对比双层描边 + 四角精标。
    /// 尺寸徽标由调用方在光标有效时另画。仅在尚无选区时出现。
    fn draw_snap_highlight(
        &self,
        rgba: &mut [u8],
        w: u32,
        h: u32,
        rect: PhysicalRect,
        snap_kind: Option<SnapKind>,
    ) {
        let sel = IntRect::from(rect);
        if sel.is_empty() {
            return;
        }
        let accent = self.palette.accent.to_array();
        let halo = halo_for_palette(self.palette);
        let wash_alpha = match snap_kind {
            Some(SnapKind::Control) => 44,
            _ => 32,
        };
        let fill = [accent[0], accent[1], accent[2], wash_alpha];
        let clip = IntRect {
            x: 0,
            y: 0,
            width: w as i32,
            height: h as i32,
        };
        let visible = sel.intersect(clip);
        for y in visible.y..visible.bottom() {
            for x in visible.x..visible.right() {
                blend(rgba, w, h, x, y, fill);
            }
        }
        let border = outline_thickness(self.metrics.scale);
        paint_outline_band(
            rgba,
            w,
            h,
            sel.x - border,
            sel.y - border,
            sel.right() - 1 + border,
            sel.bottom() - 1 + border,
            border,
            halo,
        );
        paint_outline_band(
            rgba,
            w,
            h,
            sel.x,
            sel.y,
            sel.right() - 1,
            sel.bottom() - 1,
            border,
            accent,
        );
        // 四角内侧短角标,让窗口/控件边界吸附轮廓更利落易辨。
        let arm = ((10.0 * self.metrics.scale).round() as i32)
            .min(sel.width / 4)
            .min(sel.height / 4);
        let thick = (border + 1).min(sel.width / 2).min(sel.height / 2);
        if arm >= thick && thick > 0 {
            let x0 = sel.x;
            let y0 = sel.y;
            let x1 = sel.right();
            let y1 = sel.bottom();
            for rect in [
                IntRect { x: x0, y: y0, width: arm, height: thick },
                IntRect { x: x0, y: y0, width: thick, height: arm },
                IntRect { x: x1 - arm, y: y0, width: arm, height: thick },
                IntRect { x: x1 - thick, y: y0, width: thick, height: arm },
                IntRect { x: x0, y: y1 - thick, width: arm, height: thick },
                IntRect { x: x0, y: y1 - arm, width: thick, height: arm },
                IntRect { x: x1 - arm, y: y1 - thick, width: arm, height: thick },
                IntRect { x: x1 - thick, y: y1 - arm, width: thick, height: arm },
            ] {
                fill_rect(rgba, w, h, rect, accent);
            }
        }
    }

    /// 共用 SVG 图标按目标物理尺寸栅格化。
    #[allow(clippy::too_many_arguments)]
    fn draw_action_icon(
        &self,
        rgba: &mut [u8],
        w: u32,
        h: u32,
        action: SelectionAction,
        cx: i32,
        cy: i32,
        size: i32,
        ink: [u8; 4],
    ) {
        icons::draw(rgba, w, h, action, cx, cy, size, ink);
    }

    /// 统一横条与「更多」面板的悬停图标(提示名称用);菜单打开时让位。
    fn hovered_icon(
        &self,
        scene: &Scene,
        overlay: Option<&AnnotationOverlay>,
        w: u32,
        h: u32,
    ) -> Option<(SelectionAction, IntRect)> {
        if scene.menu_open {
            return None;
        }
        if !scene.toolbar_visible {
            return None;
        }
        let selection = scene.selection?;
        let text_input = overlay.map(|overlay| overlay.text_input).unwrap_or(false);
        let toolbar = unified_toolbar(self.metrics, selection, (w, h), scene.flags, text_input)?;
        if scene.more_open {
            let items = toolbar.menu.clone();
            if !items.is_empty() {
                let Some(more_rect) = toolbar
                    .buttons
                    .iter()
                    .rev()
                    .find(|(action, _)| *action == SelectionAction::More)
                    .map(|(_, rect)| rect)
                else {
                    return toolbar
                        .buttons
                        .into_iter()
                        .find(|(_, rect)| cursor_over(scene, *rect));
                };
                let panel = more_panel(
                    self.metrics,
                    Some(selection),
                    *more_rect,
                    Some(toolbar.panel),
                    (w, h),
                    &items,
                );
                if let Some(hit) = more_item_rects(self.metrics, panel, &items)
                    .into_iter()
                    .find(|(_, rect)| cursor_over(scene, *rect))
                {
                    return Some(hit);
                }
            }
        }
        toolbar
            .buttons
            .into_iter()
            .find(|(_, rect)| cursor_over(scene, *rect))
    }

    fn draw_hover_tooltip(
        &self,
        rgba: &mut [u8],
        w: u32,
        h: u32,
        action: SelectionAction,
        anchor: IntRect,
    ) {
        let metrics = self.metrics;
        let label = tooltip_label(action);
        let font = metrics.menu_font;
        let Some(text_width) = text::measure_ui_width(&label, font) else {
            return;
        };
        let pad_x = metrics.badge_pad_x.max(8);
        let pad_y = metrics.badge_pad_y.max(4);
        let gap = metrics.badge_margin.max(6);
        let width = (text_width.ceil() as i32 + pad_x * 2).max(24);
        let height = text::line_height(font).ceil() as i32 + pad_y * 2;
        let Some(panel) = place_tooltip(anchor, width, height, gap, (w as i32, h as i32)) else {
            return;
        };
        draw_panel_chrome(rgba, w, h, panel, height / 2, self.palette, metrics.scale);
        text::draw_ui_text(
            rgba,
            w,
            h,
            (panel.x + pad_x) as f32,
            text::y_for_center(panel.center().1 as f32, font),
            &label,
            font,
            self.palette.ink.to_array(),
        );
    }

    /// 右键菜单:左图标 + 中名称 + 右快捷键提示;全部颜色与几何接入 Palette/metrics。
    fn draw_menu(
        &self,
        rgba: &mut [u8],
        w: u32,
        h: u32,
        scene: &Scene,
        overlay: Option<&AnnotationOverlay>,
    ) {
        let metrics = self.metrics;
        let text_input = overlay.map(|overlay| overlay.text_input).unwrap_or(false);
        let items = current_menu_items(metrics, scene.selection, (w, h), scene.flags, text_input);
        let panel = menu_panel(metrics, scene.menu_anchor, (w, h), &items);
        draw_panel_chrome(
            rgba,
            w,
            h,
            panel,
            metrics.panel_radius,
            self.palette,
            metrics.scale,
        );
        let separate = items.last() == Some(&SelectionAction::Cancel);
        if separate && items.len() > 1 {
            let sep_y = menu_separator_y(metrics, panel, &items);
            for x in panel.x + metrics.menu_pad..panel.right() - metrics.menu_pad {
                blend(rgba, w, h, x, sep_y, self.palette.line.to_array());
            }
        }
        self.draw_menu_rows(rgba, w, h, scene, overlay, panel, &items, separate);
    }

    /// 圆角放大镜取色卡:圆角抗锯齿放大视窗 + 双层中心像素框 + 色块/当前格式读数
    /// (HEX/RGB/HSL) + 光标像素坐标 `(x, y)` 与激活格式高亮 + 快捷键提示。
    fn draw_magnifier(
        &self,
        rgba: &mut [u8],
        w: u32,
        h: u32,
        cursor: (i32, i32),
        color_format: ColorFormat,
    ) {
        let layout = mag_layout(self.scale);
        let panel = magnifier_rect(cursor, (w, h), self.scale);
        draw_panel_chrome(
            rgba,
            w,
            h,
            panel,
            self.metrics.panel_radius,
            self.palette,
            layout.scale,
        );
        let px = panel.x + (panel.width - layout.edge) / 2;
        let py = panel.y + layout.pad;
        let viewport = IntRect {
            x: px,
            y: py,
            width: layout.edge,
            height: layout.edge,
        };
        let block = layout.block;
        let vp_r = layout.viewport_radius as f32;
        for dy in 0..layout.edge {
            for dx in 0..layout.edge {
                let x = px + dx;
                let y = py + dy;
                let cov = round_rect_coverage(viewport, vp_r, x, y);
                if cov <= 0.0 {
                    continue;
                }
                let src = self.sample(
                    cursor.0 - layout.half + dx / block,
                    cursor.1 - layout.half + dy / block,
                );
                let pixel = [src[0], src[1], src[2], 255];
                blend_cov(rgba, w, h, x, y, pixel, cov);
            }
        }
        let ox = px + layout.half * block;
        let oy = py + layout.half * block;
        let accent = self.palette.accent.to_array();
        let halo = halo_for_palette(self.palette);
        // 细准星辅助线(避开中心像素块,保持取色点内部完全原色可见)。
        let guide = [accent[0], accent[1], accent[2], 72];
        let mid_x = ox + block / 2;
        let mid_y = oy + block / 2;
        for dx in 1..layout.edge - 1 {
            let x = px + dx;
            if x < ox - 1 || x > ox + block {
                let cov = round_rect_coverage(viewport, vp_r, x, mid_y);
                if cov > 0.0 {
                    blend_cov(rgba, w, h, x, mid_y, guide, cov);
                }
            }
        }
        for dy in 1..layout.edge - 1 {
            let y = py + dy;
            if y < oy - 1 || y > oy + block {
                let cov = round_rect_coverage(viewport, vp_r, mid_x, y);
                if cov > 0.0 {
                    blend_cov(rgba, w, h, mid_x, y, guide, cov);
                }
            }
        }
        // 双层中心目标框:外 1px 对比晕边 + 内 1px 强调框。
        paint_outline_band(
            rgba,
            w,
            h,
            ox - 1,
            oy - 1,
            ox + block,
            oy + block,
            1,
            halo,
        );
        paint_outline_band(
            rgba,
            w,
            h,
            ox,
            oy,
            ox + block - 1,
            oy + block - 1,
            1,
            accent,
        );
        stroke_round_blend(
            rgba,
            w,
            h,
            viewport,
            layout.viewport_radius,
            self.palette.line_strong.to_array(),
        );

        let center = self.sample(cursor.0, cursor.1);
        let line = format_color(center, color_format);
        let swatch = layout.swatch;
        let inner_max = (panel.width - layout.pad * 2).max(layout.edge);
        // 长格式（rgb/hsl）在固定卡片宽度内自适应缩小字号，切换格式时不引起面板宽度跳动。
        let mut val_font = layout.font;
        let val_w = loop {
            let measured = text::measure_ui_width(&line, val_font)
                .unwrap_or(val_font * 0.62 * line.len() as f32)
                .ceil() as i32;
            if swatch + layout.swatch_gap + measured <= inner_max || val_font <= 9.0 {
                break measured;
            }
            val_font -= 0.5;
        };
        let row1_w = (swatch + layout.swatch_gap + val_w).min(inner_max);
        let footer_x = panel.x + (panel.width - row1_w) / 2;
        let footer_y = viewport.bottom() + layout.gap;
        let sw = IntRect {
            x: footer_x,
            y: footer_y + (layout.hex_row_h - swatch) / 2,
            width: swatch,
            height: swatch,
        };
        let sw_radius = (3.5 * layout.scale).round().max(3.0) as i32;
        fill_round(
            rgba,
            w,
            h,
            sw,
            sw_radius,
            [center[0], center[1], center[2], 255],
        );
        stroke_round_blend(
            rgba,
            w,
            h,
            sw,
            sw_radius,
            self.palette.line_strong.to_array(),
        );
        text::draw_ui_text(
            rgba,
            w,
            h,
            (sw.right() + layout.swatch_gap) as f32,
            text::y_for_center((footer_y + layout.hex_row_h / 2) as f32, val_font),
            &line,
            val_font,
            self.palette.ink.to_array(),
        );

        // 第二行:光标物理坐标 `(x, y)` + 当前激活格式胶囊高亮（HEX / RGB / HSL）。
        let coord_line = format!("({}, {})", cursor.0, cursor.1);
        let fmt_label = color_format.label();
        let row2_y = footer_y + layout.hex_row_h + layout.row_gap;
        let row2_cy = row2_y + layout.rgb_row_h / 2;
        let coord_w = text::measure_ui_width(&coord_line, layout.rgb_font)
            .unwrap_or(layout.rgb_font * 0.6 * coord_line.len() as f32)
            .ceil() as i32;
        let badge_font = (layout.rgb_font * 0.88).round().max(8.5);
        let badge_text_w = text::measure_ui_width(fmt_label, badge_font)
            .unwrap_or(badge_font * 0.65 * fmt_label.len() as f32)
            .ceil() as i32;
        let badge_pad_x = (5.0 * layout.scale).round().max(4.0) as i32;
        let badge_w = badge_text_w + badge_pad_x * 2;
        let badge_h = (layout.rgb_row_h - (1.0 * layout.scale).round() as i32).max(12);
        let row2_gap = (6.0 * layout.scale).round().max(4.0) as i32;
        let row2_total = coord_w + row2_gap + badge_w;
        let row2_x = panel.center().0 - row2_total / 2;
        text::draw_ui_text(
            rgba,
            w,
            h,
            row2_x as f32,
            text::y_for_center(row2_cy as f32, layout.rgb_font),
            &coord_line,
            layout.rgb_font,
            self.palette.ink.gamma_multiply(0.78).to_array(),
        );
        let badge_rect = IntRect {
            x: row2_x + coord_w + row2_gap,
            y: row2_cy - badge_h / 2,
            width: badge_w,
            height: badge_h,
        };
        fill_round_blend(
            rgba,
            w,
            h,
            badge_rect,
            badge_rect.height / 2,
            self.palette.accent_soft.to_array(),
        );
        text::draw_ui_text(
            rgba,
            w,
            h,
            (badge_rect.x + badge_pad_x) as f32,
            text::y_for_center(row2_cy as f32, badge_font),
            fmt_label,
            badge_font,
            self.palette.accent.to_array(),
        );

        // 第三行:C 复制 · F 切格式提示(次要墨色)。
        let hint = i18n::t("selection.picker.copy_hint");
        let hint_y = row2_y + layout.rgb_row_h + layout.row_gap;
        let hint_actual_w = text::measure_ui_width(&hint, layout.hint_font).unwrap_or_default();
        text::draw_ui_text(
            rgba,
            w,
            h,
            panel.center().0 as f32 - hint_actual_w * 0.5,
            text::y_for_center((hint_y + layout.hint_row_h / 2) as f32, layout.hint_font),
            &hint,
            layout.hint_font,
            self.palette.muted.to_array(),
        );
    }
}

/// 将解码后的贴纸 RGBA 素材双线性缩放到样式条缩略矩形内并 alpha 混合。
fn blit_sticker_thumb(
    rgba: &mut [u8],
    w: u32,
    h: u32,
    sticker: &image::RgbaImage,
    dest: IntRect,
) {
    if dest.width <= 0 || dest.height <= 0 || sticker.width() == 0 || sticker.height() == 0 {
        return;
    }
    let sw = sticker.width() as f32;
    let sh = sticker.height() as f32;
    for dy in 0..dest.height {
        let sy = (((dy as f32 + 0.5) / dest.height as f32) * sh - 0.5)
            .clamp(0.0, (sw.max(sh) - 1.0).max(0.0))
            .min(sh - 1.0);
        let y0 = sy.floor() as u32;
        let y1 = (y0 + 1).min(sticker.height() - 1);
        let fy = sy - y0 as f32;
        for dx in 0..dest.width {
            let sx = (((dx as f32 + 0.5) / dest.width as f32) * sw - 0.5)
                .clamp(0.0, sw - 1.0);
            let x0 = sx.floor() as u32;
            let x1 = (x0 + 1).min(sticker.width() - 1);
            let fx = sx - x0 as f32;
            let p00 = sticker.get_pixel(x0, y0).0;
            let p10 = sticker.get_pixel(x1, y0).0;
            let p01 = sticker.get_pixel(x0, y1).0;
            let p11 = sticker.get_pixel(x1, y1).0;
            let mut px = [0u8; 4];
            for c in 0..4 {
                let top = f32::from(p00[c]) * (1.0 - fx) + f32::from(p10[c]) * fx;
                let bot = f32::from(p01[c]) * (1.0 - fx) + f32::from(p11[c]) * fx;
                px[c] = (top * (1.0 - fy) + bot * fy).round().clamp(0.0, 255.0) as u8;
            }
            if px[3] > 0 {
                blend(rgba, w, h, dest.x + dx, dest.y + dy, px);
            }
        }
    }
}

fn place_tooltip(
    anchor: IntRect,
    width: i32,
    height: i32,
    gap: i32,
    screen: (i32, i32),
) -> Option<IntRect> {
    let (sw, sh) = screen;
    if width <= 0 || height <= 0 || width > sw || height > sh {
        return None;
    }
    let (ax, ay) = anchor.center();
    // 工具条是单行按钮。提示优先放在按钮上方,放不下再放下方。
    // 左右候选会盖住相邻按钮,只在上下都出屏时使用。
    let centered_x = (ax - width / 2).clamp(0, sw - width);
    let centered_y = (ay - height / 2).clamp(0, sh - height);
    let candidates = [
        (centered_x, anchor.y - height - gap),
        (centered_x, anchor.bottom() + gap),
        (anchor.x - width - gap, centered_y),
        (anchor.right() + gap, centered_y),
    ];
    for (x, y) in candidates {
        if x >= 0 && y >= 0 && x + width <= sw && y + height <= sh {
            return Some(IntRect {
                x,
                y,
                width,
                height,
            });
        }
    }
    Some(IntRect {
        x: (ax - width / 2).clamp(0, sw - width),
        y: (anchor.y - height - gap).clamp(0, sh - height),
        width,
        height,
    })
}

fn panel_shadow_pad(scale: f32) -> i32 {
    let scale = if scale.is_finite() {
        scale.clamp(1.0, 4.0)
    } else {
        1.0
    };
    let far_y = (3.0 * scale).round().max(2.0) as i32;
    let spread = (1.0 * scale).round().max(1.0) as i32;
    far_y + spread + 1
}

fn outline_thickness(scale: f32) -> i32 {
    let scale = if scale.is_finite() {
        scale.clamp(1.0, 4.0)
    } else {
        1.0
    };
    (2.0 * scale.sqrt()).round().max(2.0) as i32
}

fn draw_panel_chrome(
    rgba: &mut [u8],
    w: u32,
    h: u32,
    rect: IntRect,
    radius: i32,
    palette: Palette,
    scale: f32,
) {
    if rect.width <= 0 || rect.height <= 0 {
        return;
    }
    let scale = if scale.is_finite() {
        scale.clamp(1.0, 4.0)
    } else {
        1.0
    };
    let r = (radius as f32)
        .min(rect.width as f32 * 0.5)
        .min(rect.height as f32 * 0.5)
        .max(0.0);
    let far_y = (3.0 * scale).round().max(2.0) as i32;
    let near_y = (1.5 * scale).round().max(1.0) as i32;
    let spread = (1.0 * scale).round().max(1.0) as i32;
    let shadow_far = IntRect {
        x: rect.x - spread,
        y: rect.y + far_y,
        width: rect.width + spread * 2,
        height: rect.height,
    };
    let shadow_near = IntRect {
        y: rect.y + near_y,
        ..rect
    };
    fill_round_blend(
        rgba,
        w,
        h,
        shadow_far,
        radius + spread,
        [0, 0, 0, palette.shadow_alpha],
    );
    fill_round_blend(
        rgba,
        w,
        h,
        shadow_near,
        radius,
        [0, 0, 0, palette.floating_shadow_alpha / 2],
    );
    let surface = palette.elevated.to_array();
    let border = palette.line_strong.to_array();
    for y in rect.y..rect.bottom() {
        for x in rect.x..rect.right() {
            let outer_cov = round_rect_coverage(rect, r, x, y);
            if outer_cov <= 0.0 {
                continue;
            }
            let inner_cov = round_rect_offset_coverage(rect, r, -1.0, x, y);
            if inner_cov >= 1.0 {
                put(rgba, w, h, x, y, surface);
                continue;
            }
            blend_cov(rgba, w, h, x, y, surface, outer_cov);
            let border_cov = (outer_cov - inner_cov).clamp(0.0, 1.0);
            if border_cov > 0.0 {
                blend_cov(rgba, w, h, x, y, border, border_cov);
            }
        }
    }
}

fn inset(rect: IntRect, by: i32) -> IntRect {
    IntRect {
        x: rect.x + by,
        y: rect.y + by,
        width: (rect.width - 2 * by).max(0),
        height: (rect.height - 2 * by).max(0),
    }
}

fn restore_rect(dst: &mut [u8], src: &[u8], stride_px: usize, rect: IntRect) {
    if rect.is_empty() {
        return;
    }
    for row in 0..rect.height as usize {
        let offset = ((rect.y as usize + row) * stride_px + rect.x as usize) * 4;
        let count = rect.width as usize * 4;
        if offset + count <= dst.len() && offset + count <= src.len() {
            dst[offset..offset + count].copy_from_slice(&src[offset..offset + count]);
        }
    }
}

fn punch_hole(
    rgba: &mut [u8],
    original: &[u8],
    stride_px: usize,
    rect: PhysicalRect,
    clip: Option<IntRect>,
) {
    let hole = IntRect::from(rect);
    let hole = match clip {
        Some(clip) => hole.intersect(clip),
        None => hole,
    };
    restore_rect(rgba, original, stride_px, hole);
}

/// 选区双层高对比描边:外层对比晕边 + 内层强调色,随 scale (1.0–4.0) 保持锐利清晰。
fn outline_selection(
    rgba: &mut [u8],
    w: u32,
    h: u32,
    rect: PhysicalRect,
    palette: Palette,
    scale: f32,
) {
    let border = outline_thickness(scale);
    let x0 = rect.x as i32;
    let y0 = rect.y as i32;
    let x1 = x0 + rect.width as i32 - 1;
    let y1 = y0 + rect.height as i32 - 1;
    paint_outline_band(
        rgba,
        w,
        h,
        x0 - border,
        y0 - border,
        x1 + border,
        y1 + border,
        border,
        halo_for_palette(palette),
    );
    paint_outline_band(
        rgba,
        w,
        h,
        x0,
        y0,
        x1,
        y1,
        border,
        palette.accent.to_array(),
    );
}

/// 矩形外圈 `thickness` 像素(向内),越界像素由 `put` 丢弃。
#[allow(clippy::too_many_arguments)]
fn paint_outline_band(
    rgba: &mut [u8],
    w: u32,
    h: u32,
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
    thickness: i32,
    color: [u8; 4],
) {
    if thickness <= 0 || x1 < x0 || y1 < y0 {
        return;
    }
    for t in 0..thickness {
        let left = x0 + t;
        let right = x1 - t;
        let top = y0 + t;
        let bottom = y1 - t;
        if left > right || top > bottom {
            break;
        }
        for x in left..=right {
            put(rgba, w, h, x, top, color);
            if bottom != top {
                put(rgba, w, h, x, bottom, color);
            }
        }
        for y in (top + 1)..bottom {
            put(rgba, w, h, left, y, color);
            if right != left {
                put(rgba, w, h, right, y, color);
            }
        }
    }
}

/// 半透明混合版矩形外圈描边（供聚光灯外发光与内侧高光护边使用）。
#[allow(clippy::too_many_arguments)]
fn paint_outline_band_blend(
    rgba: &mut [u8],
    w: u32,
    h: u32,
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
    thickness: i32,
    color: [u8; 4],
) {
    if thickness <= 0 || x1 < x0 || y1 < y0 || color[3] == 0 {
        return;
    }
    for t in 0..thickness {
        let left = x0 + t;
        let right = x1 - t;
        let top = y0 + t;
        let bottom = y1 - t;
        if left > right || top > bottom {
            break;
        }
        for x in left..=right {
            blend(rgba, w, h, x, top, color);
            if bottom != top {
                blend(rgba, w, h, x, bottom, color);
            }
        }
        for y in (top + 1)..bottom {
            blend(rgba, w, h, left, y, color);
            if right != left {
                blend(rgba, w, h, right, y, color);
            }
        }
    }
}

// ---- 窗口模式布局（聚光灯信息胶囊、底部 Window HUD、单击锁定动作条、居中速搜抽屉） ----

/// 底部极简 Window HUD 布局（绘制与引擎命中同源）。
#[derive(Debug, Clone, PartialEq)]
pub struct WindowHud {
    pub panel: IntRect,
    pub buttons: Vec<(WindowHudButton, IntRect)>,
    pub(crate) labels: Vec<String>,
    pub(crate) font: f32,
    pub(crate) icon_size: i32,
}

/// 单击锁定态浮动窗口动作条布局（绘制与引擎命中同源）。
#[derive(Debug, Clone, PartialEq)]
pub struct WindowActionBar {
    pub panel: IntRect,
    pub buttons: Vec<(WindowBarButton, IntRect)>,
}

/// 居中跨屏窗口速搜抽屉布局（绘制、命中与 IME 光标同源）。
#[derive(Debug, Clone, PartialEq)]
pub struct WindowPickerLayout {
    pub panel: IntRect,
    pub search_rect: IntRect,
    pub list_rect: IntRect,
    pub visible_rows: usize,
    pub rows: Vec<(usize, IntRect)>,
    pub footer_rect: IntRect,
    pub actions: Vec<(WindowPickerAction, IntRect)>,
    pub close_rect: IntRect,
}

struct WindowInfoCapsuleLayout {
    panel: IntRect,
    font: f32,
    dot_cx: i32,
    app_x: i32,
    app_label: String,
    title_part: Option<(i32, i32, String)>,
    dims_part: Option<(i32, i32, String)>,
    badge_pill: Option<(IntRect, String, f32)>,
}

fn window_bar_tooltip(button: WindowBarButton, shadow_enabled: bool) -> String {
    match button {
        WindowBarButton::Copy => {
            format!("{} · {MOD_LABEL}+C", i18n::t("selection.action.copy"))
        }
        WindowBarButton::Save => {
            format!("{} · {MOD_LABEL}+S", i18n::t("selection.action.save"))
        }
        WindowBarButton::QuickSave => {
            format!(
                "{} · {MOD_LABEL}+Shift+S",
                i18n::t("selection.action.quick_save")
            )
        }
        WindowBarButton::Pin => format!("{} · P", i18n::t("selection.action.pin")),
        WindowBarButton::Preview => format!("{} · Enter", i18n::t("selection.window.preview")),
        WindowBarButton::Ocr => i18n::t("selection.action.ocr"),
        WindowBarButton::Qr => i18n::t("selection.action.qr"),
        WindowBarButton::ShadowToggle => format!(
            "{} · S",
            i18n::t(if shadow_enabled {
                "selection.window.shadow_on"
            } else {
                "selection.window.shadow_off"
            })
        ),
    }
}

fn picker_action_label(action: WindowPickerAction, shadow_enabled: bool) -> String {
    match action {
        WindowPickerAction::Copy => i18n::t("selection.action.copy"),
        WindowPickerAction::Save => i18n::t("selection.action.save"),
        WindowPickerAction::Pin => i18n::t("selection.action.pin"),
        WindowPickerAction::Preview => i18n::t("selection.action.annotate"),
        WindowPickerAction::ShadowToggle => i18n::t(if shadow_enabled {
            "selection.window.shadow_short_on"
        } else {
            "selection.window.shadow_short_off"
        }),
        WindowPickerAction::Close => "Esc".to_string(),
    }
}

/// 底部居中极简 Window HUD：集成阴影开关徽标、全部窗口 (`Cmd/Ctrl+K`)、
/// 切换区域框选 (`Space`) 与退出 (`Esc`)，窄屏下自动收缩不越界。
pub fn window_hud(
    metrics: ChromeMetrics,
    screen: (u32, u32),
    shadow_enabled: bool,
    allow_region_switch: bool,
) -> WindowHud {
    let scale = metrics.scale;
    let sw = screen.0 as i32;
    let sh = screen.1 as i32;
    let height = (38.0 * scale).round().max(34.0) as i32;
    let font = (12.5 * scale).round().max(11.0);
    let icon_size = (15.0 * scale).round().max(13.0) as i32;
    let gap = (5.0 * scale).round() as i32;
    let seg_pad = (12.0 * scale).round() as i32;
    let outer_pad = (6.0 * scale).round() as i32;
    let margin_bottom = (18.0 * scale).round() as i32;
    let max_panel_w = (sw - (20.0 * scale).round() as i32).max(120.min(sw));

    let full_items = |compact: bool| -> Vec<(WindowHudButton, String, bool)> {
        let mut items = Vec::with_capacity(4);
        let shadow_label = if compact {
            i18n::t(if shadow_enabled {
                "selection.window.shadow_short_on"
            } else {
                "selection.window.shadow_short_off"
            })
        } else {
            format!(
                "{} · S",
                i18n::t(if shadow_enabled {
                    "selection.window.shadow_on"
                } else {
                    "selection.window.shadow_off"
                })
            )
        };
        items.push((WindowHudButton::ShadowToggle, shadow_label, true));
        let all_label = if compact {
            i18n::t("selection.window.all_windows")
        } else {
            format!("{} · {MOD_LABEL}+K", i18n::t("selection.window.all_windows"))
        };
        items.push((WindowHudButton::AllWindows, all_label, true));
        if allow_region_switch {
            let region_label = if compact {
                i18n::t("selection.window.switch_region")
            } else {
                format!("{} · Space", i18n::t("selection.window.switch_region"))
            };
            items.push((WindowHudButton::SwitchToRegion, region_label, true));
        }
        items.push((WindowHudButton::Cancel, "Esc".to_string(), false));
        items
    };

    let measure_segments = |items: &[(WindowHudButton, String, bool)]| -> Vec<i32> {
        items
            .iter()
            .map(|(_, label, has_icon)| {
                let tw = text::measure_ui_width(label, font)
                    .unwrap_or(font * 0.7 * label.chars().count() as f32)
                    .ceil() as i32;
                let icon_w = if *has_icon { icon_size + gap } else { 0 };
                (seg_pad * 2 + icon_w + tw).max((42.0 * scale).round() as i32)
            })
            .collect()
    };

    let mut items = full_items(false);
    let mut widths = measure_segments(&items);
    if outer_pad * 2 + widths.iter().sum::<i32>() > max_panel_w {
        items = full_items(true);
        widths = measure_segments(&items);
    }
    let raw_sum: i32 = widths.iter().sum();
    if outer_pad * 2 + raw_sum > max_panel_w && raw_sum > 0 {
        let avail = (max_panel_w - outer_pad * 2).max(items.len() as i32 * 24);
        for w in &mut widths {
            *w = ((*w as i64 * avail as i64) / raw_sum as i64).max(24) as i32;
        }
    }
    let panel_w = (outer_pad * 2 + widths.iter().sum::<i32>()).min(sw.max(1));
    let panel = IntRect {
        x: ((sw - panel_w) / 2).clamp(0, (sw - panel_w).max(0)),
        y: (sh - height - margin_bottom).clamp(0, (sh - height).max(0)),
        width: panel_w,
        height: height.min(sh.max(1)),
    };
    let mut x = panel.x + outer_pad;
    let mut buttons = Vec::with_capacity(items.len());
    let mut labels = Vec::with_capacity(items.len());
    for ((btn, label, _), seg_w) in items.into_iter().zip(widths) {
        let rect = IntRect {
            x,
            y: panel.y,
            width: seg_w.min((panel.right() - x).max(1)),
            height: panel.height,
        };
        x += seg_w;
        buttons.push((btn, rect));
        labels.push(label);
    }
    WindowHud {
        panel,
        buttons,
        labels,
        font,
        icon_size,
    }
}

/// 窗口锁定态紧凑动作条：智能外置避让（底边 → 顶边 → 右侧 → 左侧 → 窗内底边），并避让底部 HUD。
pub fn window_action_bar(
    metrics: ChromeMetrics,
    target: PhysicalRect,
    screen: (u32, u32),
    flags: FeatureFlags,
    shadow_enabled: bool,
    avoid_hud: Option<IntRect>,
) -> WindowActionBar {
    let scale = metrics.scale;
    let sw = screen.0 as i32;
    let sh = screen.1 as i32;
    let height = metrics.bar_button;
    let font = (metrics.bar_font * 0.94).round().max(11.0);
    let icon_size = (20.0 * scale).round().max(16.0) as i32;
    let gap = (5.0 * scale).round() as i32;
    let pad_x = (12.0 * scale).round() as i32;

    let mut kinds = Vec::with_capacity(7);
    if flags.toolbar_copy {
        kinds.push(WindowBarButton::Copy);
    }
    if flags.toolbar_save {
        kinds.push(WindowBarButton::Save);
        if flags.toolbar_quick_save {
            kinds.push(WindowBarButton::QuickSave);
        }
    }
    if flags.toolbar_pin && flags.pin_entry {
        kinds.push(WindowBarButton::Pin);
    }
    kinds.push(WindowBarButton::Preview);
    if flags.ocr_entry {
        kinds.push(WindowBarButton::Ocr);
    }
    if flags.qr_entry {
        kinds.push(WindowBarButton::Qr);
    }
    kinds.push(WindowBarButton::ShadowToggle);

    let button_width = |button: WindowBarButton, compact: bool| -> i32 {
        match button {
            WindowBarButton::Preview if !compact => {
                let label = i18n::t("selection.action.annotate");
                let tw = text::measure_ui_width(&label, font)
                    .unwrap_or(font * 0.7 * label.chars().count() as f32)
                    .ceil() as i32;
                (icon_size + gap + tw + pad_x * 2).max(metrics.bar_button * 2)
            }
            WindowBarButton::ShadowToggle if !compact => {
                let label = i18n::t(if shadow_enabled {
                    "selection.window.shadow_short_on"
                } else {
                    "selection.window.shadow_short_off"
                });
                let tw = text::measure_ui_width(&label, font)
                    .unwrap_or(font * 0.7 * label.chars().count() as f32)
                    .ceil() as i32;
                (icon_size + gap + tw + pad_x * 2).max((metrics.bar_button as f32 * 1.8).round() as i32)
            }
            _ => metrics.bar_button,
        }
    };

    let mut widths: Vec<i32> = kinds.iter().map(|&b| button_width(b, false)).collect();
    if widths.iter().sum::<i32>() > sw - (16.0 * scale).round() as i32 {
        widths = kinds.iter().map(|&b| button_width(b, true)).collect();
    }
    let panel_w = widths.iter().sum::<i32>().min(sw.max(1));
    let margin = metrics.bar_margin;
    let sel = IntRect::from(target);
    let clamp_x = |x: i32| x.clamp(0, (sw - panel_w).max(0));
    let clamp_y = |y: i32| y.clamp(0, (sh - height).max(0));
    let centered_x = clamp_x(sel.x + (sel.width - panel_w) / 2);
    let centered_y = clamp_y(sel.y + (sel.height - height) / 2);

    let candidates = [
        IntRect {
            x: centered_x,
            y: sel.bottom() + margin,
            width: panel_w,
            height,
        },
        IntRect {
            x: centered_x,
            y: sel.y - margin - height,
            width: panel_w,
            height,
        },
        IntRect {
            x: sel.right() + margin,
            y: centered_y,
            width: panel_w,
            height,
        },
        IntRect {
            x: sel.x - margin - panel_w,
            y: centered_y,
            width: panel_w,
            height,
        },
    ];
    let fits = |r: IntRect| r.x >= 0 && r.y >= 0 && r.right() <= sw && r.bottom() <= sh;
    let clear_of_hud = |r: IntRect| avoid_hud.is_none_or(|hud| !intersects(r, hud));
    let clear_of_sel = |r: IntRect| !intersects(r, sel);

    let panel = candidates
        .iter()
        .copied()
        .find(|&r| fits(r) && clear_of_sel(r) && clear_of_hud(r))
        .or_else(|| {
            candidates
                .iter()
                .copied()
                .find(|&r| fits(r) && clear_of_sel(r))
        })
        .unwrap_or_else(|| {
            let mut inside = IntRect {
                x: centered_x,
                y: clamp_y(sel.bottom() - height - margin),
                width: panel_w,
                height,
            };
            if let Some(hud) = avoid_hud {
                if intersects(inside, hud) {
                    inside.y = clamp_y(hud.y - height - (8.0 * scale).round() as i32);
                }
            }
            inside
        });

    let mut x = panel.x;
    let buttons = kinds
        .into_iter()
        .zip(widths)
        .map(|(button, bw)| {
            let rect = IntRect {
                x,
                y: panel.y,
                width: bw.min((panel.right() - x).max(1)),
                height: panel.height,
            };
            x += bw;
            (button, rect)
        })
        .collect();
    WindowActionBar { panel, buttons }
}

/// 窗口信息胶囊矩形（用于脏矩形边界计算与避让）。
#[allow(clippy::too_many_arguments)]
pub fn window_info_capsule_rect(
    metrics: ChromeMetrics,
    target: PhysicalRect,
    window: &WorkspaceWindow,
    overlap_stack: Option<(usize, usize)>,
    locked: bool,
    screen: (u32, u32),
    avoid_bar: Option<IntRect>,
    avoid_hud: Option<IntRect>,
) -> Option<IntRect> {
    window_info_capsule_layout(
        metrics,
        target,
        window,
        overlap_stack,
        locked,
        screen,
        avoid_bar,
        avoid_hud,
    )
    .map(|layout| layout.panel)
}

#[allow(clippy::too_many_arguments)]
fn window_info_capsule_layout(
    metrics: ChromeMetrics,
    target: PhysicalRect,
    window: &WorkspaceWindow,
    overlap_stack: Option<(usize, usize)>,
    locked: bool,
    screen: (u32, u32),
    avoid_bar: Option<IntRect>,
    avoid_hud: Option<IntRect>,
) -> Option<WindowInfoCapsuleLayout> {
    let scale = metrics.scale;
    let sw = screen.0 as i32;
    let sh = screen.1 as i32;
    if sw <= 0 || sh <= 0 {
        return None;
    }
    let font = metrics.badge_font;
    let pill_font = (11.5 * scale).round().max(10.0);
    let pad_x = (12.0 * scale).round() as i32;
    let pad_y = (6.0 * scale).round() as i32;
    let gap = (7.0 * scale).round() as i32;
    let dot_r = (3.5 * scale).round().max(3.0) as i32;
    let max_capsule_w = ((540.0 * scale).round() as i32)
        .min(sw - (24.0 * scale).round() as i32)
        .max(140.min(sw));

    let badge_text = if let Some((pos, total)) = overlap_stack {
        if total > 1 {
            Some(format!(
                "{pos}/{total} · {}",
                i18n::t("selection.window.stack_hint")
            ))
        } else {
            None
        }
    } else if locked {
        Some(i18n::t("selection.window.locked"))
    } else {
        None
    };

    let (rw, rh) = window.dimensions();
    let dims_str = format!("{rw} × {rh}");
    let sep_w = text::measure_ui_width("·", font)
        .unwrap_or(font * 0.45)
        .ceil() as i32;
    let dims_w = text::measure_ui_stable_width(&dims_str, font)
        .unwrap_or(font * 0.65 * dims_str.len() as f32)
        .ceil() as i32;
    let badge_pad_x = (8.0 * scale).round() as i32;
    let badge_w = badge_text.as_ref().map(|txt| {
        let tw = text::measure_ui_width(txt, pill_font)
            .unwrap_or(pill_font * 0.65 * txt.chars().count() as f32)
            .ceil() as i32;
        tw + badge_pad_x * 2
    });

    let fixed_left = pad_x + dot_r * 2 + gap;
    let fixed_right = pad_x + badge_w.map(|bw| gap + bw).unwrap_or(0);
    let dims_block = gap + sep_w + gap + dims_w;
    let primary_raw = window.primary_label();
    let secondary_raw = window.secondary_title();

    let avail_for_names = (max_capsule_w - fixed_left - fixed_right - dims_block).max(40);
    let app_max = if secondary_raw.is_some() {
        (avail_for_names as f32 * 0.45).max(56.0 * scale).min(avail_for_names as f32)
    } else {
        avail_for_names as f32
    };
    let app_label = text::truncate_with_ellipsis(primary_raw, font, app_max);
    let app_w = text::measure_ui_width(&app_label, font)
        .unwrap_or(font * 0.65 * app_label.chars().count() as f32)
        .ceil() as i32;

    let title_str = secondary_raw.and_then(|title| {
        let rem = avail_for_names - app_w - gap * 2 - sep_w;
        if rem > (24.0 * scale).round() as i32 {
            let truncated = text::truncate_with_ellipsis(title, font, rem as f32);
            (!truncated.is_empty()).then_some(truncated)
        } else {
            None
        }
    });
    let title_w = title_str
        .as_ref()
        .map(|s| {
            text::measure_ui_width(s, font)
                .unwrap_or(font * 0.65 * s.chars().count() as f32)
                .ceil() as i32
        })
        .unwrap_or(0);

    let include_dims = fixed_left
        + app_w
        + title_str.as_ref().map(|_| gap * 2 + sep_w + title_w).unwrap_or(0)
        + dims_block
        + fixed_right
        <= max_capsule_w + 4;

    let content_w = fixed_left
        + app_w
        + title_str.as_ref().map(|_| gap * 2 + sep_w + title_w).unwrap_or(0)
        + if include_dims { dims_block } else { 0 }
        + fixed_right;
    let width = content_w.min(sw.max(1));
    let height = (text::line_height(font).ceil() as i32 + pad_y * 2)
        .max((30.0 * scale).round() as i32)
        .min(sh.max(1));

    let sel = IntRect::from(target);
    let margin = (10.0 * scale).round() as i32;
    let inner_margin = (10.0 * scale).round() as i32;
    let base_x = sel.x.clamp(
        (8.0 * scale).round() as i32,
        (sw - width - (8.0 * scale).round() as i32).max(0),
    );
    let clear = |r: IntRect| {
        r.x >= 0
            && r.y >= 0
            && r.right() <= sw
            && r.bottom() <= sh
            && avoid_bar.is_none_or(|bar| !intersects(r, bar))
            && avoid_hud.is_none_or(|hud| !intersects(r, hud))
    };
    let above = IntRect {
        x: base_x,
        y: sel.y - height - margin,
        width,
        height,
    };
    let inside_top = IntRect {
        x: (sel.x + inner_margin).clamp(0, (sw - width).max(0)),
        y: (sel.y + inner_margin).clamp(0, (sh - height).max(0)),
        width,
        height,
    };
    let below = IntRect {
        x: base_x,
        y: sel.bottom() + margin,
        width,
        height,
    };
    let panel = if clear(above) {
        above
    } else if sel.height >= height + inner_margin * 2 && clear(inside_top) {
        inside_top
    } else if clear(below) {
        below
    } else {
        IntRect {
            x: base_x,
            y: inside_top.y.clamp(0, (sh - height).max(0)),
            width,
            height,
        }
    };

    let mut x = panel.x + pad_x;
    let dot_cx = x + dot_r;
    x += dot_r * 2 + gap;
    let app_x = x;
    x += app_w;
    let title_part = title_str.map(|t| {
        x += gap;
        let sep_x = x;
        x += sep_w + gap;
        let tx = x;
        x += title_w;
        (sep_x, tx, t)
    });
    let dims_part = if include_dims {
        x += gap;
        let sep_x = x;
        x += sep_w + gap;
        let dx = x;
        x += dims_w;
        Some((sep_x, dx, dims_str))
    } else {
        None
    };
    let badge_pill = match (badge_text, badge_w) {
        (Some(txt), Some(bw)) => {
            let pill_h = (height - (8.0 * scale).round() as i32).max(18);
            let pill_rect = IntRect {
                x: (x + gap).min((panel.right() - pad_x - bw).max(panel.x)),
                y: panel.center().1 - pill_h / 2,
                width: bw,
                height: pill_h,
            };
            Some((pill_rect, txt, pill_font))
        }
        _ => None,
    };

    Some(WindowInfoCapsuleLayout {
        panel,
        font,
        dot_cx,
        app_x,
        app_label,
        title_part,
        dims_part,
        badge_pill,
    })
}

/// 居中跨屏窗口速搜抽屉布局（最大宽 560pt，支持滚动与窄屏自适应）。
pub fn window_picker_layout(
    metrics: ChromeMetrics,
    screen: (u32, u32),
    total_filtered: usize,
    scroll: usize,
    shadow_enabled: bool,
    flags: FeatureFlags,
) -> WindowPickerLayout {
    let scale = metrics.scale;
    let sw = screen.0 as i32;
    let sh = screen.1 as i32;
    let margin_x = (24.0 * scale).round() as i32;
    let panel_w = ((560.0 * scale).round() as i32)
        .min((sw - margin_x * 2).max(240.min(sw)))
        .max(180.min(sw));
    let search_h = (52.0 * scale).round().max(42.0) as i32;
    let footer_h = (50.0 * scale).round().max(42.0) as i32;
    let row_h = (46.0 * scale).round().max(38.0) as i32;
    let list_pad = (8.0 * scale).round() as i32;
    let max_panel_h = (sh - (64.0 * scale).round() as i32).max(search_h + footer_h + row_h + list_pad * 2);
    let max_rows_by_screen = ((max_panel_h - search_h - footer_h - list_pad * 2) / row_h).clamp(1, 7) as usize;
    let visible_rows = if total_filtered == 0 {
        1
    } else {
        total_filtered.min(max_rows_by_screen)
    };
    let list_h = (visible_rows as i32 * row_h + list_pad * 2)
        .max((72.0 * scale).round() as i32);
    let anchor_list_h = (max_rows_by_screen as i32 * row_h + list_pad * 2)
        .max((72.0 * scale).round() as i32);
    let panel_h = (search_h + list_h + footer_h).min(sh.max(1));
    let anchor_panel_h = (search_h + anchor_list_h + footer_h).min(sh.max(1));
    let panel_x = ((sw - panel_w) / 2).clamp(0, (sw - panel_w).max(0));
    // 顶部按最大展开高度锚定，避免输入过滤导致搜索框与 IME 光标上下跳动。
    let panel_y = (((sh - anchor_panel_h) * 42) / 100).clamp(0, (sh - panel_h).max(0));
    let panel = IntRect {
        x: panel_x,
        y: panel_y,
        width: panel_w,
        height: panel_h,
    };
    let search_rect = IntRect {
        x: panel.x,
        y: panel.y,
        width: panel.width,
        height: search_h.min(panel.height),
    };
    let footer_rect = IntRect {
        x: panel.x,
        y: (panel.bottom() - footer_h).max(search_rect.bottom()),
        width: panel.width,
        height: (panel.bottom() - (panel.bottom() - footer_h).max(search_rect.bottom())).max(1),
    };
    let list_rect = IntRect {
        x: panel.x,
        y: search_rect.bottom(),
        width: panel.width,
        height: (footer_rect.y - search_rect.bottom()).max(0),
    };

    let close_w = (40.0 * scale).round() as i32;
    let close_h = (24.0 * scale).round() as i32;
    let close_rect = IntRect {
        x: search_rect.right() - close_w - (14.0 * scale).round() as i32,
        y: search_rect.center().1 - close_h / 2,
        width: close_w,
        height: close_h,
    };

    let row_pad_x = (10.0 * scale).round() as i32;
    let row_gap = (2.0 * scale).round() as i32;
    let max_scroll = total_filtered.saturating_sub(max_rows_by_screen);
    let start = scroll.min(max_scroll);
    let mut rows = Vec::new();
    for offset in 0..max_rows_by_screen {
        let idx = start + offset;
        if idx >= total_filtered {
            break;
        }
        let ry = list_rect.y + list_pad + offset as i32 * row_h;
        if ry + row_h > list_rect.bottom() + 2 {
            break;
        }
        rows.push((
            idx,
            IntRect {
                x: list_rect.x + row_pad_x,
                y: ry + row_gap,
                width: (list_rect.width - row_pad_x * 2).max(1),
                height: (row_h - row_gap * 2).max(1),
            },
        ));
    }

    // 底部操作按钮：左侧阴影开关，右侧 复制 / 保存 / 贴图 / 标注预览(主强调色)
    let btn_h = (32.0 * scale).round().max(26.0) as i32;
    let btn_y = footer_rect.center().1 - btn_h / 2;
    let footer_font = (12.5 * scale).round().max(10.5);
    let footer_icon = (15.0 * scale).round().max(13.0) as i32;
    let btn_pad = (10.0 * scale).round() as i32;
    let btn_gap = (6.0 * scale).round() as i32;
    let measure_btn = |action: WindowPickerAction| -> i32 {
        let label = picker_action_label(action, shadow_enabled);
        let tw = text::measure_ui_width(&label, footer_font)
            .unwrap_or(footer_font * 0.65 * label.chars().count() as f32)
            .ceil() as i32;
        footer_icon + (5.0 * scale).round() as i32 + tw + btn_pad * 2
    };

    let mut actions = Vec::with_capacity(5);
    let shadow_w = measure_btn(WindowPickerAction::ShadowToggle);
    let shadow_rect = IntRect {
        x: footer_rect.x + (12.0 * scale).round() as i32,
        y: btn_y,
        width: shadow_w.min(footer_rect.width / 3),
        height: btn_h,
    };
    actions.push((WindowPickerAction::ShadowToggle, shadow_rect));

    let mut right_actions = Vec::with_capacity(4);
    if flags.toolbar_copy {
        right_actions.push(WindowPickerAction::Copy);
    }
    if flags.toolbar_save {
        right_actions.push(WindowPickerAction::Save);
    }
    if flags.toolbar_pin && flags.pin_entry {
        right_actions.push(WindowPickerAction::Pin);
    }
    right_actions.push(WindowPickerAction::Preview);

    let right_widths: Vec<i32> = right_actions.iter().map(|&a| measure_btn(a)).collect();
    let total_right: i32 =
        right_widths.iter().sum::<i32>() + btn_gap * right_actions.len().saturating_sub(1) as i32;
    let avail_right = (footer_rect.right() - (12.0 * scale).round() as i32 - shadow_rect.right() - btn_gap).max(40);
    let compact_right = total_right > avail_right;
    let icon_btn_w = (34.0 * scale).round().max(28.0) as i32;
    let mut cursor_x = footer_rect.right() - (12.0 * scale).round() as i32;
    let mut placed_right = Vec::with_capacity(right_actions.len());
    for (&action, &full_w) in right_actions.iter().rev().zip(right_widths.iter().rev()) {
        let w = if compact_right && action != WindowPickerAction::Preview {
            icon_btn_w
        } else {
            full_w.min(avail_right)
        };
        cursor_x -= w;
        if cursor_x < shadow_rect.right() + btn_gap {
            break;
        }
        placed_right.push((
            action,
            IntRect {
                x: cursor_x,
                y: btn_y,
                width: w,
                height: btn_h,
            },
        ));
        cursor_x -= btn_gap;
    }
    placed_right.reverse();
    actions.extend(placed_right);

    WindowPickerLayout {
        panel,
        search_rect,
        list_rect,
        visible_rows: max_rows_by_screen,
        rows,
        footer_rect,
        actions,
        close_rect,
    }
}

/// 窗口速搜抽屉搜索框内文本光标左上角（物理像素），供三端壳定位中文 IME 候选框。
pub fn window_picker_caret(
    metrics: ChromeMetrics,
    screen: (u32, u32),
    query: &str,
    composition: &str,
) -> (i32, i32) {
    let scale = metrics.scale;
    let layout = window_picker_layout(
        metrics,
        screen,
        0,
        0,
        true,
        FeatureFlags::default(),
    );
    let search = layout.search_rect;
    let search_icon_sz = (18.0 * scale).round().max(14.0) as i32;
    let search_pad = (16.0 * scale).round() as i32;
    let search_font = (15.0 * scale).round().max(12.0);
    let input_x = search.x + search_pad + search_icon_sz + (10.0 * scale).round() as i32;
    let input_max_x = (layout.close_rect.x - (8.0 * scale).round() as i32).max(input_x);
    let combined = format!("{query}{composition}");
    let width = if combined.is_empty() {
        0.0
    } else {
        text::measure_ui_width(&combined, search_font)
            .unwrap_or(search_font * 0.65 * combined.chars().count() as f32)
    };
    let caret_x = (input_x + width.ceil() as i32).clamp(input_x, input_max_x);
    let (caret_top, _) = text::caret_span(search_font);
    let input_y = text::y_for_center(search.center().1 as f32, search_font);
    let caret_y = (input_y + caret_top).round() as i32;
    (caret_x, caret_y)
}

fn halo_for_palette(palette: Palette) -> [u8; 4] {
    if palette.is_dark {
        palette.bg.to_array()
    } else {
        palette.elevated.to_array()
    }
}

/// GTK 主题名含 dark,或 `gtk-application-prefer-dark` 为 true,才强制深色。
/// 该键为 0/false 只表示不强制深色,继续采用 `gnome_scheme`(读不到则为 `None`)。
#[cfg(any(test, target_os = "linux"))]
fn linux_scheme(
    gtk_theme_names_dark: bool,
    gtk_prefer_dark: Option<bool>,
    gnome_scheme: Option<bool>,
) -> Option<bool> {
    if gtk_theme_names_dark || gtk_prefer_dark == Some(true) {
        Some(true)
    } else {
        gnome_scheme
    }
}

/// 系统应用配色。读不到时返回 `None`,描边改用浅色强调色。
fn system_prefers_dark() -> Option<bool> {
    #[cfg(windows)]
    {
        windows_prefers_dark()
    }
    #[cfg(target_os = "macos")]
    {
        macos_prefers_dark()
    }
    #[cfg(target_os = "linux")]
    {
        linux_prefers_dark()
    }
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    {
        None
    }
}

#[cfg(windows)]
fn windows_prefers_dark() -> Option<bool> {
    use winreg::enums::HKEY_CURRENT_USER;
    use winreg::RegKey;
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let key = hkcu
        .open_subkey(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize")
        .ok()?;
    let light: u32 = key.get_value("AppsUseLightTheme").ok()?;
    Some(light == 0)
}

#[cfg(target_os = "macos")]
fn macos_prefers_dark() -> Option<bool> {
    use objc2::msg_send;
    use objc2::runtime::{AnyClass, AnyObject};
    use objc2_foundation::NSString;
    unsafe {
        let cls = AnyClass::get(c"NSUserDefaults")?;
        let defaults: *mut AnyObject = msg_send![cls, standardUserDefaults];
        if defaults.is_null() {
            return None;
        }
        let key = NSString::from_str("AppleInterfaceStyle");
        let value: *mut AnyObject = msg_send![defaults, stringForKey: &*key];
        if value.is_null() {
            return Some(false);
        }
        let dark = NSString::from_str("Dark");
        let is_dark: bool = msg_send![value, isEqualToString: &*dark];
        Some(is_dark)
    }
}

#[cfg(target_os = "linux")]
fn linux_prefers_dark() -> Option<bool> {
    let theme_dark = std::env::var_os("GTK_THEME").is_some_and(|theme| {
        theme
            .to_string_lossy()
            .to_ascii_lowercase()
            .contains("dark")
    });
    let prefer = gtk_application_prefer_dark();
    let gnome = if theme_dark || prefer == Some(true) {
        None
    } else {
        cached_gnome_color_scheme()
    };
    linux_scheme(theme_dark, prefer, gnome)
}

#[cfg(target_os = "linux")]
fn gtk_application_prefer_dark() -> Option<bool> {
    let config = match std::env::var_os("XDG_CONFIG_HOME") {
        Some(dir) => std::path::PathBuf::from(dir),
        None => std::path::PathBuf::from(std::env::var_os("HOME")?).join(".config"),
    };
    for rel in ["gtk-4.0/settings.ini", "gtk-3.0/settings.ini"] {
        let Ok(text) = std::fs::read_to_string(config.join(rel)) else {
            continue;
        };
        for line in text.lines() {
            let line = line.trim();
            let Some(rest) = line
                .strip_prefix("gtk-application-prefer-dark")
                .map(str::trim)
                .and_then(|s| s.strip_prefix('=').map(str::trim))
            else {
                continue;
            };
            return Some(rest == "1" || rest.eq_ignore_ascii_case("true"));
        }
    }
    None
}

#[cfg(target_os = "linux")]
fn cached_gnome_color_scheme() -> Option<bool> {
    use std::sync::Mutex;
    use std::time::{Duration, Instant};
    static CACHE: Mutex<Option<(Instant, Option<bool>)>> = Mutex::new(None);
    let mut guard = CACHE.lock().ok()?;
    if let Some((at, value)) = *guard {
        if at.elapsed() < Duration::from_millis(500) {
            return value;
        }
    }
    let value = gnome_color_scheme();
    *guard = Some((Instant::now(), value));
    value
}

#[cfg(target_os = "linux")]
fn gnome_color_scheme() -> Option<bool> {
    let output = std::process::Command::new("gsettings")
        .args(["get", "org.gnome.desktop.interface", "color-scheme"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    if text.contains("prefer-dark") {
        Some(true)
    } else if text.contains("prefer-light") || text.contains("default") {
        Some(false)
    } else {
        None
    }
}

fn put(rgba: &mut [u8], w: u32, h: u32, x: i32, y: i32, color: [u8; 4]) {
    if x < 0 || y < 0 || x >= w as i32 || y >= h as i32 {
        return;
    }
    let i = ((y as u32 * w + x as u32) * 4) as usize;
    if i + 3 < rgba.len() {
        rgba[i..i + 4].copy_from_slice(&color);
    }
}

/// alpha 叠加合成(图标字形等预乘覆盖度的位图经此落笔);`icons` 模块复用。
pub(super) fn blend(rgba: &mut [u8], w: u32, h: u32, x: i32, y: i32, color: [u8; 4]) {
    if x < 0 || y < 0 || x >= w as i32 || y >= h as i32 {
        return;
    }
    let i = ((y as u32 * w + x as u32) * 4) as usize;
    if i + 3 >= rgba.len() {
        return;
    }
    let a = f32::from(color[3]) / 255.0;
    if a <= 0.0 {
        return;
    }
    for c in 0..3 {
        let src = f32::from(color[c]);
        let dst = f32::from(rgba[i + c]);
        rgba[i + c] = (dst * (1.0 - a) + src * a).round() as u8;
    }
    rgba[i + 3] = 255;
}

/// 点 (px, py) 到圆角矩形外边界的有符号距离(内部为负,外部为正)。
fn round_rect_sdf_at(rect: IntRect, radius: f32, px: f32, py: f32) -> f32 {
    let hw = rect.width as f32 * 0.5;
    let hh = rect.height as f32 * 0.5;
    let r = radius.clamp(0.0, hw.min(hh));
    let cx = rect.x as f32 + hw;
    let cy = rect.y as f32 + hh;
    let qx = (px - cx).abs() - (hw - r);
    let qy = (py - cy).abs() - (hh - r);
    let outside = if qx > 0.0 && qy > 0.0 {
        qx.hypot(qy)
    } else {
        qx.max(0.0) + qy.max(0.0)
    };
    let inside = qx.max(qy).min(0.0);
    outside + inside - r
}

fn round_rect_offset_coverage(rect: IntRect, radius: f32, offset: f32, x: i32, y: i32) -> f32 {
    if rect.width <= 0 || rect.height <= 0 {
        return 0.0;
    }
    let d_center = round_rect_sdf_at(rect, radius, x as f32 + 0.5, y as f32 + 0.5) - offset;
    if d_center <= -0.75 {
        return 1.0;
    }
    if d_center >= 0.75 {
        return 0.0;
    }
    const SUB: i32 = 4;
    let inv = 1.0 / (SUB as f32);
    let mut hits = 0u32;
    for sy in 0..SUB {
        let py = y as f32 + (sy as f32 + 0.5) * inv;
        for sx in 0..SUB {
            let px = x as f32 + (sx as f32 + 0.5) * inv;
            if round_rect_sdf_at(rect, radius, px, py) <= offset {
                hits += 1;
            }
        }
    }
    hits as f32 / ((SUB * SUB) as f32)
}

fn round_rect_coverage(rect: IntRect, radius: f32, x: i32, y: i32) -> f32 {
    round_rect_offset_coverage(rect, radius, 0.0, x, y)
}

fn blend_cov(rgba: &mut [u8], w: u32, h: u32, x: i32, y: i32, color: [u8; 4], cov: f32) {
    let cov = cov.clamp(0.0, 1.0);
    if cov <= 0.0 || color[3] == 0 {
        return;
    }
    if cov >= 1.0 && color[3] == 255 {
        put(rgba, w, h, x, y, color);
        return;
    }
    let alpha = (f32::from(color[3]) * cov).round() as u8;
    if alpha > 0 {
        blend(rgba, w, h, x, y, [color[0], color[1], color[2], alpha]);
    }
}

/// 抗锯齿圆角矩形填充(accent 填充按钮底等)。
fn fill_round(rgba: &mut [u8], w: u32, h: u32, rect: IntRect, radius: i32, color: [u8; 4]) {
    fill_round_blend(rgba, w, h, rect, radius, color);
}

fn fill_round_blend(rgba: &mut [u8], w: u32, h: u32, rect: IntRect, radius: i32, color: [u8; 4]) {
    if rect.width <= 0 || rect.height <= 0 {
        return;
    }
    let r = (radius as f32)
        .min(rect.width as f32 * 0.5)
        .min(rect.height as f32 * 0.5)
        .max(0.0);
    for y in rect.y..rect.bottom() {
        for x in rect.x..rect.right() {
            let cov = round_rect_coverage(rect, r, x, y);
            blend_cov(rgba, w, h, x, y, color, cov);
        }
    }
}

fn stroke_round_blend(rgba: &mut [u8], w: u32, h: u32, rect: IntRect, radius: i32, color: [u8; 4]) {
    if rect.width <= 0 || rect.height <= 0 {
        return;
    }
    let r = (radius as f32)
        .min(rect.width as f32 * 0.5)
        .min(rect.height as f32 * 0.5)
        .max(0.0);
    for y in rect.y..rect.bottom() {
        for x in rect.x..rect.right() {
            let outer_cov = round_rect_coverage(rect, r, x, y);
            if outer_cov <= 0.0 {
                continue;
            }
            let inner_cov = round_rect_offset_coverage(rect, r, -1.0, x, y);
            let ring = (outer_cov - inner_cov).clamp(0.0, 1.0);
            if ring > 0.0 {
                blend_cov(rgba, w, h, x, y, color, ring);
            }
        }
    }
}

fn fill_circle(rgba: &mut [u8], w: u32, h: u32, cx: i32, cy: i32, radius: i32, color: [u8; 4]) {
    if radius < 0 {
        return;
    }
    let r = radius as f32;
    let reach = radius + 1;
    for dy in -reach..=reach {
        for dx in -reach..=reach {
            let dist = ((dx * dx + dy * dy) as f32).sqrt();
            let cov = (r + 0.5 - dist).clamp(0.0, 1.0);
            blend_cov(rgba, w, h, cx + dx, cy + dy, color, cov);
        }
    }
}

fn fill_rect(rgba: &mut [u8], w: u32, h: u32, rect: IntRect, color: [u8; 4]) {
    for y in rect.y..rect.bottom() {
        for x in rect.x..rect.right() {
            put(rgba, w, h, x, y, color);
        }
    }
}

/// 粗线:沿 (x0,y0)→(x1,y1) 步进填圆。
#[allow(clippy::too_many_arguments)]
fn draw_line(
    rgba: &mut [u8],
    w: u32,
    h: u32,
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
    radius: i32,
    color: [u8; 4],
) {
    let dx = x1 - x0;
    let dy = y1 - y0;
    let steps = dx.abs().max(dy.abs()).max(1);
    for i in 0..=steps {
        fill_circle(
            rgba,
            w,
            h,
            x0 + dx * i / steps,
            y0 + dy * i / steps,
            radius,
            color,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::annotate::{Annotation, Point};
    use crate::capture::buffer::{accept_buffer, crop_rgba, RawBuffer};
    use crate::capture::selection::ToolToggles;

    fn solid_frame(width: u32, height: u32, rgba: [u8; 4]) -> Frame {
        let mut bytes = Vec::with_capacity((width * height * 4) as usize);
        for _ in 0..width * height {
            bytes.extend_from_slice(&rgba);
        }
        accept_buffer(RawBuffer::ready(width, height, bytes)).unwrap()
    }

    fn near_chrome(pixel: [u8; 3]) -> bool {
        pixel
            .iter()
            .zip(CHROME_BG)
            .all(|(channel, surface)| (*channel as i16 - surface as i16).abs() <= 12)
    }

    /// 选区标注测试场景:未选中工具、光标在选区外。
    fn annotation_scene(selection: PhysicalRect, flags: FeatureFlags) -> Scene {
        Scene {
            selection: Some(selection),
            cursor: (300, 300),
            cursor_valid: true,
            flags,
            toolbar_visible: false,
            menu_open: false,
            menu_anchor: (0, 0),
            more_open: false,
            snap_highlight: None,
            snap_kind: None,
            menu_scroll: 0,
            color_format: ColorFormat::Hex,
        }
    }

    fn annotation_overlay<'a>(
        annotations: &'a [Annotation],
        draft: Option<&'a Annotation>,
        tool: Option<AnnotationTool>,
        revision: u64,
    ) -> AnnotationOverlay<'a> {
        static OPTIONS: std::sync::LazyLock<super::super::AnnotationOptions> =
            std::sync::LazyLock::new(super::super::AnnotationOptions::default);
        AnnotationOverlay {
            annotations,
            draft,
            tool,
            mode: None,
            text: None,
            revision,
            color: [225, 29, 72, 255],
            text_size: 22.0,
            text_input: true,
            options: &OPTIONS,
            magnifier_zoom: 2.0,
            spotlight_dim: 0.55,
            sticker_id: "",
            erase_color: None,
            ruler_active: false,
            ruler_line: None,
            eyedropper_active: false,
        }
    }

    #[test]
    #[ignore = "manual cached annotation benchmark; run with --ignored --nocapture"]
    fn benchmark_cached_annotation_present() {
        use std::hint::black_box;
        use std::time::Instant;

        for (width, height) in [(1920, 1080), (3840, 2160)] {
            let frame = solid_frame(width, height, [60, 80, 100, 255]);
            let composer = Composer::new(&frame).unwrap();
            let selection = PhysicalRect {
                x: 0,
                y: 0,
                width,
                height,
            };
            let annotations = [Annotation::Rect {
                x: 100.0,
                y: 100.0,
                width: 300.0,
                height: 200.0,
                color: "#e11d48".into(),
                stroke_width: Some(4.0),
                filled: false,
                dashed: false,
            }];
            let overlay = annotation_overlay(&annotations, None, None, 1);
            let mut output = frame.rgba.clone();
            composer.draw_annotations(&mut output, selection, &overlay);
            let expected = output.clone();
            let mut copied = std::time::Duration::ZERO;
            let mut borrowed = std::time::Duration::ZERO;
            // 交替测量旧的复制后呈现与新的借用呈现,两者输出须逐像素一致。
            for _ in 0..20 {
                let start = Instant::now();
                let region = black_box(composer.baked_region(selection, &overlay).to_vec());
                composer.blit_region(black_box(&mut output), selection, &region);
                copied += start.elapsed();
                let start = Instant::now();
                composer.draw_annotations(black_box(&mut output), selection, &overlay);
                borrowed += start.elapsed();
            }
            assert_eq!(output, expected);
            eprintln!("{width}x{height} cached annotation, 20 frames: copy={copied:?}, borrow={borrowed:?}; allocation avoided per frame={} bytes", frame.rgba.len());
        }
    }

    /// R7:悬停吸附高亮在无选区时绘制(边界描边 + 尺寸徽标),脏矩形合成
    /// 与整帧合成逐像素一致,高亮消失后能恢复暗幕。
    #[test]
    fn snap_highlight_draws_without_selection_and_dirty_compose_matches() {
        let composer = Composer::new(&solid_frame(320, 200, [30, 30, 30, 255])).unwrap();
        let highlight = PhysicalRect {
            x: 40,
            y: 30,
            width: 120,
            height: 90,
        };
        let idle = Scene {
            selection: None,
            cursor: (10, 10),
            cursor_valid: true,
            flags: no_magnifier_flags(),
            toolbar_visible: false,
            menu_open: false,
            menu_anchor: (0, 0),
            more_open: false,
            snap_highlight: None,
            snap_kind: None,
            menu_scroll: 0,
            color_format: ColorFormat::Hex,
        };
        let hovered = Scene {
            snap_highlight: Some(highlight),
            snap_kind: Some(SnapKind::Window),
            menu_scroll: 0,
            color_format: ColorFormat::Hex,
            ..idle
        };
        let overlay = annotation_overlay(&[], None, None, 0);
        let full_idle = composer.compose_with_overlay(&idle, &overlay);
        let full_hovered = composer.compose_with_overlay(&hovered, &overlay);
        // 高亮可见:矩形边界描边与尺寸徽标改变像素。
        assert_ne!(full_idle, full_hovered);

        // 脏矩形路径:无 → 高亮 → 无,结果必须与整帧合成一致。
        let mut buf = composer.dimmed.clone();
        let first = composer.compose_into_dirty(&idle, &overlay, &mut buf, None);
        assert_eq!(
            first,
            IntRect {
                x: 0,
                y: 0,
                width: 320,
                height: 200,
            }
        );
        assert_eq!(buf, full_idle);
        let _ = composer.compose_into_dirty(&hovered, &overlay, &mut buf, Some(&idle));
        assert_eq!(buf, full_hovered);
        let _ = composer.compose_into_dirty(&idle, &overlay, &mut buf, Some(&hovered));
        assert_eq!(buf, full_idle);
    }

    /// R21 核心一致性:合成器在选区内绘制已确认图元的结果,必须与最终
    /// 输出(`rasterize` 裁剪帧 + 平移图元)逐像素一致(所见即所得)。
    #[test]
    fn annotation_overlay_matches_rasterize_inside_selection() {
        let width = 200;
        let height = 160;
        let mut frame = solid_frame(width, height, [40, 80, 120, 255]);
        // 选区内加棋盘底图,确保遮盖/折线等工具改变像素可辨别。
        for y in 20..100u32 {
            for x in 20..120u32 {
                let i = ((y * width + x) * 4) as usize;
                let tone = if (x + y) % 2 == 0 { 200 } else { 60 };
                frame.rgba[i..i + 4].copy_from_slice(&[tone, tone / 2, 255 - tone, 255]);
            }
        }
        let composer = Composer::new(&frame).unwrap();
        let selection = PhysicalRect {
            x: 20,
            y: 20,
            width: 100,
            height: 80,
        };
        let annotations = vec![
            Annotation::Rect {
                x: 30.0,
                y: 30.0,
                width: 40.0,
                height: 30.0,
                color: "#e11d48".into(),
                stroke_width: None,
                filled: false,
                dashed: false,
            },
            Annotation::Ellipse {
                x: 40.0,
                y: 40.0,
                width: 30.0,
                height: 20.0,
                color: "#2563eb".into(),
                stroke_width: Some(3.0),
                filled: false,
                dashed: false,
            },
            Annotation::Mosaic {
                x: 60.0,
                y: 50.0,
                width: 30.0,
                height: 24.0,
                block: 12,
            },
            Annotation::Highlighter {
                points: vec![Point { x: 35.0, y: 80.0 }, Point { x: 95.0, y: 88.0 }],
                color: "#f59e0b".into(),
                stroke_width: None,
            },
        ];
        // 关闭即时标注:本测试只核对图元与 rasterize 的逐像素一致性。
        let flags = FeatureFlags {
            magnifier: false,
            inline_annotation: false,
            ..FeatureFlags::default()
        };
        let scene = annotation_scene(selection, flags);
        let overlay = annotation_overlay(&annotations, None, None, 1);
        let composed = composer.compose_with_overlay(&scene, &overlay);

        let cropped = crop_rgba(&frame, 20, 20, 100, 80).unwrap();
        let translated = crate::annotate::translated_all(&annotations, -20.0, -20.0);
        let expected = crate::annotate::rasterize(&cropped, &translated).unwrap();
        // 排除选区边框/手柄/徽标覆盖的 8px 边带后逐像素一致。
        for row in 8..72usize {
            for col in 8..92usize {
                let dst =
                    ((selection.y as usize + row) * width as usize + selection.x as usize + col)
                        * 4;
                let src = (row * 100 + col) * 4;
                assert_eq!(
                    &composed[dst..dst + 4],
                    &expected.rgba[src..src + 4],
                    "pixel ({col},{row})"
                );
            }
        }
        // 选区外仍为暗幕(未被标注污染)。
        let outside = (10 * width as usize + 10) * 4;
        assert_eq!(composed[outside], (40u16 * 52 / 100) as u8);
    }

    /// review P1 回归:标注层是选区**内容**,不得擦掉选区 chrome。
    /// 标注先画、描边/手柄/放大镜/菜单后画,任一已确认标注存在时 chrome
    /// 仍可见(且命中几何不变,不会出现"隐形但可点"的菜单)。
    #[test]
    fn annotation_layer_never_covers_selection_chrome() {
        let (w, h) = (800u32, 600u32);
        let frame = solid_frame(w, h, [30, 30, 30, 255]);
        let composer = Composer::new(&frame).unwrap();
        let selection = PhysicalRect {
            x: 40,
            y: 30,
            width: 720,
            height: 530,
        };
        // 图元放在选区下半部:避开顶部横条。
        let annotations = vec![Annotation::Rect {
            x: 100.0,
            y: 400.0,
            width: 200.0,
            height: 100.0,
            color: "#e11d48".into(),
            stroke_width: Some(4.0),
            filled: false,
            dashed: false,
        }];
        let read = |bytes: &[u8], x: i32, y: i32| {
            let i = ((y as u32 * w + x as u32) * 4) as usize;
            [bytes[i], bytes[i + 1], bytes[i + 2]]
        };
        let overlay = annotation_overlay(&annotations, None, None, 1);

        // 标注本身可见(非空断言):图元上边框在选区内落玫红像素。
        let flags = no_magnifier_flags();
        let composed = composer.compose_with_overlay(&annotation_scene(selection, flags), &overlay);
        assert_eq!(read(&composed, 200, 400), [225, 29, 72]);

        // 1) 描边与手柄:第一条标注产生后仍在最上层(避开 y=294 处的西侧中点手柄)。
        let stroke = composer.palette.accent.to_array();
        assert_eq!(read(&composed, 41, 200), [stroke[0], stroke[1], stroke[2]]);
        let (hx, hy) = handle_anchor(selection, HandleKind::SouthEast);
        assert_eq!(read(&composed, hx, hy), [255, 255, 255]);
        assert_eq!(
            read(&composed, hx + 4, hy),
            [ACCENT[0], ACCENT[1], ACCENT[2]]
        );

        // 2) 放大镜:光标在选区内(每次绘制标注时)面板与十字准星不被重贴擦除。
        let cursor = (400, 300);
        let scene = Scene {
            selection: Some(selection),
            cursor,
            cursor_valid: true,
            flags: FeatureFlags::default(),
            toolbar_visible: false,
            menu_open: false,
            menu_anchor: (0, 0),
            more_open: false,
            snap_highlight: None,
            snap_kind: None,
            menu_scroll: 0,
            color_format: ColorFormat::Hex,
        };
        let composed = composer.compose_with_overlay(&scene, &overlay);
        let panel = magnifier_rect(cursor, (w, h), 1.0);
        let layout = mag_layout(1.0);
        let px = panel.x + (panel.width - layout.edge) / 2;
        let origin_x = px + layout.half * layout.block;
        let origin_y = panel.y + layout.pad + layout.half * layout.block;
        assert_eq!(
            read(&composed, origin_x, origin_y),
            [ACCENT[0], ACCENT[1], ACCENT[2]],
            "magnifier center pixel outline must survive the annotation layer"
        );

        // 3) 右键菜单:面板像素不被擦除(菜单命中与绘制同源,不允许隐形可点)。
        let scene = Scene {
            selection: Some(selection),
            cursor,
            cursor_valid: true,
            flags,
            toolbar_visible: false,
            menu_open: true,
            menu_anchor: cursor,
            more_open: false,
            snap_highlight: None,
            snap_kind: None,
            menu_scroll: 0,
            color_format: ColorFormat::Hex,
        };
        let composed = composer.compose_with_overlay(&scene, &overlay);
        let items = current_menu_items(metrics_1(), Some(selection), (w, h), flags, true);
        let menu = menu_panel(metrics_1(), cursor, (w, h), &items);
        let probe = read(&composed, menu.x + 10, menu.y + 8);
        assert!(
            probe[0] > 200 && probe[1] > 200 && probe[2] > 200,
            "menu panel must stay visible over annotations, got {probe:?}"
        );
    }

    /// 草稿即使未达导出下限也要可见(拖动过程中的即时反馈)。
    #[test]
    fn annotation_draft_renders_below_export_minimum() {
        let frame = solid_frame(200, 160, [30, 30, 30, 255]);
        let composer = Composer::new(&frame).unwrap();
        let selection = PhysicalRect {
            x: 20,
            y: 20,
            width: 100,
            height: 80,
        };
        let flags = no_magnifier_flags();
        let scene = annotation_scene(selection, flags);
        let empty: Vec<Annotation> = Vec::new();
        let baseline =
            composer.compose_with_overlay(&scene, &annotation_overlay(&empty, None, None, 0));
        // 1×1 矩形低于 exportable 下限,但草稿路径不过滤,应可见。
        let draft = Annotation::Rect {
            x: 50.0,
            y: 50.0,
            width: 1.0,
            height: 1.0,
            color: "#e11d48".into(),
            stroke_width: None,
            filled: false,
            dashed: false,
        };
        let with_draft = composer
            .compose_with_overlay(&scene, &annotation_overlay(&empty, Some(&draft), None, 0));
        let count = baseline
            .chunks_exact(4)
            .zip(with_draft.chunks_exact(4))
            .filter(|(before, after)| before != after)
            .count();
        assert!(count > 0, "draft must be visible while dragging");
    }

    /// 统一横条:宽屏主行单行;关闭即时标注时为 标注/复制/保存/取消/更多;
    /// 复制是实心强调,当前工具只是浅底;「更多」展开动作面板。
    #[test]
    fn unified_toolbar_draws_main_row_and_more_panel() {
        let frame = solid_frame(800, 600, [30, 30, 30, 255]);
        let composer = Composer::new(&frame).unwrap();
        let selection = PhysicalRect {
            x: 40,
            y: 30,
            width: 420,
            height: 180,
        };
        let enabled = FeatureFlags {
            magnifier: false,
            ..FeatureFlags::default()
        };
        let disabled = FeatureFlags {
            magnifier: false,
            inline_annotation: false,
            ..FeatureFlags::default()
        };
        let empty: Vec<Annotation> = Vec::new();
        let overlay = |tool: Option<AnnotationTool>| annotation_overlay(&empty, None, tool, 0);
        let mode_scene = |selection: PhysicalRect, flags: FeatureFlags, more: bool| Scene {
            selection: Some(selection),
            cursor: (8, 8),
            cursor_valid: true,
            flags,
            toolbar_visible: true,
            menu_open: false,
            menu_anchor: (0, 0),
            more_open: more,
            snap_highlight: None,
            snap_kind: None,
            menu_scroll: 0,
            color_format: ColorFormat::Hex,
        };
        // 面板内深色图标像素计数(亮铬面板上的深墨图标)。
        let panel_ink = |bytes: &[u8], more: bool| {
            let toolbar = unified_toolbar(
                ChromeMetrics::for_scale(1.0),
                selection,
                (800, 600),
                enabled,
                true,
            )
            .expect("toolbar");
            let panel = toolbar.panel;
            let mut region = panel;
            if more {
                let items = more_panel_buttons(enabled);
                let more_panel = more_panel(
                    ChromeMetrics::for_scale(1.0),
                    None,
                    toolbar.buttons.last().unwrap().1,
                    Some(toolbar.panel),
                    (800, 600),
                    &items,
                );
                region = region.union(more_panel);
            }
            let mut n = 0usize;
            for y in region.y..region.bottom() {
                for x in region.x..region.right() {
                    let i = ((y as u32 * 800 + x as u32) * 4) as usize;
                    // 盒式过滤下采样后描边核心非精确墨色,按近色容差计数。
                    if bytes[i] <= CHROME_TEXT[0] + 14
                        && bytes[i + 1] <= CHROME_TEXT[1] + 14
                        && bytes[i + 2] <= CHROME_TEXT[2] + 14
                    {
                        n += 1;
                    }
                }
            }
            n
        };
        // 即时标注开启:单行横条(深色线标,不是一排青绿圆)。
        let with_tools =
            composer.compose_with_overlay(&mode_scene(selection, enabled, false), &overlay(None));
        assert!(
            panel_ink(&with_tools, false) > 40,
            "toolbar outline icons should be drawn"
        );
        // 面板高度恒为一行按钮。
        let toolbar = unified_toolbar(
            ChromeMetrics::for_scale(1.0),
            selection,
            (800, 600),
            enabled,
            true,
        )
        .expect("toolbar");
        assert_eq!(toolbar.panel.height, metrics_1().bar_button);
        assert!(toolbar
            .buttons
            .iter()
            .all(|(_, rect)| rect.height == metrics_1().bar_button));
        assert!(toolbar
            .buttons
            .windows(2)
            .all(|pair| pair[0].1.y == pair[1].1.y));
        // 展开「更多」:面板出现在「更多」按钮上方,图标像素增多。
        let expanded =
            composer.compose_with_overlay(&mode_scene(selection, enabled, true), &overlay(None));
        assert!(
            panel_ink(&expanded, true) > panel_ink(&with_tools, false),
            "expanded more panel must add visible buttons"
        );
        // 关闭 inlineAnnotation:主行为 标注/复制/保存/取消/更多。
        let light =
            composer.compose_with_overlay(&mode_scene(selection, disabled, false), &overlay(None));
        assert_eq!(
            toolbar_buttons(disabled, true),
            vec![
                SelectionAction::Annotate,
                SelectionAction::Pin,
                SelectionAction::Save,
                SelectionAction::QuickSave,
                SelectionAction::Copy,
                SelectionAction::Cancel,
            ]
        );
        assert!(
            panel_ink(&light, false) > 20,
            "annotate-form toolbar should draw icons"
        );
        // 复制是实心强调;其他动作和当前工具都不是实心主操作。
        let selected = composer.compose_with_overlay(
            &mode_scene(selection, enabled, false),
            &overlay(Some(AnnotationTool::Rect)),
        );
        let copy_rect = toolbar
            .buttons
            .iter()
            .find(|(action, _)| *action == SelectionAction::Copy)
            .map(|(_, rect)| *rect)
            .expect("copy button");
        let read = |bytes: &[u8], x: i32, y: i32| {
            let i = ((y as u32 * 800 + x as u32) * 4) as usize;
            [bytes[i], bytes[i + 1], bytes[i + 2]]
        };
        let fill_at = |rect: IntRect| (rect.center().0, rect.bottom() - 6);
        let accent = [ACCENT[0], ACCENT[1], ACCENT[2]];
        let (cx, cy) = fill_at(copy_rect);
        assert_eq!(
            read(&with_tools, cx, cy),
            accent,
            "copy button should be a solid accent fill"
        );
        for (action, rect) in &toolbar.buttons {
            if *action == SelectionAction::Copy {
                continue;
            }
            let (x, y) = fill_at(*rect);
            assert_ne!(
                read(&with_tools, x, y),
                accent,
                "{action:?} should not be a solid primary"
            );
            assert_ne!(
                read(&selected, x, y),
                accent,
                "selected {action:?} should not be a solid primary"
            );
        }
        let tool_rect = toolbar
            .buttons
            .iter()
            .find(|(action, _)| *action == SelectionAction::Tool(AnnotationTool::Rect))
            .map(|(_, rect)| *rect)
            .expect("rect tool");
        let (tx, ty) = fill_at(tool_rect);
        assert_ne!(
            read(&selected, tx, ty),
            read(&with_tools, tx, ty),
            "current tool keeps a light selected fill"
        );
    }

    /// 主行动作矩阵:高频标注组(`PRIMARY` + `Undo`)与核心输出组留在主行,
    /// 次级标注工具(`MORE`)、重做、删除与取字/二维码默认收纳至「更多」菜单,
    /// 大幅缩短默认横条宽度;关闭复制/保存与逐项工具开关均准确裁剪对应入口。
    #[test]
    fn unified_toolbar_button_matrix_follows_flags() {
        let on = FeatureFlags::default();
        assert_eq!(
            toolbar_buttons(on, true),
            vec![
                SelectionAction::Tool(AnnotationTool::Arrow),
                SelectionAction::Tool(AnnotationTool::Rect),
                SelectionAction::Tool(AnnotationTool::Ellipse),
                SelectionAction::Tool(AnnotationTool::Highlighter),
                SelectionAction::Tool(AnnotationTool::Mosaic),
                SelectionAction::Tool(AnnotationTool::Text),
                SelectionAction::Undo,
                SelectionAction::Pin,
                SelectionAction::Save,
                SelectionAction::QuickSave,
                SelectionAction::Copy,
                SelectionAction::Cancel,
            ]
        );
        // 平台无文本输入通道:主行不含文字工具,顺序不变。
        assert_eq!(
            toolbar_buttons(on, false),
            vec![
                SelectionAction::Tool(AnnotationTool::Arrow),
                SelectionAction::Tool(AnnotationTool::Rect),
                SelectionAction::Tool(AnnotationTool::Ellipse),
                SelectionAction::Tool(AnnotationTool::Highlighter),
                SelectionAction::Tool(AnnotationTool::Mosaic),
                SelectionAction::Undo,
                SelectionAction::Pin,
                SelectionAction::Save,
                SelectionAction::QuickSave,
                SelectionAction::Copy,
                SelectionAction::Cancel,
            ]
        );
        // 关闭复制/保存:主行与「更多」均无该项,其余顺序不变。
        let off = FeatureFlags {
            toolbar_copy: false,
            toolbar_save: false,
            toolbar_pin: false,
            ocr_entry: false,
            ..FeatureFlags::default()
        };
        assert_eq!(
            toolbar_buttons(off, true),
            vec![
                SelectionAction::Tool(AnnotationTool::Arrow),
                SelectionAction::Tool(AnnotationTool::Rect),
                SelectionAction::Tool(AnnotationTool::Ellipse),
                SelectionAction::Tool(AnnotationTool::Highlighter),
                SelectionAction::Tool(AnnotationTool::Mosaic),
                SelectionAction::Tool(AnnotationTool::Text),
                SelectionAction::Undo,
                SelectionAction::Cancel,
            ]
        );
        // 次级工具、重做、取字、二维码、删除默认收纳至菜单;直线/模糊走胶囊样式条。
        assert_eq!(
            more_panel_buttons(on),
            vec![
                SelectionAction::Tool(AnnotationTool::Number),
                SelectionAction::Tool(AnnotationTool::Spotlight),
                SelectionAction::Tool(AnnotationTool::Magnifier),
                SelectionAction::Tool(AnnotationTool::Bubble),
                SelectionAction::Tool(AnnotationTool::Sticker),
                SelectionAction::Tool(AnnotationTool::Erase),
                SelectionAction::Redo,
                SelectionAction::Ocr,
                SelectionAction::Qr,
                SelectionAction::Delete,
            ]
        );
        assert_eq!(
            more_panel_buttons(off),
            vec![
                SelectionAction::Tool(AnnotationTool::Number),
                SelectionAction::Tool(AnnotationTool::Spotlight),
                SelectionAction::Tool(AnnotationTool::Magnifier),
                SelectionAction::Tool(AnnotationTool::Bubble),
                SelectionAction::Tool(AnnotationTool::Sticker),
                SelectionAction::Tool(AnnotationTool::Erase),
                SelectionAction::Redo,
                SelectionAction::Qr,
                SelectionAction::Delete,
            ]
        );
        let inline_off = FeatureFlags {
            inline_annotation: false,
            ..FeatureFlags::default()
        };
        assert_eq!(
            more_panel_buttons(inline_off),
            vec![SelectionAction::Ocr, SelectionAction::Qr]
        );
        // 逐项开关关闭工具后主行与「更多」不再含该入口;关闭全部绘图工具后
        // 主行只剩 撤销/贴图/保存/复制/取消(重做/取字/二维码/删除在「更多」)。
        let rect_off = FeatureFlags {
            tools: ToolToggles {
                rect: false,
                arrow: false,
                number: false,
                ..ToolToggles::default()
            },
            ..FeatureFlags::default()
        };
        let buttons = toolbar_buttons(rect_off, true);
        assert!(!buttons.contains(&SelectionAction::Tool(AnnotationTool::Rect)));
        assert!(!buttons.contains(&SelectionAction::Tool(AnnotationTool::Arrow)));
        assert!(buttons.contains(&SelectionAction::Tool(AnnotationTool::Ellipse)));
        assert!(!more_panel_buttons(rect_off).contains(&SelectionAction::Tool(AnnotationTool::Number)));
        let no_draw = FeatureFlags {
            tools: ToolToggles {
                arrow: false,
                rect: false,
                ellipse: false,
                highlighter: false,
                mosaic: false,
                text: false,
                number: false,
                spotlight: false,
                magnifier: false,
                bubble: false,
                sticker: false,
                erase: false,
            },
            ..FeatureFlags::default()
        };
        assert_eq!(
            toolbar_buttons(no_draw, true),
            vec![
                SelectionAction::Undo,
                SelectionAction::Pin,
                SelectionAction::Save,
                SelectionAction::QuickSave,
                SelectionAction::Copy,
                SelectionAction::Cancel,
            ]
        );
        assert_eq!(
            more_panel_buttons(no_draw),
            vec![
                SelectionAction::Redo,
                SelectionAction::Ocr,
                SelectionAction::Qr,
                SelectionAction::Delete,
            ]
        );
        let arrow = style_chips(AnnotationTool::Arrow);
        assert!(arrow.iter().any(|chip| matches!(chip, StyleChip::Width(_))));
        assert!(arrow.iter().any(|chip| matches!(chip, StyleChip::Color(_))));
        assert!(!arrow
            .iter()
            .any(|chip| matches!(chip, StyleChip::TextSize(_))));
        assert!(arrow
            .iter()
            .any(|chip| matches!(chip, StyleChip::Mode(ToolMode::Line))));
        let text = style_chips(AnnotationTool::Text);
        assert!(text
            .iter()
            .any(|chip| matches!(chip, StyleChip::TextSize(_))));
        assert!(!text.iter().any(|chip| matches!(chip, StyleChip::Width(_))));
        assert!(style_chips(AnnotationTool::Number)
            .iter()
            .any(|chip| matches!(chip, StyleChip::NumberStep(_))));
        assert!(style_chips(AnnotationTool::Number)
            .iter()
            .any(|chip| matches!(chip, StyleChip::NumberValue)));
        let mag = style_chips(AnnotationTool::Magnifier);
        assert_eq!(
            mag.iter()
                .filter(|chip| matches!(chip, StyleChip::Color(_)))
                .count(),
            7,
            "magnifier style strip must expose 7 color presets"
        );
        assert!(mag.iter().any(|chip| matches!(chip, StyleChip::Zoom(_))));
        assert!(style_chips(AnnotationTool::Spotlight)
            .iter()
            .all(|chip| matches!(chip, StyleChip::Dim(_))));
        assert!(style_chips(AnnotationTool::Mosaic)
            .iter()
            .any(|chip| matches!(chip, StyleChip::Mode(ToolMode::Blur))));
    }

    /// 统一横条布局:下缘优先(水平居中)→ 上缘 → 侧面;恒为一行、在屏内、
    /// 不压选区;贴边小选区仍完整落在屏幕内。
    #[test]
    fn unified_toolbar_placement_prefers_below_then_above_then_side() {
        let metrics = metrics_1();
        // 下缘外侧居中优先。
        let selection = PhysicalRect {
            x: 100,
            y: 80,
            width: 300,
            height: 200,
        };
        let flags = FeatureFlags::default();
        let toolbar =
            unified_toolbar(metrics, selection, (1280, 800), flags, true).expect("toolbar");
        assert_eq!(toolbar.panel.height, metrics.bar_button, "必须为一行");
        assert_eq!(
            toolbar.panel.width,
            toolbar
                .buttons
                .iter()
                .map(|(_, rect)| rect.width)
                .sum::<i32>()
        );
        assert_eq!(
            toolbar.panel.y,
            selection.y as i32 + selection.height as i32 + BAR_MARGIN
        );
        let ideal = 100 + 150 - toolbar.panel.width / 2;
        let clamped = ideal.clamp(0, 1280 - toolbar.panel.width);
        assert_eq!(toolbar.panel.x, clamped, "横条在屏内尽量水平居中于选区");
        // 按钮不重叠、都在面板内。
        let mut cursor_x = toolbar.panel.x;
        for (_, rect) in &toolbar.buttons {
            assert!(rect.width >= metrics.bar_button);
            assert_eq!(rect.height, metrics.bar_button);
            assert_eq!(rect.y, toolbar.panel.y);
            assert_eq!(rect.x, cursor_x);
            cursor_x += rect.width;
            assert!(toolbar.panel.contains(rect.x, rect.y));
        }
        // 贴屏幕底:下缘放不下 → 上缘。
        let bottom = PhysicalRect {
            x: 100,
            y: 740,
            width: 300,
            height: 50,
        };
        let toolbar = unified_toolbar(metrics, bottom, (1280, 800), flags, true).expect("toolbar");
        assert_eq!(toolbar.panel.bottom(), bottom.y as i32 - BAR_MARGIN);
        // 上下都不行(选区几乎占满高度)→ 侧面,仍不压选区。
        let tall = PhysicalRect {
            x: 100,
            y: 20,
            width: 600,
            height: 760,
        };
        let toolbar = unified_toolbar(metrics, tall, (1280, 800), flags, true).expect("toolbar");
        assert!(
            toolbar.panel.right() <= tall.x as i32
                || toolbar.panel.x >= tall.x as i32 + tall.width as i32,
            "侧面放置不得压选区: {:?}",
            toolbar.panel
        );
        // 右下角贴边小选区:横条仍完整落在屏幕内。
        let corner = PhysicalRect {
            x: 1180,
            y: 740,
            width: 90,
            height: 50,
        };
        let placed =
            unified_toolbar(metrics, corner, (1280, 800), flags, true).expect("corner toolbar");
        assert!(placed.panel.x >= 0 && placed.panel.y >= 0);
        assert!(placed.panel.right() <= 1280 && placed.panel.bottom() <= 800);
        // 选区几乎占满屏幕:重叠最小兜底,横条仍可见可点。
        let full = PhysicalRect {
            x: 0,
            y: 0,
            width: 1280,
            height: 800,
        };
        let placed =
            unified_toolbar(metrics, full, (1280, 800), flags, true).expect("full toolbar");
        assert!(placed.panel.x >= 0 && placed.panel.right() <= 1280);
    }

    /// 放置语义:下缘强默认(人体工学,靠近拖选区结束位置的光标),选区在
    /// 屏幕中下部也保下缘;仅下缘放不下才翻上缘;竖直都不行时水平侧按
    /// 剩余空间大者优先。
    #[test]
    fn unified_toolbar_bottom_is_strong_default_and_flips_only_when_unfit() {
        let metrics = metrics_1();
        let flags = FeatureFlags::default();
        // 选区在屏幕下半部,但下缘仍放得下 → 保下缘(不翻到上方)。
        let lower = PhysicalRect {
            x: 200,
            y: 600,
            width: 300,
            height: 100,
        };
        let toolbar = unified_toolbar(metrics, lower, (1280, 800), flags, true).expect("toolbar");
        assert_eq!(
            toolbar.panel.y,
            lower.y as i32 + lower.height as i32 + BAR_MARGIN
        );
        // 选区贴上边缘:上缘外侧放不下 → 保下缘。
        let upper = PhysicalRect {
            x: 200,
            y: 6,
            width: 300,
            height: 100,
        };
        let toolbar = unified_toolbar(metrics, upper, (1280, 800), flags, true).expect("toolbar");
        assert_eq!(
            toolbar.panel.y,
            upper.y as i32 + upper.height as i32 + BAR_MARGIN
        );
        // 下缘外侧被屏幕底裁掉 → 翻上缘。
        let bottom = PhysicalRect {
            x: 200,
            y: 740,
            width: 300,
            height: 50,
        };
        let toolbar = unified_toolbar(metrics, bottom, (1280, 800), flags, true).expect("toolbar");
        assert_eq!(toolbar.panel.bottom(), bottom.y as i32 - BAR_MARGIN);
        // 竖直都不行 → 水平侧按剩余空间大者优先(右侧空间大)。
        let tall = PhysicalRect {
            x: 100,
            y: 20,
            width: 600,
            height: 760,
        };
        let toolbar = unified_toolbar(metrics, tall, (1280, 800), flags, true).expect("toolbar");
        assert!(
            toolbar.panel.x >= tall.x as i32 + tall.width as i32,
            "space-aware side pick prefers right: {:?}",
            toolbar.panel
        );
    }

    /// 单行宽于屏幕时按原按钮尺寸换行,每个按钮仍在屏内;宽屏保持单行。
    /// 录屏开关关闭时主行没有录屏入口。
    #[test]
    fn unified_toolbar_wraps_when_wider_than_the_screen() {
        let metrics = metrics_1();
        let flags = FeatureFlags::default();
        assert!(!flags.recording);
        let selection = PhysicalRect {
            x: 40,
            y: 40,
            width: 80,
            height: 60,
        };
        let screen = (180u32, 600u32);
        let toolbar = unified_toolbar(metrics, selection, screen, flags, true).expect("toolbar");
        let button = metrics.bar_button;
        assert!(
            toolbar_buttons(flags, true).len() > toolbar.buttons.len() || !toolbar.menu.is_empty(),
            "窄屏必须把放不下的项送进菜单"
        );
        assert!(!toolbar
            .buttons
            .iter()
            .any(|(action, _)| *action == SelectionAction::Recording));
        assert_eq!(toolbar.panel.height, button, "窄屏也不能换行或收成竖条");
        assert!(toolbar.panel.width <= screen.0 as i32);
        assert_eq!(
            toolbar.panel.y,
            selection.y as i32 + selection.height as i32 + metrics.bar_margin
        );
        let mut cursor = toolbar.panel.x;
        for (action, rect) in &toolbar.buttons {
            assert!(rect.width >= button, "{action:?}");
            assert_eq!(rect.height, button, "{action:?}");
            assert_eq!(rect.y, toolbar.panel.y, "{action:?}");
            assert_eq!(rect.x, cursor, "{action:?}");
            cursor += rect.width;
            assert!(rect.right() <= screen.0 as i32 && rect.bottom() <= screen.1 as i32);
        }
        let wide = unified_toolbar(metrics, selection, (2400, 800), flags, true).expect("wide");
        assert_eq!(wide.panel.height, button);
        assert!(wide.buttons.iter().all(|(_, rect)| rect.y == wide.panel.y));
    }

    /// 选区贴住上下边且屏幕又窄又矮时,最大列数会压进选区;改按侧面剩余宽度减列后放到侧面。
    #[test]
    fn unified_toolbar_narrows_columns_to_fit_beside_a_full_height_selection() {
        let metrics = metrics_1();
        let flags = FeatureFlags::default();
        let button = metrics.bar_button;
        let selection = PhysicalRect {
            x: 0,
            y: 0,
            width: 200,
            height: 520,
        };
        let screen = (640u32, 520u32);
        let toolbar = unified_toolbar(metrics, selection, screen, flags, true).expect("toolbar");
        assert_eq!(toolbar.panel.height, button, "侧面也必须是一行,不能是竖条");
        assert!(!toolbar.menu.is_empty(), "放不下的项进入菜单");
        let sel = IntRect::from(selection);
        assert!(!intersects(toolbar.panel, sel), "{:?}", toolbar.panel);
        assert!(toolbar.panel.x >= sel.right() || toolbar.panel.right() <= sel.x);
        assert!(toolbar.panel.right() <= screen.0 as i32);
        assert!(toolbar.panel.bottom() <= screen.1 as i32);
        for (action, rect) in &toolbar.buttons {
            assert!(rect.x >= 0 && rect.y >= 0, "{action:?}");
            assert!(rect.right() <= screen.0 as i32 && rect.bottom() <= screen.1 as i32);
            assert!(!intersects(*rect, sel), "{action:?}");
        }
    }

    /// 尺寸徽标选离光标更远、且整块仍在画面内的角;贴顶时改用放得下的远角。
    #[test]
    fn size_badge_prefers_the_corner_farthest_from_the_cursor() {
        let target = PhysicalRect {
            x: 80,
            y: 60,
            width: 200,
            height: 120,
        };
        let screen = (640u32, 400u32);
        let near_se = (270, 170);
        let badge = place_size_badge(target, near_se, screen, 70, 24, 6, None);
        assert_eq!(
            badge,
            IntRect {
                x: 80,
                y: 30,
                width: 70,
                height: 24,
            }
        );
        assert!(!badge.contains(near_se.0, near_se.1));
        let near_nw = (80, 60);
        let badge = place_size_badge(target, near_nw, screen, 70, 24, 6, None);
        assert_eq!(
            badge,
            IntRect {
                x: 210,
                y: 186,
                width: 70,
                height: 24,
            }
        );
        assert!(!badge.contains(near_nw.0, near_nw.1));
        let center = (180, 120);
        let badge = place_size_badge(target, center, screen, 70, 24, 6, None);
        assert_eq!(badge.x, 80);
        assert_eq!(badge.y, 30);
        let top = PhysicalRect {
            x: 80,
            y: 0,
            width: 200,
            height: 120,
        };
        let badge = place_size_badge(top, (80, 120), screen, 70, 24, 6, None);
        assert_eq!(badge.x, 210);
        assert_eq!(badge.y, 126);
        assert!(badge.y >= 0 && badge.bottom() <= screen.1 as i32);
    }

    /// 下沿徽标与横条相交时,在不压光标且仍在屏内的角里改选不与横条相交的最远角。
    /// 没有横条时仍落在最远角,吸附高亮走这条路径。
    #[test]
    fn size_badge_avoids_the_toolbar_before_the_farthest_corner() {
        let target = PhysicalRect {
            x: 80,
            y: 60,
            width: 200,
            height: 120,
        };
        let screen = (640u32, 400u32);
        let toolbar = IntRect {
            x: 70,
            y: 180,
            width: 220,
            height: 40,
        };
        let near_top = (180, 62);
        let badge = place_size_badge(target, near_top, screen, 70, 24, 6, Some(toolbar));
        assert_eq!(
            badge,
            IntRect {
                x: 80,
                y: 30,
                width: 70,
                height: 24,
            }
        );
        assert!(!intersects(badge, toolbar));
        assert!(!badge.contains(near_top.0, near_top.1));
        let near_nw = (80, 60);
        let badge = place_size_badge(target, near_nw, screen, 70, 24, 6, Some(toolbar));
        assert_eq!(
            badge,
            IntRect {
                x: 210,
                y: 30,
                width: 70,
                height: 24,
            }
        );
        assert!(!intersects(badge, toolbar));
        let uncovered = place_size_badge(target, near_nw, screen, 70, 24, 6, None);
        assert_eq!(
            uncovered,
            IntRect {
                x: 210,
                y: 186,
                width: 70,
                height: 24,
            }
        );
        assert!(intersects(uncovered, toolbar));
    }

    #[test]
    fn chrome_icons_paint_ink_inside_their_box() {
        let (w, h) = (48u32, 48u32);
        let ink = [255, 255, 255, 255];
        let rect = IntRect {
            x: 8,
            y: 8,
            width: 32,
            height: 32,
        };
        // 位图资产经 icons 模块渲染;CopyColor 是键盘动作、无资产,不落笔。
        let actions = [
            SelectionAction::Copy,
            SelectionAction::Save,
            SelectionAction::QuickSave,
            SelectionAction::Pin,
            SelectionAction::Annotate,
            SelectionAction::Ocr,
            SelectionAction::Qr,
            SelectionAction::Cancel,
            SelectionAction::Undo,
            SelectionAction::Redo,
            SelectionAction::Delete,
            SelectionAction::More,
            SelectionAction::Tool(AnnotationTool::Rect),
            SelectionAction::Tool(AnnotationTool::Ellipse),
            SelectionAction::Tool(AnnotationTool::Arrow),
            SelectionAction::Tool(AnnotationTool::Number),
            SelectionAction::Tool(AnnotationTool::Text),
            SelectionAction::Tool(AnnotationTool::Highlighter),
            SelectionAction::Tool(AnnotationTool::Mosaic),
            SelectionAction::Tool(AnnotationTool::Spotlight),
            SelectionAction::Tool(AnnotationTool::Magnifier),
            SelectionAction::Tool(AnnotationTool::Bubble),
            SelectionAction::Tool(AnnotationTool::Sticker),
            SelectionAction::Tool(AnnotationTool::Erase),
            SelectionAction::Mode(ToolMode::Line),
            SelectionAction::Mode(ToolMode::Pen),
            SelectionAction::Mode(ToolMode::Blur),
        ];
        for action in actions {
            let mut buf = vec![0u8; (w * h * 4) as usize];
            let (cx, cy) = rect.center();
            icons::draw(&mut buf, w, h, action, cx, cy, 16, ink);
            let painted = buf.chunks_exact(4).filter(|px| px[0] > 0).count();
            assert!(painted > 8, "{action:?} painted {painted} pixels");
        }
    }

    /// 文本编辑会话按标注色绘制字符并画出光标(无字体环境仅验证不 panic)。
    /// R1:长截图开关开启时工具条与右键菜单出现入口,关闭时不出现;
    /// 菜单位置在「标注」之后、取字之前。
    #[test]
    fn long_capture_entry_is_gated_by_the_feature_flag() {
        let enabled = FeatureFlags {
            long_capture: true,
            ..FeatureFlags::default()
        };
        let items = menu_items(enabled);
        assert!(items.contains(&SelectionAction::LongCapture));
        assert!(!toolbar_buttons(enabled, true).contains(&SelectionAction::LongCapture));
        let long = items
            .iter()
            .position(|action| *action == SelectionAction::LongCapture)
            .unwrap();
        let ocr = items
            .iter()
            .position(|action| *action == SelectionAction::Ocr)
            .unwrap();
        assert!(long < ocr);

        let disabled = FeatureFlags::default();
        assert!(!menu_items(disabled).contains(&SelectionAction::LongCapture));
        assert!(!toolbar_buttons(disabled, true).contains(&SelectionAction::LongCapture));
        assert_eq!(action_label(SelectionAction::LongCapture), "长截图");
    }

    /// R1:长截图没有位图资产,几何字形必须实际落笔。
    #[test]
    fn long_capture_icon_paints_ink() {
        let mut buf = vec![0u8; 48 * 48 * 4];
        icons::draw(
            &mut buf,
            48,
            48,
            SelectionAction::LongCapture,
            24,
            24,
            24,
            [255, 255, 255, 255],
        );
        let painted = buf.chunks_exact(4).filter(|px| px[3] > 0).count();
        assert!(painted > 20, "painted {painted}");
    }

    /// R3:录屏开关开启时工具条与右键菜单出现入口,关闭时不出现;
    /// 菜单位置在长截图之后、取字之前,文案为「录屏」。
    #[test]
    fn recording_entry_is_gated_by_the_feature_flag() {
        let enabled = FeatureFlags {
            long_capture: true,
            recording: true,
            ..FeatureFlags::default()
        };
        let items = menu_items(enabled);
        assert!(items.contains(&SelectionAction::Recording));
        assert!(!toolbar_buttons(enabled, true).contains(&SelectionAction::Recording));
        let long = items
            .iter()
            .position(|action| *action == SelectionAction::LongCapture)
            .unwrap();
        let recording = items
            .iter()
            .position(|action| *action == SelectionAction::Recording)
            .unwrap();
        let ocr = items
            .iter()
            .position(|action| *action == SelectionAction::Ocr)
            .unwrap();
        assert!(long < recording && recording < ocr);

        let disabled = FeatureFlags {
            long_capture: true,
            ..FeatureFlags::default()
        };
        assert!(!menu_items(disabled).contains(&SelectionAction::Recording));
        assert!(!toolbar_buttons(disabled, true).contains(&SelectionAction::Recording));
        assert_eq!(action_label(SelectionAction::Recording), "录屏");
    }

    /// 录屏 SVG 镜头内保留实心录制点。
    #[test]
    fn recording_icon_paints_ink() {
        let mut buf = vec![0u8; 48 * 48 * 4];
        icons::draw(
            &mut buf,
            48,
            48,
            SelectionAction::Recording,
            24,
            24,
            24,
            [255, 255, 255, 255],
        );
        let painted = buf.chunks_exact(4).filter(|px| px[3] > 0).count();
        assert!(painted > 20, "painted {painted}");
        let dot = (24 * 48 + 21) * 4;
        assert_eq!(buf[dot + 3], 255);
        let gap = (24 * 48 + 25) * 4;
        assert_eq!(buf[gap + 3], 0);
    }

    #[test]
    fn text_edit_overlay_renders_text_and_caret() {
        let frame = solid_frame(240, 160, [30, 30, 30, 255]);
        let composer = Composer::new(&frame).unwrap();
        let selection = PhysicalRect {
            x: 20,
            y: 20,
            width: 200,
            height: 120,
        };
        // 关闭工具条,避免覆盖文本编辑区(工具条绘制另有专项测试)。
        let flags = FeatureFlags {
            magnifier: false,
            inline_annotation: false,
            ..FeatureFlags::default()
        };
        let scene = annotation_scene(selection, flags);
        let empty: Vec<Annotation> = Vec::new();
        let mut overlay = annotation_overlay(&empty, None, Some(AnnotationTool::Text), 0);
        let edit = crate::capture::selection::TextEdit {
            x: 40,
            y: 50,
            text: "中文".into(),
            cursor: "中文".len(),
            preedit: String::new(),
        };
        overlay.text = Some(&edit);
        let composed = composer.compose_with_overlay(&scene, &overlay);
        if text::ui_font().is_none() {
            return; // 无字体环境:不落笔,仅保证不 panic。
        }
        // 文本覆盖处在暗底上出现标注色像素。
        let painted = composed
            .chunks_exact(4)
            .filter(|px| px[0] > 100 && px[1] < 90 && px[2] < 110)
            .count();
        assert!(painted > 0, "text overlay should draw in annotation color");
    }

    fn no_magnifier_flags() -> FeatureFlags {
        FeatureFlags {
            magnifier: false,
            ..FeatureFlags::default()
        }
    }

    /// 1.0 基准 metrics:既有固定几何断言按原值保留。
    fn metrics_1() -> ChromeMetrics {
        ChromeMetrics::for_scale(1.0)
    }

    #[test]
    fn selection_stroke_follows_the_editor_palette() {
        let selection = PhysicalRect {
            x: 10,
            y: 10,
            width: 60,
            height: 60,
        };
        for dark in [true, false] {
            for accent in Accent::ALL {
                let palette = Palette::new(accent, dark);
                let mut pixels = vec![0; 80 * 80 * 4];
                outline_selection(&mut pixels, 80, 80, selection, palette, 1.0);
                let i = (80 * 20 + 10) * 4;
                assert_eq!(pixels[i..i + 4], palette.accent.to_array());
                assert_eq!(pixels[i - 4..i], halo_for_palette(palette));
            }
        }
    }

    #[test]
    fn selection_outline_draws_contrasting_halo_outside_accent() {
        let frame = solid_frame(160, 120, [10, 200, 90, 255]);
        let composer = Composer::new(&frame).unwrap();
        let selection = PhysicalRect {
            x: 40,
            y: 30,
            width: 80,
            height: 50,
        };
        let scene = Scene {
            selection: Some(selection),
            cursor: (0, 0),
            cursor_valid: true,
            flags: no_magnifier_flags(),
            toolbar_visible: false,
            menu_open: false,
            menu_anchor: (0, 0),
            more_open: false,
            snap_highlight: None,
            snap_kind: None,
            menu_scroll: 0,
            color_format: ColorFormat::Hex,
        };
        let composed = composer.compose(&scene);
        let read = |x: i32, y: i32| {
            let i = ((y as u32 * 160 + x as u32) * 4) as usize;
            [
                composed[i],
                composed[i + 1],
                composed[i + 2],
                composed[i + 3],
            ]
        };
        let accent = composer.palette.accent.to_array();
        let halo = halo_for_palette(composer.palette);
        let dimmed = [5u8, 104, 46, 255];
        // 左边避开角点与中点手柄:选区外 2px 晕边,贴边 2px 强调色,再往外仍是暗幕。
        assert_eq!(read(38, 45), halo);
        assert_eq!(read(39, 45), halo);
        assert_eq!(read(40, 45), accent);
        assert_eq!(read(41, 45), accent);
        assert_eq!(read(37, 45), dimmed);
        assert_eq!(read(50, 45), [10, 200, 90, 255]);
    }

    #[test]
    fn gtk_prefer_dark_false_continues_to_color_scheme() {
        assert_eq!(linux_scheme(false, Some(false), Some(true)), Some(true));
        assert_eq!(linux_scheme(false, None, Some(true)), Some(true));
        assert_eq!(linux_scheme(false, Some(false), Some(false)), Some(false));
        assert_eq!(linux_scheme(false, None, None), None);
        assert_eq!(linux_scheme(false, Some(true), Some(false)), Some(true));
        assert_eq!(linux_scheme(true, Some(false), None), Some(true));
    }

    #[test]
    fn chrome_palette_uses_neutral_surface_and_shared_accent() {
        let palette = Palette::new(Accent::Cobalt, false);
        assert_eq!(palette.card.to_array(), CHROME_BG);
        assert_eq!(palette.ink.to_array(), CHROME_TEXT);
        assert_eq!(palette.accent.to_array(), ACCENT);
        assert_eq!(palette.on_accent.to_array(), [255; 4]);
        // 压暗系数保持 52%。
        assert_eq!(DIM_KEEP, 52);
    }

    #[test]
    fn handle_hit_prefers_corners_and_rejects_interior() {
        let rect = PhysicalRect {
            x: 100,
            y: 100,
            width: 120,
            height: 80,
        };
        assert_eq!(
            handle_hit(metrics_1(), rect, 100, 100),
            Some(HandleKind::NorthWest)
        );
        assert_eq!(
            handle_hit(metrics_1(), rect, 219, 100),
            Some(HandleKind::NorthEast)
        );
        assert_eq!(
            handle_hit(metrics_1(), rect, 219, 179),
            Some(HandleKind::SouthEast)
        );
        assert_eq!(
            handle_hit(metrics_1(), rect, 100, 179),
            Some(HandleKind::SouthWest)
        );
        // 命中半径(9px)内仍算命中。
        assert_eq!(
            handle_hit(metrics_1(), rect, 106, 100),
            Some(HandleKind::NorthWest)
        );
        assert_eq!(
            handle_hit(metrics_1(), rect, 109, 100),
            Some(HandleKind::NorthWest)
        );
        assert_eq!(
            handle_hit(metrics_1(), rect, 159, 100),
            Some(HandleKind::North)
        );
        assert_eq!(
            handle_hit(metrics_1(), rect, 219, 139),
            Some(HandleKind::East)
        );
        // 半径外与选区内部不命中。
        assert_eq!(handle_hit(metrics_1(), rect, 110, 100), None);
        assert_eq!(handle_hit(metrics_1(), rect, 160, 140), None);
        assert_eq!(handle_hit(metrics_1(), rect, 300, 300), None);
    }

    #[test]
    fn edge_hit_bands_straddle_border_lines() {
        let rect = PhysicalRect {
            x: 100,
            y: 100,
            width: 120,
            height: 80,
        };
        // 四边 ±6px 命中(边线内外两侧)。
        assert_eq!(edge_hit(metrics_1(), rect, 160, 100), Some(EdgeKind::North));
        assert_eq!(edge_hit(metrics_1(), rect, 160, 94), Some(EdgeKind::North));
        assert_eq!(edge_hit(metrics_1(), rect, 160, 106), Some(EdgeKind::North));
        assert_eq!(edge_hit(metrics_1(), rect, 160, 179), Some(EdgeKind::South));
        assert_eq!(edge_hit(metrics_1(), rect, 100, 140), Some(EdgeKind::West));
        assert_eq!(edge_hit(metrics_1(), rect, 219, 140), Some(EdgeKind::East));
        assert_eq!(edge_hit(metrics_1(), rect, 225, 140), Some(EdgeKind::East));
        // 带外不命中。
        assert_eq!(edge_hit(metrics_1(), rect, 160, 93), None);
        assert_eq!(edge_hit(metrics_1(), rect, 160, 140), None);
        assert_eq!(edge_hit(metrics_1(), rect, 300, 300), None);
    }

    #[test]
    fn size_and_coordinate_readout_texts() {
        let rect = PhysicalRect {
            x: 10,
            y: 20,
            width: 123,
            height: 45,
        };
        // 徽标内容:宽 × 高 + 坐标。
        assert_eq!(size_readout(rect), "123 × 45 · 10, 20");
        assert_eq!(coordinate_readout(10, 20), "10, 20");
    }

    #[test]
    fn rgb_and_hex_readouts() {
        let pixel = [0x2D, 0xD4, 0xBF, 255];
        assert_eq!(rgb_readout(pixel), "R 45 G 212 B 191");
        assert_eq!(hex_readout(pixel), "#2DD4BF");
        assert_eq!(magnifier_readout_line((32, 32), pixel), "#2DD4BF");
    }

    #[test]
    fn sampling_reads_true_physical_pixels_and_clamps() {
        let width = 8;
        let height = 8;
        let mut bytes = Vec::with_capacity((width * height * 4) as usize);
        for i in 0..width * height {
            bytes.extend_from_slice(&[(i % 256) as u8, 7, 9, 255]);
        }
        let frame = accept_buffer(RawBuffer::ready(width, height, bytes)).unwrap();
        assert_eq!(sample_pixel(&frame, 3, 4), [(4 * 8 + 3) as u8, 7, 9, 255]);
        // 越界钳制到边缘像素。
        assert_eq!(sample_pixel(&frame, -5, -2), sample_pixel(&frame, 0, 0));
        assert_eq!(sample_pixel(&frame, 99, 99), sample_pixel(&frame, 7, 7));
    }

    #[test]
    fn magnifier_samples_pixel_grid_at_5x_within_panel_cap() {
        // 像素级放大:源窗口 21px 直径,放大块与取色卡整体随 1.0–4.0 DPI 等比缩放并受上限约束。
        for scale in [0.5_f32, 1.0, 1.5, 2.0, 3.0, 4.0] {
            let clamped = scale.clamp(1.0, 4.0);
            let layout = mag_layout(scale);
            assert_eq!(layout.half * 2 + 1, 21, "scale {scale}: 源采样窗口直径");
            assert_eq!(
                layout.block,
                ((MAG_ZOOM as f32) * clamped).round().max(MAG_ZOOM as f32) as i32,
                "scale {scale}: 放大块边长"
            );
            assert_eq!(layout.edge, 21 * layout.block, "scale {scale}: 放大区边长");
            assert!(layout.hex_row_w + 2 * layout.pad <= layout.panel_max);
            assert!(layout.hint_w + 2 * layout.pad <= layout.panel_max);
            let text = text::measure_ui_stable_width("#D6BDD0", layout.font).unwrap_or_default();
            assert!(layout.swatch + layout.swatch_gap + text.ceil() as i32 <= layout.hex_row_w);
            let panel = magnifier_rect((100, 100), (3840, 2160), scale);
            assert!(
                panel.width <= layout.panel_max,
                "scale {scale}: panel width {} exceeds {}",
                panel.width,
                layout.panel_max
            );
        }
        // 高 DPI 下取色卡尺寸单调放大,保证视觉体量与文字锐利一致。
        let p1 = magnifier_rect((100, 100), (3840, 2160), 1.0);
        let p2 = magnifier_rect((100, 100), (3840, 2160), 2.0);
        let p4 = magnifier_rect((100, 100), (3840, 2160), 4.0);
        assert!(p1.width < p2.width && p2.width < p4.width);
        assert!(p1.height < p2.height && p2.height < p4.height);
    }

    #[test]
    fn magnifier_panel_zooms_source_pixels_with_true_colors() {
        let mut frame = solid_frame(400, 300, [200, 100, 50, 255]);
        let center = ((150 * 400 + 200) * 4) as usize;
        frame.rgba[center..center + 4].copy_from_slice(&[1, 2, 3, 255]);
        let composer = Composer::new(&frame).unwrap();
        let scene = Scene {
            selection: None,
            cursor: (200, 150),
            cursor_valid: true,
            flags: FeatureFlags::default(),
            toolbar_visible: false,
            menu_open: false,
            menu_anchor: (0, 0),
            more_open: false,
            snap_highlight: None,
            snap_kind: None,
            menu_scroll: 0,
            color_format: ColorFormat::Hex,
        };
        let composed = composer.compose(&scene);
        let panel = magnifier_rect((200, 150), (400, 300), 1.0);
        assert!(panel.width > 0 && panel.height > 0);
        let layout = mag_layout(1.0);
        let px = panel.x + (panel.width - layout.edge) / 2;
        let py = panel.y + layout.pad;
        let read = |x: i32, y: i32| {
            let i = ((y as u32 * 400 + x as u32) * 4) as usize;
            [
                composed[i],
                composed[i + 1],
                composed[i + 2],
                composed[i + 3],
            ]
        };
        // 圆角放大视窗内部(避开圆角与准星线):原始纯色,不是压暗后的 (104,52,26)。
        assert_eq!(
            read(px + layout.viewport_radius + 2, py + 3),
            [200, 100, 50, 255]
        );
        // 圆角外角点应与卡片表面抗锯齿融合,不再是硬直角原色。
        assert_ne!(read(px, py), [200, 100, 50, 255]);
        // 中心块内部是光标源像素;框在块的外缘,不切开像素。
        let origin_x = px + layout.half * layout.block;
        let origin_y = py + layout.half * layout.block;
        assert_eq!(read(origin_x + 1, origin_y + 1), [1, 2, 3, 255]);
        assert_eq!(
            read(origin_x, origin_y),
            [ACCENT[0], ACCENT[1], ACCENT[2], 255]
        );
    }

    #[test]
    fn magnifier_scales_with_frame_scale_and_stays_capped() {
        let mut frame = solid_frame(600, 400, [90, 160, 220, 255]);
        frame.scale = 1.5;
        let composer = Composer::new(&frame).unwrap();
        let scene = Scene {
            selection: None,
            cursor: (300, 200),
            cursor_valid: true,
            flags: FeatureFlags::default(),
            toolbar_visible: false,
            menu_open: false,
            menu_anchor: (0, 0),
            more_open: false,
            snap_highlight: None,
            snap_kind: None,
            menu_scroll: 0,
            color_format: ColorFormat::Hex,
        };
        let composed = composer.compose(&scene);
        let panel = magnifier_rect((300, 200), (600, 400), 1.5);
        let layout = mag_layout(1.5);
        assert_eq!(layout.block, 8);
        assert_eq!(layout.edge, 168);
        assert!(panel.width <= layout.panel_max);
        let px = panel.x + (panel.width - layout.edge) / 2;
        let py = panel.y + layout.pad;
        let read = |x: i32, y: i32| {
            let i = ((y as u32 * 600 + x as u32) * 4) as usize;
            [composed[i], composed[i + 1], composed[i + 2]]
        };
        // 150% 下放大区内部仍是原始帧真实色彩(90,160,220),不是压暗值。
        assert_eq!(read(px + layout.viewport_radius + 2, py + 4), [90, 160, 220]);
    }

    #[test]
    fn dirty_compose_matches_full_compose_and_cursor_follow_stays_local() {
        let frame = solid_frame(640, 400, [80, 120, 40, 255]);
        let composer = Composer::new(&frame).unwrap();
        let overlay = annotation_overlay(&[], None, None, 0);
        let selection = PhysicalRect {
            x: 80,
            y: 60,
            width: 200,
            height: 120,
        };
        let selected = Scene {
            selection: Some(selection),
            cursor: (40, 40),
            cursor_valid: true,
            flags: FeatureFlags::default(),
            toolbar_visible: true,
            menu_open: false,
            menu_anchor: (0, 0),
            more_open: false,
            snap_highlight: None,
            snap_kind: None,
            menu_scroll: 0,
            color_format: ColorFormat::Hex,
        };
        let full_selected = composer.compose_with_overlay(&selected, &overlay);
        let mut dirty_buf = composer.dimmed.clone();
        let first = composer.compose_into_dirty(&selected, &overlay, &mut dirty_buf, None);
        assert_eq!(
            first,
            IntRect {
                x: 0,
                y: 0,
                width: 640,
                height: 400
            }
        );
        assert_eq!(dirty_buf, full_selected);

        let idle_a = Scene {
            selection: None,
            cursor: (80, 80),
            cursor_valid: true,
            flags: FeatureFlags::default(),
            toolbar_visible: false,
            menu_open: false,
            menu_anchor: (0, 0),
            more_open: false,
            snap_highlight: None,
            snap_kind: None,
            menu_scroll: 0,
            color_format: ColorFormat::Hex,
        };
        let idle_b = Scene {
            cursor: (100, 90),
            cursor_valid: true,
            ..idle_a
        };
        let full_idle_a = composer.compose_with_overlay(&idle_a, &overlay);
        dirty_buf.copy_from_slice(&full_idle_a);
        let full_idle_b = composer.compose_with_overlay(&idle_b, &overlay);
        let rect = composer.compose_into_dirty(&idle_b, &overlay, &mut dirty_buf, Some(&idle_a));
        assert!(
            rect.width * rect.height < 640 * 400 / 4,
            "idle cursor-only dirty {rect:?}"
        );
        let pixel = |buf: &[u8], x: i32, y: i32| {
            let i = ((y as u32 * 640 + x as u32) * 4) as usize;
            [buf[i], buf[i + 1], buf[i + 2], buf[i + 3]]
        };
        for y in 0..400 {
            for x in 0..640 {
                if rect.contains(x, y) {
                    assert_eq!(
                        pixel(&dirty_buf, x, y),
                        pixel(&full_idle_b, x, y),
                        "inside dirty {x},{y}"
                    );
                } else {
                    assert_eq!(
                        pixel(&dirty_buf, x, y),
                        pixel(&full_idle_a, x, y),
                        "outside dirty {x},{y}"
                    );
                }
            }
        }
    }

    #[test]
    fn dirty_cursor_follow_keeps_baked_annotations() {
        let frame = solid_frame(400, 300, [40, 80, 120, 255]);
        let composer = Composer::new(&frame).unwrap();
        let selection = PhysicalRect {
            x: 40,
            y: 40,
            width: 160,
            height: 120,
        };
        let annotations = vec![Annotation::Rect {
            x: 60.0,
            y: 60.0,
            width: 80.0,
            height: 50.0,
            color: "#e11d48".into(),
            stroke_width: Some(4.0),
            filled: false,
            dashed: false,
        }];
        let overlay = annotation_overlay(&annotations, None, None, 1);
        let flags = no_magnifier_flags();
        let scene_a = Scene {
            selection: Some(selection),
            cursor: (300, 40),
            cursor_valid: true,
            flags,
            toolbar_visible: true,
            menu_open: false,
            menu_anchor: (0, 0),
            more_open: false,
            snap_highlight: None,
            snap_kind: None,
            menu_scroll: 0,
            color_format: ColorFormat::Hex,
        };
        let scene_b = Scene {
            cursor: (320, 50),
            cursor_valid: true,
            ..scene_a
        };
        let full_a = composer.compose_with_overlay(&scene_a, &overlay);
        let mut dirty_buf = composer.dimmed.clone();
        let _ = composer.compose_into_dirty(&scene_a, &overlay, &mut dirty_buf, None);
        let _ = composer.compose_into_dirty(&scene_b, &overlay, &mut dirty_buf, Some(&scene_a));
        let full_b = composer.compose_with_overlay(&scene_b, &overlay);
        let find_stroke = |buf: &[u8]| {
            for y in 60u32..110 {
                for x in 60u32..140 {
                    let i = ((y * 400 + x) * 4) as usize;
                    if buf[i] == 225 && buf[i + 1] == 29 && buf[i + 2] == 72 {
                        return Some(i);
                    }
                }
            }
            None
        };
        let i = find_stroke(&full_a).expect("rect stroke visible in full compose");
        assert_eq!(
            &dirty_buf[i..i + 3],
            &[225, 29, 72],
            "baked rect vanished after cursor follow"
        );
        assert_eq!(&dirty_buf[i..i + 3], &full_b[i..i + 3]);
    }

    #[test]
    fn magnifier_flag_disables_panel() {
        let frame = solid_frame(400, 300, [200, 100, 50, 255]);
        let composer = Composer::new(&frame).unwrap();
        let cursor = (200, 150);
        let scene = |flags| Scene {
            selection: None,
            cursor,
            cursor_valid: true,
            flags,
            toolbar_visible: false,
            menu_open: false,
            menu_anchor: (0, 0),
            more_open: false,
            snap_highlight: None,
            snap_kind: None,
            menu_scroll: 0,
            color_format: ColorFormat::Hex,
        };
        let panel = magnifier_rect(cursor, (400, 300), 1.0);
        let layout = mag_layout(1.0);
        let px = panel.x + (panel.width - layout.edge) / 2;
        let py = panel.y + layout.pad;
        let read = |buf: &[u8], x: i32, y: i32| {
            let i = ((y as u32 * 400 + x as u32) * 4) as usize;
            [buf[i], buf[i + 1], buf[i + 2]]
        };
        let on = composer.compose(&scene(FeatureFlags::default()));
        assert_eq!(
            read(&on, px + layout.viewport_radius + 2, py + 3),
            [200, 100, 50]
        );
        let off = composer.compose(&scene(no_magnifier_flags()));
        // 关闭后该处是压暗原像素,不再画放大镜面板。
        assert_eq!(
            read(&off, px + layout.viewport_radius + 2, py + 3),
            [104, 52, 26]
        );
    }

    fn chrome_count(buf: &[u8]) -> usize {
        buf.chunks_exact(4)
            .filter(|px| near_chrome([px[0], px[1], px[2]]))
            .count()
    }

    /// 未知光标不画放大镜/读数/高亮徽标。录屏与长截图走同一合成器,
    /// 首帧同样不能在左上角留下放大镜。
    #[test]
    fn invalid_cursor_hides_magnifier_readout_and_badges() {
        let frame = solid_frame(400, 300, [200, 100, 50, 255]);
        let composer = Composer::new(&frame).unwrap();
        let dimmed = [104u8, 52, 26];
        let panel = magnifier_rect((0, 0), (400, 300), 1.0);
        let layout = mag_layout(1.0);
        let px = panel.x + (panel.width - layout.edge) / 2;
        let py = panel.y + layout.pad;
        let read = |buf: &[u8], x: i32, y: i32| {
            let i = ((y as u32 * 400 + x as u32) * 4) as usize;
            [buf[i], buf[i + 1], buf[i + 2]]
        };
        let base = |flags: FeatureFlags, cursor: (i32, i32), valid: bool| Scene {
            selection: None,
            cursor,
            cursor_valid: valid,
            flags,
            toolbar_visible: false,
            menu_open: false,
            menu_anchor: (0, 0),
            more_open: false,
            snap_highlight: None,
            snap_kind: None,
            menu_scroll: 0,
            color_format: ColorFormat::Hex,
        };
        for flags in [
            FeatureFlags::default(),
            FeatureFlags {
                long_capture: true,
                ..FeatureFlags::default()
            },
            FeatureFlags {
                recording: true,
                recording_entry: true,
                record_fps: 30,
                ..FeatureFlags::default()
            },
        ] {
            let composed = composer.compose(&base(flags, (0, 0), false));
            assert_eq!(read(&composed, px, py), dimmed, "{flags:?}");
            assert_eq!(
                read(
                    &composed,
                    panel.x + panel.width / 2,
                    panel.y + panel.height / 2
                ),
                dimmed,
                "{flags:?}"
            );
        }

        let seeded = composer.compose(&base(FeatureFlags::default(), (200, 150), true));
        let seeded_panel = magnifier_rect((200, 150), (400, 300), 1.0);
        let sx = seeded_panel.x + (seeded_panel.width - layout.edge) / 2;
        let sy = seeded_panel.y + layout.pad;
        assert_eq!(
            read(&seeded, sx + layout.viewport_radius + 2, sy + 3),
            [200, 100, 50]
        );

        let selection = PhysicalRect {
            x: 40,
            y: 80,
            width: 100,
            height: 50,
        };
        let invalid_badge = Scene {
            selection: Some(selection),
            cursor: (0, 0),
            cursor_valid: false,
            flags: no_magnifier_flags(),
            toolbar_visible: false,
            menu_open: false,
            menu_anchor: (0, 0),
            more_open: false,
            snap_highlight: None,
            snap_kind: None,
            menu_scroll: 0,
            color_format: ColorFormat::Hex,
        };
        let valid_badge = Scene {
            cursor: (300, 190),
            cursor_valid: true,
            ..invalid_badge
        };
        let hidden = composer.compose(&invalid_badge);
        let shown = composer.compose(&valid_badge);
        let badge_y = 80 - (text::line_height(BADGE_FONT).ceil() as i32) - BADGE_PAD_Y * 2
            + BADGE_PAD_Y
            - BADGE_MARGIN;
        assert_eq!(read(&hidden, 60, badge_y), dimmed);
        assert!(
            near_chrome(read(&shown, 60, badge_y)),
            "valid cursor should keep the size readout, got {:?}",
            read(&shown, 60, badge_y)
        );
        assert!(chrome_count(&shown) > chrome_count(&hidden) + 20);

        let highlight = PhysicalRect {
            x: 80,
            y: 70,
            width: 120,
            height: 80,
        };
        let snap_hidden = Scene {
            selection: None,
            snap_highlight: Some(highlight),
            ..invalid_badge
        };
        let snap_shown = Scene {
            cursor: (300, 250),
            cursor_valid: true,
            ..snap_hidden
        };
        let snap_off = composer.compose(&snap_hidden);
        let snap_on = composer.compose(&snap_shown);
        let snap_badge_y = 70 - (text::line_height(BADGE_FONT).ceil() as i32) - BADGE_PAD_Y * 2
            + BADGE_PAD_Y
            - BADGE_MARGIN;
        assert_eq!(read(&snap_off, 100, snap_badge_y), dimmed);
        assert!(
            near_chrome(read(&snap_on, 100, snap_badge_y)),
            "valid cursor should keep the snap badge, got {:?}",
            read(&snap_on, 100, snap_badge_y)
        );
        let stroke = composer.palette.accent.to_array();
        assert_eq!(
            read(&snap_off, highlight.x as i32, 100),
            [stroke[0], stroke[1], stroke[2]]
        );

        let overlay = annotation_overlay(&[], None, None, 0);
        let unknown = base(FeatureFlags::default(), (0, 0), false);
        let known = base(FeatureFlags::default(), (200, 150), true);
        let mut buf = composer.dimmed.clone();
        let _ = composer.compose_into_dirty(&unknown, &overlay, &mut buf, None);
        assert_eq!(buf, composer.compose_with_overlay(&unknown, &overlay));
        let _ = composer.compose_into_dirty(&known, &overlay, &mut buf, Some(&unknown));
        assert_eq!(buf, composer.compose_with_overlay(&known, &overlay));
    }

    #[test]
    fn handles_have_white_core_and_accent_ring() {
        let frame = solid_frame(320, 200, [10, 200, 90, 255]);
        let composer = Composer::new(&frame).unwrap();
        let selection = PhysicalRect {
            x: 40,
            y: 30,
            width: 161,
            height: 91,
        };
        let scene = Scene {
            selection: Some(selection),
            cursor: (300, 190),
            cursor_valid: true,
            flags: no_magnifier_flags(),
            toolbar_visible: false,
            menu_open: false,
            menu_anchor: (0, 0),
            more_open: false,
            snap_highlight: None,
            snap_kind: None,
            menu_scroll: 0,
            color_format: ColorFormat::Hex,
        };
        let composed = composer.compose(&scene);
        let read = |x: i32, y: i32| {
            let i = ((y as u32 * 320 + x as u32) * 4) as usize;
            [composed[i], composed[i + 1], composed[i + 2]]
        };
        // SE 手柄 (200,120):白芯 + 强调环(scale 1.0 外环半径 5)。
        let (hx, hy) = handle_anchor(selection, HandleKind::SouthEast);
        assert_eq!(read(hx, hy), [255, 255, 255]);
        assert_eq!(read(hx + 4, hy), [ACCENT[0], ACCENT[1], ACCENT[2]]);
        assert_eq!(read(hx, hy - 4), [ACCENT[0], ACCENT[1], ACCENT[2]]);
    }

    #[test]
    fn badge_panel_is_bright_and_above_selection() {
        let frame = solid_frame(320, 200, [20, 20, 20, 255]);
        let composer = Composer::new(&frame).unwrap();
        let selection = PhysicalRect {
            x: 40,
            y: 80,
            width: 100,
            height: 50,
        };
        let scene = Scene {
            selection: Some(selection),
            cursor: (300, 190),
            cursor_valid: true,
            flags: no_magnifier_flags(),
            toolbar_visible: false,
            menu_open: false,
            menu_anchor: (0, 0),
            more_open: false,
            snap_highlight: None,
            snap_kind: None,
            menu_scroll: 0,
            color_format: ColorFormat::Hex,
        };
        let composed = composer.compose(&scene);
        let read = |x: i32, y: i32| {
            let i = ((y as u32 * 320 + x as u32) * 4) as usize;
            [composed[i], composed[i + 1], composed[i + 2]]
        };
        // 徽标在选区上方,内部是浮层底色。
        let badge_y = 80 - (text::line_height(BADGE_FONT).ceil() as i32) - BADGE_PAD_Y * 2
            + BADGE_PAD_Y
            - BADGE_MARGIN;
        let pixel = read(60, badge_y.max(2));
        assert!(
            near_chrome(pixel),
            "badge interior should be the chrome surface, got {pixel:?}"
        );
    }

    /// 右键菜单与「更多」相同:只放没进主行的已启用动作(次级工具、重做、取字、二维码、删除)。
    #[test]
    fn menu_items_stay_on_capture_action_set() {
        assert_eq!(
            menu_items(FeatureFlags::default()),
            vec![
                SelectionAction::Tool(AnnotationTool::Number),
                SelectionAction::Tool(AnnotationTool::Spotlight),
                SelectionAction::Tool(AnnotationTool::Magnifier),
                SelectionAction::Tool(AnnotationTool::Bubble),
                SelectionAction::Tool(AnnotationTool::Sticker),
                SelectionAction::Tool(AnnotationTool::Erase),
                SelectionAction::Redo,
                SelectionAction::Ocr,
                SelectionAction::Qr,
                SelectionAction::Delete,
            ]
        );
        let flags = FeatureFlags {
            ocr_entry: false,
            qr_entry: false,
            tools: ToolToggles {
                number: false,
                spotlight: false,
                magnifier: false,
                bubble: false,
                sticker: false,
                erase: false,
                ..ToolToggles::default()
            },
            ..FeatureFlags::default()
        };
        assert_eq!(
            menu_items(flags),
            vec![SelectionAction::Redo, SelectionAction::Delete]
        );
        assert!(!menu_items(flags).contains(&SelectionAction::Ocr));
        assert!(!menu_items(FeatureFlags::default()).contains(&SelectionAction::Copy));
        assert!(!menu_items(FeatureFlags::default()).contains(&SelectionAction::Pin));
        assert!(!menu_items(FeatureFlags::default()).contains(&SelectionAction::Cancel));
    }

    /// 有选区时右键绘制和脏区用统一横条的 menu(含溢出高频工具);
    /// 没有选区几何时才退回固定项。点到的行和画出的名称是同一份列表。
    #[test]
    fn right_click_menu_draw_and_dirty_use_the_toolbar_menu() {
        let (w, h) = (160u32, 900u32);
        let composer = Composer::new(&solid_frame(w, h, [24, 24, 24, 255])).unwrap();
        let metrics = composer.metrics;
        let flags = no_magnifier_flags();
        let selection = PhysicalRect {
            x: 20,
            y: 760,
            width: 80,
            height: 50,
        };
        let shared = current_menu_items(metrics, Some(selection), (w, h), flags, true);
        let pinned = menu_items(flags);
        assert_eq!(
            current_menu_items(metrics, None, (w, h), flags, true),
            pinned,
            "没有选区时才用固定项"
        );
        let overflow = shared
            .iter()
            .copied()
            .find(|action| matches!(action, SelectionAction::Tool(_)) && !pinned.contains(action))
            .expect("窄屏应把高频绘制工具溢出到菜单");
        assert!(
            !pinned.contains(&overflow),
            "固定项不应含溢出的高频绘制工具 {overflow:?}"
        );
        let toolbar = unified_toolbar(metrics, selection, (w, h), flags, true).expect("toolbar");
        assert_eq!(shared, toolbar.menu);
        let anchor = (8, 8);
        let long_panel = menu_panel(metrics, anchor, (w, h), &shared);
        let short_panel = menu_panel(metrics, anchor, (w, h), &pinned);
        let probe = (long_panel.x + long_panel.width / 2, long_panel.bottom() - 2);
        assert!(
            long_panel.contains(probe.0, probe.1) && !short_panel.contains(probe.0, probe.1),
            "探针应落在溢出菜单里、固定项面板外: long {long_panel:?} short {short_panel:?}"
        );
        let closed = Scene {
            selection: Some(selection),
            cursor: (12, 12),
            cursor_valid: true,
            flags,
            toolbar_visible: true,
            menu_open: false,
            menu_anchor: anchor,
            more_open: false,
            snap_highlight: None,
            snap_kind: None,
            menu_scroll: 0,
            color_format: ColorFormat::Hex,
        };
        let open = Scene {
            menu_open: true,
            ..closed
        };
        let empty: Vec<Annotation> = Vec::new();
        let overlay = annotation_overlay(&empty, None, None, 0);
        let mut out = composer.compose_with_overlay(&closed, &overlay);
        let dirty = composer.compose_into_dirty(&open, &overlay, &mut out, Some(&closed));
        assert!(
            dirty.contains(probe.0, probe.1),
            "脏区必须盖住溢出菜单,而不是只盖住固定项: dirty {dirty:?} probe {probe:?}"
        );
        let pixel = {
            let i = ((probe.1 as u32 * w + probe.0 as u32) * 4) as usize;
            [out[i], out[i + 1], out[i + 2]]
        };
        assert!(
            near_chrome(pixel),
            "溢出菜单行应画成铬底,探针 {probe:?} 得到 {pixel:?}"
        );
        let row = menu_item_rects(metrics, long_panel, &shared)
            .into_iter()
            .find(|(action, _)| *action == overflow)
            .expect("溢出工具应在画出的菜单里");
        assert_eq!(action_label(row.0), action_label(overflow));
    }

    #[test]
    fn menu_geometry_has_touch_targets_and_cancel_separator() {
        let items = menu_items(FeatureFlags::default());
        assert_eq!(items.len(), 10);
        let metrics = metrics_1();
        let row = menu_row_width(metrics, &items);
        let panel = menu_panel(metrics, (50, 50), (800, 600), &items);
        assert_eq!(panel.width, row + MENU_PAD * 2);
        assert_eq!(
            panel.height,
            items.len() as i32 * MENU_ITEM_H + MENU_PAD * 2
        );
        let rects = menu_item_rects(metrics, panel, &items);
        assert_eq!(rects.len(), items.len());
        for (_, rect) in &rects {
            assert_eq!(rect.width, row);
            assert_eq!(rect.height, MENU_ITEM_H);
            assert_eq!(rect.x, panel.x + MENU_PAD);
            assert!(rect.bottom() <= panel.bottom());
        }
        // 图标/文字内边距。
        assert_eq!(MENU_ICON_CX, 18);
        assert_eq!(MENU_TEXT_X, 38);
    }

    /// 「更多」面板几何:与右键菜单同构,向上展开且钳制在屏幕内。
    #[test]
    fn more_panel_geometry_matches_menu_and_stays_on_screen() {
        let metrics = metrics_1();
        let items = more_panel_buttons(FeatureFlags::default());
        let anchor = IntRect {
            x: 700,
            y: 600,
            width: BAR_BUTTON,
            height: BAR_BUTTON,
        };
        let panel = more_panel(metrics, None, anchor, None, (1280, 800), &items);
        let row = menu_row_width(metrics, &items);
        assert_eq!(panel.width, row + metrics.menu_pad * 2);
        assert_eq!(
            panel.height,
            items.len() as i32 * metrics.menu_item_h + metrics.menu_pad * 2
        );
        assert_eq!(panel.bottom(), anchor.y, "面板底边对齐「更多」按钮底边");
        assert_eq!(panel.right(), anchor.right(), "面板右缘对齐按钮右缘");
        let rects = more_item_rects(metrics, panel, &items);
        assert_eq!(rects.len(), items.len());
        for (index, (_, rect)) in rects.iter().enumerate() {
            assert_eq!(rect.width, row);
            assert_eq!(rect.height, metrics.menu_item_h);
            assert_eq!(rect.x, panel.x + metrics.menu_pad);
            assert_eq!(
                rect.y,
                panel.y + metrics.menu_pad + index as i32 * metrics.menu_item_h
            );
        }
        // 贴屏幕左上角的「更多」按钮:面板翻转后仍在屏内(短列表场景:
        // 关闭即时标注时「更多」只含取字/二维码)。
        let short = more_panel_buttons(FeatureFlags {
            inline_annotation: false,
            ..FeatureFlags::default()
        });
        assert_eq!(short.len(), 2);
        assert!(
            menu_row_width(metrics, &short) < metrics.menu_item_w,
            "无快捷键的短标签菜单不应撑满旧的 168px 槽"
        );
        let tight = IntRect {
            x: 4,
            y: 4,
            width: BAR_BUTTON,
            height: BAR_BUTTON,
        };
        let flipped = more_panel(metrics, None, tight, None, (200, 120), &short);
        assert!(flipped.x >= 0 && flipped.y >= 0);
        assert!(flipped.right() <= 200 && flipped.bottom() <= 120);
    }

    /// 顶边横条(y=0)向上弹出的「更多」面板不得与横条重叠:放得下时下移到
    /// 横条之下且仍在屏内;屏高不足时保留屏内位置(命中顺序兜底)。
    #[test]
    fn more_panel_opens_away_from_selection() {
        let metrics = metrics_1();
        let items = more_panel_buttons(FeatureFlags::default());
        let selection = PhysicalRect {
            x: 50,
            y: 200,
            width: 600,
            height: 200,
        };
        let bar = IntRect {
            x: 360,
            y: 410,
            width: 280,
            height: 40,
        };
        let panel = more_panel(metrics, Some(selection), bar, Some(bar), (800, 800), &items);
        assert!(panel.y > bar.bottom());
    }

    #[test]
    fn more_panel_avoids_overlapping_top_edge_toolbar() {
        let metrics = metrics_1();
        let items = more_panel_buttons(FeatureFlags::default());
        let toolbar = IntRect {
            x: 775,
            y: 0,
            width: 9 * BAR_BUTTON,
            height: BAR_BUTTON,
        };
        let anchor = IntRect {
            x: toolbar.right() - BAR_BUTTON,
            y: 0,
            width: BAR_BUTTON,
            height: BAR_BUTTON,
        };
        let panel = more_panel(metrics, None, anchor, Some(toolbar), (1920, 1080), &items);
        assert!(
            !intersects(panel, toolbar),
            "面板应下移到横条之下: {panel:?}"
        );
        assert!(panel.bottom() <= 1080, "面板必须在屏内: {panel:?}");
        // 屏高不足以避开时:保持屏内,命中顺序(面板优先)保证可点。
        let panel_h = items.len() as i32 * metrics.menu_item_h + metrics.menu_pad * 2;
        let too_short = (toolbar.height + panel_h - 1).max(1) as u32;
        let short_screen = more_panel(
            metrics,
            None,
            anchor,
            Some(toolbar),
            (1920, too_short),
            &items,
        );
        assert!(short_screen.y >= 0 && short_screen.bottom() <= too_short as i32);
        assert!(intersects(short_screen, toolbar));
    }

    /// 合成像素与统一横条 hitbox 布局一致(亮铬面板 + accent 复制按钮)。
    #[test]
    fn composed_frame_matches_hitbox_layout() {
        let frame = solid_frame(320, 200, [10, 200, 90, 255]);
        let dimmed = [5u8, 104, 46, 255];
        let composer = Composer::new(&frame).unwrap();
        let selection = PhysicalRect {
            x: 40,
            y: 30,
            width: 161,
            height: 91,
        };
        // 关闭放大镜:面板尺寸随读数变化,本测试只核对选区/横条 hitbox 布局。
        let flags = no_magnifier_flags();
        // 统一横条位于选区下方(compose 无 overlay,布局按 text_input=false 计算)。
        let toolbar = unified_toolbar(composer.metrics, selection, (320, 200), flags, false)
            .expect("toolbar");
        assert!(toolbar.panel.x >= 0 && toolbar.panel.y >= 0);
        assert!(toolbar.panel.right() <= 320 && toolbar.panel.bottom() <= 200);
        assert!(toolbar.buttons.iter().all(|(_, rect)| {
            rect.x >= 0 && rect.y >= 0 && rect.right() <= 320 && rect.bottom() <= 200
        }));
        let copy_rect = toolbar
            .buttons
            .iter()
            .find(|(action, _)| *action == SelectionAction::Copy)
            .map(|(_, rect)| *rect)
            .expect("copy button");
        // 光标悬停在首个工具按钮上(tooltip 出现在其上方/右侧),
        // 远离复制按钮,排除 hover 软底/tooltip 干扰。
        let first_rect = toolbar.buttons.first().map(|(_, rect)| *rect).unwrap();
        let scene = Scene {
            selection: Some(selection),
            cursor: first_rect.center(),
            cursor_valid: true,
            flags,
            toolbar_visible: true,
            menu_open: false,
            menu_anchor: (0, 0),
            more_open: false,
            snap_highlight: None,
            snap_kind: None,
            menu_scroll: 0,
            color_format: ColorFormat::Hex,
        };
        let composed = composer.compose(&scene);
        let read = |x: i32, y: i32| {
            let i = ((y as u32 * 320 + x as u32) * 4) as usize;
            [composed[i], composed[i + 1], composed[i + 2]]
        };
        // 选区开洞:选区内部是原始像素。
        assert_eq!(read(190, 60), [10, 200, 90]);
        // 选区外是暗幕(避开换行后的横条、悬停提示和徽标)。
        assert_eq!(read(300, 15), [dimmed[0], dimmed[1], dimmed[2]]);
        // 复制按钮是实心强调,探针落在图标外的填充上。
        assert_eq!(
            read(copy_rect.x + 8, copy_rect.center().1),
            [ACCENT[0], ACCENT[1], ACCENT[2]]
        );
        // 横条面板内部是浮层底(取左缘内 2px,避开图标与分隔线)。
        let probe = read(
            toolbar.panel.x + 1,
            toolbar.panel.y + toolbar.panel.height / 2,
        );
        assert!(
            near_chrome(probe),
            "toolbar panel should be the chrome surface, got {probe:?}"
        );
        // 描边:选区左边框(避开手柄)为与网页相同的明暗强调色。
        let stroke = composer.palette.accent.to_array();
        assert_eq!(read(41, 90), [stroke[0], stroke[1], stroke[2]]);
    }

    #[test]
    fn hover_tooltip_prefers_above_and_stays_on_screen() {
        let anchor = IntRect {
            x: 100,
            y: 80,
            width: 40,
            height: 40,
        };
        let panel = place_tooltip(anchor, 48, 24, 6, (320, 200)).unwrap();
        assert_eq!(panel.y, 80 - 24 - 6);
        assert!(panel.x >= 0 && panel.right() <= 320);
        let edge = IntRect {
            x: 0,
            y: 129,
            width: 40,
            height: 40,
        };
        let clamped = place_tooltip(edge, 48, 24, 6, (320, 200)).unwrap();
        assert_eq!(clamped.x, 0);
        assert_eq!(clamped.bottom(), edge.y - 6);
        let tight = IntRect {
            x: 4,
            y: 4,
            width: 24,
            height: 24,
        };
        let flipped = place_tooltip(tight, 60, 22, 6, (200, 120)).unwrap();
        assert!(flipped.x >= 0 && flipped.y >= 0);
        assert!(flipped.right() <= 200 && flipped.bottom() <= 120);
    }

    #[test]
    fn hover_tooltip_paints_chrome_near_toolbar_button() {
        let frame = solid_frame(320, 200, [10, 200, 90, 255]);
        let composer = Composer::new(&frame).unwrap();
        let selection = PhysicalRect {
            x: 40,
            y: 30,
            width: 161,
            height: 91,
        };
        let flags = no_magnifier_flags();
        // compose 无 overlay:布局按 text_input=false 计算,与 hovered_icon 同源。
        let toolbar = unified_toolbar(composer.metrics, selection, (320, 200), flags, false)
            .expect("toolbar");
        let (_, rect) = toolbar.buttons.first().copied().unwrap();
        let (cx, cy) = rect.center();
        let mut scene = Scene {
            selection: Some(selection),
            cursor: (cx, cy),
            cursor_valid: true,
            flags,
            toolbar_visible: true,
            menu_open: false,
            menu_anchor: (0, 0),
            more_open: false,
            snap_highlight: None,
            snap_kind: None,
            menu_scroll: 0,
            color_format: ColorFormat::Hex,
        };
        let (action, anchor) = composer
            .hovered_icon(&scene, None, 320, 200)
            .expect("hovered icon");
        let hovered = composer.compose(&scene);
        scene.cursor = (8, 8);
        let idle = composer.compose(&scene);
        // 提示面板应按 place_tooltip 的几何出现;核对其内部亮铬像素显著增多。
        let metrics = composer.metrics;
        let label = tooltip_label(action);
        let font = metrics.menu_font;
        let text_w = text::measure_ui_width(&label, font).unwrap_or(0.0);
        let pad_x = metrics.badge_pad_x.max(8);
        let pad_y = metrics.badge_pad_y.max(4);
        let tip_w = (text_w.ceil() as i32 + pad_x * 2).max(24);
        let tip_h = text::line_height(font).ceil() as i32 + pad_y * 2;
        let tip = place_tooltip(
            anchor,
            tip_w,
            tip_h,
            metrics.badge_margin.max(6),
            (320, 200),
        )
        .expect("tooltip fits");
        assert!(
            tip.bottom() <= anchor.y,
            "tooltip should stay above the toolbar: {tip:?}"
        );
        let bright_in = |buf: &[u8], region: IntRect| {
            let mut n = 0usize;
            for y in region.y.max(0)..region.bottom().min(200) {
                for x in region.x.max(0)..region.right().min(320) {
                    let i = ((y as u32 * 320 + x as u32) * 4) as usize;
                    if near_chrome([buf[i], buf[i + 1], buf[i + 2]]) {
                        n += 1;
                    }
                }
            }
            n
        };
        let interior = inset(tip, 2);
        assert!(
            bright_in(&hovered, interior) > bright_in(&idle, interior) + 100,
            "tooltip interior bright pixels: hover {} idle {}",
            bright_in(&hovered, interior),
            bright_in(&idle, interior)
        );
    }

    #[test]
    fn chrome_metrics_derive_sizes_and_pinned_hit_radii_from_scale() {
        // 125%–250%:全部 chrome 尺寸/字号由 scale 派生,命中半径钉死物理下限。
        for scale in [1.0_f32, 1.25, 1.5, 2.0, 2.5] {
            let metrics = ChromeMetrics::for_scale(scale);
            assert_eq!(metrics.scale, scale);
            assert_eq!(
                metrics.bar_button,
                (BAR_BUTTON as f32 * scale).round() as i32,
                "scale {scale}: 横条按钮"
            );
            assert_eq!(
                metrics.menu_item_w,
                (MENU_ITEM_W as f32 * scale).round() as i32
            );
            assert_eq!(
                metrics.menu_item_h,
                (MENU_ITEM_H as f32 * scale).round() as i32
            );
            assert_eq!(metrics.menu_font, (MENU_FONT * scale).round());
            assert_eq!(metrics.badge_font, (BADGE_FONT * scale).round());
            // 命中半径随 scale 放大且不低于 1.0 基准。
            assert!(metrics.handle_hit_radius >= HANDLE_HIT_RADIUS);
            assert!(metrics.handle_radius >= 5);
            assert!(metrics.edge_hit_radius >= EDGE_HIT_RADIUS);
            assert!(metrics.bar_button >= BAR_BUTTON);
            assert!(metrics.menu_item_h >= MENU_ITEM_H);
            // 文字与图标不裁切:菜单项容得下放大后的字高/文字,按钮容得下图标。
            if text::ui_font().is_some() {
                let label = action_label(SelectionAction::Cancel);
                let width = text::measure_ui_width(&label, metrics.menu_font).unwrap();
                let row = menu_row_width(metrics, &[SelectionAction::Cancel]);
                assert!(
                    metrics.menu_text_x + width.ceil() as i32 + metrics.menu_pad <= row,
                    "scale {scale}: 菜单文字被裁切"
                );
                assert!(text::line_height(metrics.menu_font) <= metrics.menu_item_h as f32);
            }
            assert!(metrics.bar_icon <= metrics.bar_button);
            assert!(metrics.menu_icon <= metrics.menu_item_h);
            assert!(metrics.menu_pad * 2 < metrics.menu_item_w);
        }
        // 低于 1.0 与非法值都回到 1.0 基准,不缩水。
        for scale in [0.5_f32, 0.0, -2.0, f32::NAN, f32::INFINITY] {
            let metrics = ChromeMetrics::for_scale(scale);
            assert_eq!(metrics.bar_button, BAR_BUTTON, "scale {scale}");
            assert_eq!(
                metrics.handle_hit_radius, HANDLE_HIT_RADIUS,
                "scale {scale}"
            );
            assert_eq!(metrics.menu_font, MENU_FONT, "scale {scale}");
        }
        // 超过 4.0 钳制,避免 chrome 占据整屏。
        assert_eq!(ChromeMetrics::for_scale(8.0).bar_button, BAR_BUTTON * 4);
    }

    #[test]
    fn chrome_layout_and_hit_share_scaled_metrics() {
        for scale in [1.5_f32, 2.0] {
            let metrics = ChromeMetrics::for_scale(scale);
            let selection = PhysicalRect {
                x: 40,
                y: 60,
                width: 100,
                height: 80,
            };
            // 布局尺寸按 metrics;命中矩形与布局同源。
            let toolbar = unified_toolbar(
                metrics,
                selection,
                (800, 600),
                FeatureFlags::default(),
                true,
            )
            .expect("toolbar");
            assert_eq!(toolbar.panel.height, metrics.bar_button, "scale {scale}");
            let width = toolbar
                .buttons
                .iter()
                .map(|(_, rect)| rect.width)
                .sum::<i32>();
            assert_eq!(toolbar.panel.width, width, "scale {scale}");
            assert!(toolbar.buttons.iter().all(|(_, rect)| {
                rect.height == metrics.bar_button
                    && rect.width >= metrics.bar_button
                    && rect.right() <= 800
                    && rect.bottom() <= 600
            }));
            // 菜单几何按 metrics。没有「取消」时不预留分隔线,高度钳制在屏内。
            let items = menu_items(FeatureFlags::default());
            let menu = menu_panel(metrics, (50, 50), (800, 600), &items);
            let row = menu_row_width(metrics, &items);
            let separate = items.last() == Some(&SelectionAction::Cancel);
            assert_eq!(menu.width, row + metrics.menu_pad * 2);
            let expected_h = (items.len() as i32 * metrics.menu_item_h
                + metrics.menu_pad * 2
                + if separate {
                    metrics.menu_separator_h
                } else {
                    0
                })
            .min(600);
            assert_eq!(menu.height, expected_h);
            let mrects = menu_item_rects(metrics, menu, &items);
            for (_, rect) in &mrects {
                assert_eq!(rect.width, row);
                assert_eq!(rect.height, metrics.menu_item_h);
                assert_eq!(rect.x, menu.x + metrics.menu_pad);
            }
            if separate {
                let sep_y = menu_separator_y(metrics, menu, &items);
                let last = mrects.len() - 1;
                assert_eq!(mrects[last - 1].1.bottom(), sep_y);
                assert_eq!(mrects[last].1.y, sep_y + metrics.menu_separator_h);
            }
            // 「更多」面板几何随 metrics 派生。
            let more = more_panel_buttons(FeatureFlags::default());
            let m_panel = more_panel(
                metrics,
                None,
                toolbar.buttons.last().unwrap().1,
                Some(toolbar.panel),
                (800, 600),
                &more,
            );
            assert_eq!(
                m_panel.width,
                menu_row_width(metrics, &more) + metrics.menu_pad * 2
            );
            // 手柄/边命中半径按 metrics 派生(角手柄优先)。
            let rect = PhysicalRect {
                x: 100,
                y: 100,
                width: 120,
                height: 80,
            };
            let h = metrics.handle_hit_radius;
            assert_eq!(
                handle_hit(metrics, rect, 100 + h, 100 + h),
                Some(HandleKind::NorthWest),
                "scale {scale}"
            );
            assert_eq!(handle_hit(metrics, rect, 100 + h + 1, 100 + h + 1), None);
            let e = metrics.edge_hit_radius;
            assert_eq!(
                edge_hit(metrics, rect, 160, 100 - e),
                Some(EdgeKind::North),
                "scale {scale}"
            );
            assert_eq!(edge_hit(metrics, rect, 160, 100 - e - 1), None);
            assert_eq!(
                edge_hit(metrics, rect, 219 + e, 140),
                Some(EdgeKind::East),
                "scale {scale}"
            );
        }
    }

    #[test]
    fn composed_chrome_uses_scaled_metrics() {
        let mut frame = solid_frame(640, 400, [10, 200, 90, 255]);
        frame.scale = 1.5;
        let composer = Composer::new(&frame).unwrap();
        let metrics = ChromeMetrics::for_scale(1.5);
        let flags = no_magnifier_flags();
        let selection = PhysicalRect {
            x: 40,
            y: 30,
            width: 200,
            height: 150,
        };
        let scene = Scene {
            selection: Some(selection),
            cursor: (600, 390),
            cursor_valid: true,
            flags,
            toolbar_visible: true,
            menu_open: false,
            menu_anchor: (0, 0),
            more_open: false,
            snap_highlight: None,
            snap_kind: None,
            menu_scroll: 0,
            color_format: ColorFormat::Hex,
        };
        let composed = composer.compose(&scene);
        let read = |x: i32, y: i32| {
            let i = ((y as u32 * 640 + x as u32) * 4) as usize;
            [composed[i], composed[i + 1], composed[i + 2]]
        };
        // 复制按钮是实心强调,探针落在图标外的填充上。
        let toolbar = unified_toolbar(metrics, selection, (640, 400), flags, false).unwrap();
        let copy_rect = toolbar
            .buttons
            .iter()
            .find(|(action, _)| *action == SelectionAction::Copy)
            .map(|(_, rect)| *rect)
            .unwrap();
        assert_eq!(
            read(
                copy_rect.x + (8.0 * metrics.scale).round() as i32,
                copy_rect.center().1
            ),
            [ACCENT[0], ACCENT[1], ACCENT[2]]
        );
        let other = toolbar
            .buttons
            .iter()
            .find(|(action, _)| *action != SelectionAction::Copy)
            .map(|(_, rect)| *rect)
            .unwrap();
        assert_ne!(
            read(other.center().0, other.bottom() - 6),
            [ACCENT[0], ACCENT[1], ACCENT[2]]
        );
        // 手柄视觉半径也随 scale 放大:距锚点 1.0 基准半径外、缩放半径内仍为强调色。
        let (hx, hy) = handle_anchor(selection, HandleKind::SouthEast);
        assert_eq!(read(hx, hy), [255, 255, 255]);
        assert_eq!(read(hx + 7, hy), [ACCENT[0], ACCENT[1], ACCENT[2]]);
        // 菜单:scale 派生的面板矩形上能看到亮铬底。有选区时与横条 menu 同一份。
        let menu_items = current_menu_items(metrics, Some(selection), (640, 400), flags, false);
        let scene = Scene {
            selection: Some(selection),
            cursor: (600, 390),
            cursor_valid: true,
            flags,
            toolbar_visible: false,
            menu_open: true,
            menu_anchor: (20, 20),
            more_open: false,
            snap_highlight: None,
            snap_kind: None,
            menu_scroll: 0,
            color_format: ColorFormat::Hex,
        };
        let composed = composer.compose(&scene);
        let read = |x: i32, y: i32| {
            let i = ((y as u32 * 640 + x as u32) * 4) as usize;
            [composed[i], composed[i + 1], composed[i + 2]]
        };
        let panel = menu_panel(metrics, (20, 20), (640, 400), &menu_items);
        let probe_x = panel.right() - metrics.menu_pad - 2;
        let probe_y = panel.y + metrics.menu_pad + 2;
        let pixel = read(probe_x, probe_y);
        assert!(
            near_chrome(pixel),
            "scaled menu panel should be the chrome surface, got {pixel:?}"
        );
    }

    #[test]
    fn panel_and_button_rounded_corners_are_antialiased() {
        let mut frame = solid_frame(960, 440, [248, 248, 248, 255]);
        frame.scale = 1.5;
        let composer = Composer::new(&frame).unwrap();
        let selection = PhysicalRect {
            x: 90,
            y: 60,
            width: 774,
            height: 220,
        };
        let flags = FeatureFlags {
            magnifier: false,
            tools: ToolToggles {
                number: false,
                spotlight: false,
                magnifier: false,
                bubble: false,
                sticker: false,
                erase: false,
                ..ToolToggles::default()
            },
            ..FeatureFlags::default()
        };
        let scene = Scene {
            selection: Some(selection),
            cursor: (880, 390),
            cursor_valid: true,
            flags,
            toolbar_visible: true,
            menu_open: false,
            menu_anchor: (0, 0),
            more_open: false,
            snap_highlight: None,
            snap_kind: None,
            menu_scroll: 0,
            color_format: ColorFormat::Hex,
        };
        let empty: Vec<Annotation> = Vec::new();
        let overlay = annotation_overlay(&empty, None, None, 0);
        let composed = composer.compose_with_overlay(&scene, &overlay);
        let toolbar =
            unified_toolbar(composer.metrics, selection, (960, 440), flags, true).unwrap();
        let r = composer.metrics.panel_radius;
        // 面板左上圆角象限内应同时存在背景过渡像素与内部亮底像素,而非纯二值阶梯。
        let mut intermediate = 0usize;
        for y in toolbar.panel.y..toolbar.panel.y + r {
            for x in toolbar.panel.x..toolbar.panel.x + r {
                let i = ((y as u32 * 960 + x as u32) * 4) as usize;
                let luma = composed[i];
                if luma > 135 && luma < 240 {
                    intermediate += 1;
                }
            }
        }
        assert!(
            intermediate >= 6,
            "toolbar corner should have smooth anti-aliased transition pixels, got {intermediate}"
        );
    }
    fn composite_pixel(out: &[u8], width: u32, x: u32, y: u32) -> [u8; 4] {
        let i = ((y * width + x) * 4) as usize;
        out[i..i + 4].try_into().unwrap()
    }

    #[test]
    fn workspace_fixed_keeps_source_pixels_and_skips_crop_chrome() {
        let source = [20, 40, 60, 255];
        let frame = solid_frame(400, 300, source);
        let composer = Composer::new(&frame).unwrap().with_workspace_fixed(true);
        let scene = Scene {
            selection: Some(PhysicalRect {
                x: 0,
                y: 0,
                width: 400,
                height: 300,
            }),
            cursor: (20, 20),
            cursor_valid: true,
            flags: FeatureFlags {
                workspace_bar: true,
                ..FeatureFlags::default()
            },
            toolbar_visible: true,
            menu_open: false,
            menu_anchor: (0, 0),
            more_open: false,
            snap_highlight: None,
            snap_kind: None,
            menu_scroll: 0,
            color_format: ColorFormat::Hex,
        };
        let annotations = [];
        let overlay = annotation_overlay(&annotations, None, None, 0);
        let out = composer.compose_with_overlay(&scene, &overlay);
        // 整帧工作区不再压暗:远离 chrome 的像素保持冻结帧原色。
        assert_eq!(composite_pixel(&out, 400, 5, 5), source);
        // 动作条仍绘制(存在非原色像素),但不画裁剪手柄/描边。
        let changed = out
            .chunks_exact(4)
            .zip(frame.rgba.chunks_exact(4))
            .filter(|(a, b)| a != b)
            .count();
        assert!(changed > 200, "workspace toolbar should be drawn");

        let normal = Composer::new(&frame).unwrap();
        let region_scene = Scene {
            selection: Some(PhysicalRect {
                x: 20,
                y: 20,
                width: 100,
                height: 60,
            }),
            ..scene
        };
        let dimmed = normal.compose_with_overlay(&region_scene, &overlay);
        assert_ne!(
            composite_pixel(&dimmed, 400, 5, 5),
            source,
            "region composer still shades outside the selection"
        );
        assert_eq!(
            composite_pixel(&dimmed, 400, 60, 50),
            source,
            "region composer exposes the selected hole"
        );
    }

    fn sample_window(
        id: &str,
        app_name: &str,
        title: &str,
        monitor_label: &str,
        rect: Option<PhysicalRect>,
    ) -> WorkspaceWindow {
        WorkspaceWindow {
            id: id.into(),
            app_name: app_name.into(),
            title: title.into(),
            monitor_id: "display-1".into(),
            monitor_label: monitor_label.into(),
            raw_width: rect.map(|r| r.width).unwrap_or(1280),
            raw_height: rect.map(|r| r.height).unwrap_or(720),
            rect,
        }
    }

    #[test]
    fn window_spotlight_removes_unhovered_clutter_and_punches_bright_hole() {
        let source = [120, 150, 180, 255];
        let frame = solid_frame(900, 600, source);
        let composer = Composer::new(&frame).unwrap();
        let scene = Scene {
            selection: None,
            cursor: (20, 20),
            cursor_valid: true,
            flags: FeatureFlags {
                magnifier: false,
                ..FeatureFlags::default()
            },
            toolbar_visible: false,
            menu_open: false,
            menu_anchor: (0, 0),
            more_open: false,
            snap_highlight: None,
            snap_kind: None,
            menu_scroll: 0,
            color_format: ColorFormat::Hex,
        };
        let win_a = sample_window(
            "a",
            "VS Code",
            "composer.rs — Cropmark Workspace Redesign Very Long Window Title For Ellipsis",
            "Display 1",
            Some(PhysicalRect {
                x: 80,
                y: 90,
                width: 300,
                height: 220,
            }),
        );
        let win_b = sample_window(
            "b",
            "Terminal",
            "zsh",
            "Display 1",
            Some(PhysicalRect {
                x: 480,
                y: 120,
                width: 280,
                height: 200,
            }),
        );
        let windows = [win_a, win_b];
        let base_dimmed = composer.dimmed.clone();

        // 1. 无聚焦窗口时：绝不在未悬停窗口边缘画杂乱线框，窗口边缘与内部均保持纯粹暗幕。
        let no_focus = WindowOverlay {
            windows: &windows,
            focused: None,
            locked: false,
            overlap_stack: None,
            shadow_enabled: true,
            allow_region_switch: true,
            picker: None,
        };
        let out_idle = composer.compose_window(&scene, &no_focus);
        assert_eq!(
            composite_pixel(&out_idle, 900, 80, 150),
            composite_pixel(&base_dimmed, 900, 80, 150),
            "unhovered window border must NOT be drawn"
        );
        assert_eq!(
            composite_pixel(&out_idle, 900, 480, 180),
            composite_pixel(&base_dimmed, 900, 480, 180),
            "second unhovered window border must NOT be drawn"
        );

        // 2. 聚焦窗口 0 时：内部 100% 原始清晰像素（聚光灯挖洞），窗外保持暗幕，
        //    窗口 1 仍无杂乱线框，窗口 0 边缘绘制高对比强调光圈，且信息胶囊与底部 HUD 均在屏内。
        let focused = WindowOverlay {
            windows: &windows,
            focused: Some(0),
            locked: false,
            overlap_stack: Some((1, 3)),
            shadow_enabled: true,
            allow_region_switch: true,
            picker: None,
        };
        let out_focused = composer.compose_window(&scene, &focused);
        assert_eq!(
            composite_pixel(&out_focused, 900, 200, 200),
            source,
            "spotlight interior must preserve 100% original pixels"
        );
        assert_eq!(
            composite_pixel(&out_focused, 900, 480, 180),
            composite_pixel(&base_dimmed, 900, 480, 180),
            "non-focused sibling window must stay dimmed without clutter border"
        );
        assert_ne!(
            composite_pixel(&out_focused, 900, 80, 200),
            source,
            "spotlight border must draw accent ring"
        );

        let hud = window_hud(composer.metrics, (900, 600), true, true);
        assert!(hud.panel.x >= 0 && hud.panel.right() <= 900);
        assert!(hud.panel.y >= 0 && hud.panel.bottom() <= 600);
        let capsule = window_info_capsule_rect(
            composer.metrics,
            windows[0].rect.unwrap(),
            &windows[0],
            Some((1, 3)),
            false,
            (900, 600),
            None,
            Some(hud.panel),
        )
        .expect("info capsule");
        assert!(capsule.x >= 0 && capsule.right() <= 900);
        assert!(capsule.y >= 0 && capsule.bottom() <= 600);

        // 窄屏下 HUD 与信息胶囊自动收缩且不越界
        let narrow_hud = window_hud(composer.metrics, (320, 240), true, true);
        assert!(narrow_hud.panel.x >= 0 && narrow_hud.panel.right() <= 320);
        assert!(narrow_hud.panel.y >= 0 && narrow_hud.panel.bottom() <= 240);

        // 速搜抽屉：不同匹配数下搜索栏纵向锚定不变，且光标始终落在搜索栏内部。
        let ref_search = window_picker_layout(
            composer.metrics,
            (900, 600),
            0,
            0,
            true,
            FeatureFlags::default(),
        )
        .search_rect;
        for count in [0usize, 1, 3, 7, 20] {
            let layout = window_picker_layout(
                composer.metrics,
                (900, 600),
                count,
                0,
                true,
                FeatureFlags::default(),
            );
            assert_eq!(
                layout.search_rect, ref_search,
                "picker search_rect must stay anchored for count={count}"
            );
            let (cx, cy) = window_picker_caret(composer.metrics, (900, 600), "Code", "中文");
            assert!(
                layout.search_rect.contains(cx, cy),
                "picker caret ({cx}, {cy}) must lie inside search_rect {:?} for count={count}",
                layout.search_rect
            );
        }
    }

    #[test]
    fn window_compose_into_dirty_matches_full_compose_byte_for_byte() {
        let frame = solid_frame(960, 640, [110, 130, 155, 255]);
        let composer = Composer::new(&frame).unwrap();
        let windows = [
            sample_window(
                "w1",
                "Code",
                "src-tauri/src/capture/selection/composer.rs",
                "Display 1",
                Some(PhysicalRect {
                    x: 90,
                    y: 100,
                    width: 340,
                    height: 240,
                }),
            ),
            sample_window(
                "w2",
                "Safari",
                "Cropmark Documentation",
                "Display 1",
                Some(PhysicalRect {
                    x: 470,
                    y: 140,
                    width: 360,
                    height: 260,
                }),
            ),
            sample_window(
                "w3",
                "Finder",
                "Screenshots",
                "Display 2",
                None,
            ),
        ];
        let base_scene = |cursor: (i32, i32)| Scene {
            selection: None,
            cursor,
            cursor_valid: true,
            flags: FeatureFlags {
                magnifier: false,
                ..FeatureFlags::default()
            },
            toolbar_visible: false,
            menu_open: false,
            menu_anchor: (0, 0),
            more_open: false,
            snap_highlight: None,
            snap_kind: None,
            menu_scroll: 0,
            color_format: ColorFormat::Hex,
        };

        let mut incremental = vec![0u8; frame.rgba.len()];
        let mut prev_scene: Option<Scene> = None;

        let hud = window_hud(composer.metrics, (960, 640), true, true);
        let locked_bar = window_action_bar(
            composer.metrics,
            windows[1].rect.unwrap(),
            (960, 640),
            FeatureFlags::default(),
            true,
            Some(hud.panel),
        );
        let bar_hover_pt = locked_bar.buttons[0].1.center();

        let steps: Vec<(Scene, WindowOverlay)> = vec![
            (
                base_scene((20, 20)),
                WindowOverlay {
                    windows: &windows,
                    focused: None,
                    locked: false,
                    overlap_stack: None,
                    shadow_enabled: true,
                    allow_region_switch: true,
                    picker: None,
                },
            ),
            (
                base_scene((180, 180)),
                WindowOverlay {
                    windows: &windows,
                    focused: Some(0),
                    locked: false,
                    overlap_stack: Some((1, 2)),
                    shadow_enabled: true,
                    allow_region_switch: true,
                    picker: None,
                },
            ),
            (
                base_scene((550, 220)),
                WindowOverlay {
                    windows: &windows,
                    focused: Some(1),
                    locked: false,
                    overlap_stack: None,
                    shadow_enabled: true,
                    allow_region_switch: true,
                    picker: None,
                },
            ),
            (
                base_scene(bar_hover_pt),
                WindowOverlay {
                    windows: &windows,
                    focused: Some(1),
                    locked: true,
                    overlap_stack: None,
                    shadow_enabled: true,
                    allow_region_switch: true,
                    picker: None,
                },
            ),
            (
                base_scene((550, 220)),
                WindowOverlay {
                    windows: &windows,
                    focused: Some(1),
                    locked: true,
                    overlap_stack: None,
                    shadow_enabled: false,
                    allow_region_switch: true,
                    picker: None,
                },
            ),
            (
                base_scene((480, 300)),
                WindowOverlay {
                    windows: &windows,
                    focused: Some(0),
                    locked: false,
                    overlap_stack: None,
                    shadow_enabled: false,
                    allow_region_switch: true,
                    picker: Some(WindowPickerOverlay {
                        query: "Fi".into(),
                        composition: "nd".into(),
                        filtered: vec![0, 2],
                        selected: 1,
                        scroll: 0,
                        hovered_row: Some(0),
                    }),
                },
            ),
            (
                base_scene((480, 300)),
                WindowOverlay {
                    windows: &windows,
                    focused: None,
                    locked: false,
                    overlap_stack: None,
                    shadow_enabled: false,
                    allow_region_switch: true,
                    picker: Some(WindowPickerOverlay {
                        query: "zzz-not-found".into(),
                        composition: String::new(),
                        filtered: vec![],
                        selected: 0,
                        scroll: 0,
                        hovered_row: None,
                    }),
                },
            ),
        ];

        for (idx, (scene, win_overlay)) in steps.iter().enumerate() {
            let dirty = composer.compose_into_dirty_window(
                scene,
                win_overlay,
                &mut incremental,
                prev_scene.as_ref(),
            );
            assert!(dirty.width > 0 && dirty.height > 0, "step {idx} dirty empty");
            let full = composer.compose_window(scene, win_overlay);
            // 保持逐字节精确比较，失败时只打印首个差异，避免输出两张完整位图。
            assert_eq!(incremental.len(), full.len());
            if let Some(offset) = incremental.iter().zip(&full).position(|(a, b)| a != b) {
                let pixel = offset / 4;
                let width = frame.width as usize;
                let rgba = pixel * 4..pixel * 4 + 4;
                panic!(
                    "step {idx}: pixel ({}, {}) differs: incremental {:?}, full {:?}, dirty {dirty:?}",
                    pixel % width,
                    pixel / width,
                    &incremental[rgba.clone()],
                    &full[rgba],
                );
            }
            prev_scene = Some(*scene);
        }

        // Space 切换回 Region 态再切回 Window 态：脏矩形同样保持零残影逐字节一致！
        let region_scene = Scene {
            selection: None,
            cursor: (260, 220),
            cursor_valid: true,
            flags: FeatureFlags::default(),
            toolbar_visible: false,
            menu_open: false,
            menu_anchor: (0, 0),
            more_open: false,
            snap_highlight: None,
            snap_kind: None,
            menu_scroll: 0,
            color_format: ColorFormat::Hex,
        };
        let annotations = [];
        let ann_overlay = annotation_overlay(&annotations, None, None, 0);
        composer.compose_into_dirty(
            &region_scene,
            &ann_overlay,
            &mut incremental,
            prev_scene.as_ref(),
        );
        let full_region = composer.compose_with_overlay(&region_scene, &ann_overlay);
        assert_eq!(
            incremental, full_region,
            "Window -> Region transition via compose_into_dirty must leave zero window chrome artifacts"
        );
        prev_scene = Some(region_scene);

        let back_to_win = WindowOverlay {
            windows: &windows,
            focused: Some(0),
            locked: false,
            overlap_stack: None,
            shadow_enabled: true,
            allow_region_switch: true,
            picker: None,
        };
        composer.compose_into_dirty_window(
            &steps[1].0,
            &back_to_win,
            &mut incremental,
            prev_scene.as_ref(),
        );
        let full_back = composer.compose_window(&steps[1].0, &back_to_win);
        assert_eq!(
            incremental, full_back,
            "Region -> Window transition via compose_into_dirty_window must match full compose"
        );
    }

    #[test]
    fn layered_floating_island_shortens_default_width_and_avoids_four_corners() {
        let metrics = metrics_1();
        let flags = FeatureFlags::default();
        let center_sel = PhysicalRect {
            x: 300,
            y: 200,
            width: 300,
            height: 200,
        };
        let toolbar = unified_toolbar(metrics, center_sel, (1920, 1080), flags, true).unwrap();
        // 默认主行 6 高频工具 + Undo + Pin + Save + QuickSave + Copy(2x) + Cancel + More = 14 槽 = 560px
        // (较旧版 20 槽 800px 缩短 30%)。
        assert_eq!(toolbar.panel.width, 14 * metrics.bar_button);
        assert!(toolbar.panel.width <= 560);
        for tool in AnnotationTool::PRIMARY {
            assert!(
                toolbar
                    .buttons
                    .iter()
                    .any(|(action, _)| *action == SelectionAction::Tool(tool)),
                "高频工具 {tool:?} 应在主行"
            );
        }
        for tool in AnnotationTool::MORE {
            assert!(
                toolbar.menu.contains(&SelectionAction::Tool(tool)),
                "次级工具 {tool:?} 应默认收纳进更多菜单"
            );
        }
        assert!(toolbar.menu.contains(&SelectionAction::Redo));
        assert!(toolbar.menu.contains(&SelectionAction::Delete));
        assert!(toolbar.menu.contains(&SelectionAction::Ocr));
        assert!(toolbar.menu.contains(&SelectionAction::Qr));

        // 屏幕四角极小选区:主横条、胶囊样式条与「更多」面板均自动避让落在屏内。
        let screen = (1280u32, 720u32);
        let corners = [
            PhysicalRect { x: 2, y: 2, width: 24, height: 24 },
            PhysicalRect { x: 1250, y: 2, width: 24, height: 24 },
            PhysicalRect { x: 2, y: 690, width: 24, height: 24 },
            PhysicalRect { x: 1250, y: 690, width: 24, height: 24 },
        ];
        for sel in corners {
            let bar = unified_toolbar(metrics, sel, screen, flags, true).unwrap();
            assert!(bar.panel.x >= 0 && bar.panel.y >= 0);
            assert!(bar.panel.right() <= screen.0 as i32 && bar.panel.bottom() <= screen.1 as i32);
            let strip = style_strip(metrics, bar.panel, sel, screen, AnnotationTool::Arrow)
                .expect("capsule style strip fits near corner");
            assert!(strip.panel.height < bar.panel.height);
            assert!(strip.panel.x >= 0 && strip.panel.y >= 0);
            assert!(
                strip.panel.right() <= screen.0 as i32 && strip.panel.bottom() <= screen.1 as i32
            );
            assert!(!intersects(strip.panel, bar.panel));
            assert!(!intersects(strip.panel, IntRect::from(sel)));
            let (_, more_rect) = bar
                .buttons
                .iter()
                .rev()
                .find(|(a, _)| *a == SelectionAction::More)
                .copied()
                .unwrap();
            let mp = more_panel(
                metrics,
                Some(sel),
                more_rect,
                Some(bar.panel),
                screen,
                &bar.menu,
            );
            assert!(mp.x >= 0 && mp.y >= 0);
            assert!(mp.right() <= screen.0 as i32 && mp.bottom() <= screen.1 as i32);
        }
    }

    #[test]
    fn dark_and_light_palettes_drive_floating_island_capsule_and_magnifier() {
        let frame = solid_frame(800, 500, [40, 70, 100, 255]);
        let selection = PhysicalRect {
            x: 80,
            y: 60,
            width: 300,
            height: 160,
        };
        let empty = [];
        let overlay = annotation_overlay(&empty, None, Some(AnnotationTool::Arrow), 0);
        for dark in [false, true] {
            for accent in Accent::ALL {
                let palette = Palette::new(accent, dark);
                let composer = Composer::new(&frame).unwrap().with_palette(palette);
                // 1) 工具岛 + 胶囊样式条使用 palette.elevated 与 palette.accent。
                let bar_scene = Scene {
                    selection: Some(selection),
                    cursor: (700, 450),
                    cursor_valid: true,
                    flags: no_magnifier_flags(),
                    toolbar_visible: true,
                    menu_open: false,
                    menu_anchor: (0, 0),
                    more_open: false,
                    snap_highlight: None,
                    snap_kind: None,
                    menu_scroll: 0,
                    color_format: ColorFormat::Hex,
                };
                let composed = composer.compose_with_overlay(&bar_scene, &overlay);
                let toolbar = unified_toolbar(
                    composer.metrics,
                    selection,
                    (800, 500),
                    bar_scene.flags,
                    true,
                )
                .unwrap();
                let copy_rect = toolbar
                    .buttons
                    .iter()
                    .find(|(a, _)| *a == SelectionAction::Copy)
                    .unwrap()
                    .1;
                let probe_copy = composite_pixel(
                    &composed,
                    800,
                    (copy_rect.x + 8) as u32,
                    copy_rect.center().1 as u32,
                );
                assert_eq!(probe_copy, palette.accent.to_array());
                let strip = style_strip(
                    composer.metrics,
                    toolbar.panel,
                    selection,
                    (800, 500),
                    AnnotationTool::Arrow,
                )
                .unwrap();
                let strip_bg = composite_pixel(
                    &composed,
                    800,
                    (strip.panel.x + strip.panel.height / 2) as u32,
                    (strip.panel.y + 2) as u32,
                );
                assert_eq!(strip_bg, palette.elevated.to_array());

                // 2) 圆角放大镜取色卡使用 palette.elevated、accent 中心框并绘制 C 键提示行。
                let mag_scene = Scene {
                    selection: None,
                    cursor: (200, 180),
                    cursor_valid: true,
                    flags: FeatureFlags::default(),
                    toolbar_visible: false,
                    menu_open: false,
                    menu_anchor: (0, 0),
                    more_open: false,
                    snap_highlight: None,
                    snap_kind: None,
                    menu_scroll: 0,
                    color_format: ColorFormat::Hex,
                };
                let mag_out = composer.compose(&mag_scene);
                let mag_panel = magnifier_rect((200, 180), (800, 500), 1.0);
                let layout = mag_layout(1.0);
                let px = mag_panel.x + (mag_panel.width - layout.edge) / 2;
                let py = mag_panel.y + layout.pad;
                let ox = px + layout.half * layout.block;
                let oy = py + layout.half * layout.block;
                assert_eq!(
                    composite_pixel(&mag_out, 800, ox as u32, oy as u32),
                    palette.accent.to_array()
                );
                assert_eq!(
                    composite_pixel(&mag_out, 800, (ox - 1) as u32, (oy - 1) as u32),
                    halo_for_palette(palette)
                );
                if text::ui_font().is_some() {
                    let hint_y0 = py + layout.edge + layout.gap + layout.hex_row_h + layout.row_gap;
                    let hint_y1 = (hint_y0 + layout.hint_row_h).min(mag_panel.bottom());
                    let bg = palette.elevated.to_array();
                    let mut hint_ink = 0usize;
                    for y in hint_y0..hint_y1 {
                        for x in mag_panel.x + layout.pad..mag_panel.right() - layout.pad {
                            if composite_pixel(&mag_out, 800, x as u32, y as u32) != bg {
                                hint_ink += 1;
                            }
                        }
                    }
                    assert!(
                        hint_ink > 10,
                        "C key copy hint row must render visible text (dark={dark}, accent={accent:?})"
                    );
                }
            }
        }
    }

    #[test]
    fn snap_kind_and_style_hover_keep_dirty_compose_identical_to_full() {
        let frame = solid_frame(900, 600, [48, 72, 96, 255]);
        let composer = Composer::new(&frame)
            .unwrap()
            .with_palette(Palette::new(Accent::Iris, true));
        let empty = [];
        let idle_overlay = annotation_overlay(&empty, None, None, 0);
        let snap_rect = PhysicalRect {
            x: 120,
            y: 90,
            width: 260,
            height: 180,
        };
        let s_none = Scene {
            selection: None,
            cursor: (200, 150),
            cursor_valid: true,
            flags: FeatureFlags::default(),
            toolbar_visible: false,
            menu_open: false,
            menu_anchor: (0, 0),
            more_open: false,
            snap_highlight: None,
            snap_kind: None,
            menu_scroll: 0,
            color_format: ColorFormat::Hex,
        };
        let s_control = Scene {
            snap_highlight: Some(snap_rect),
            snap_kind: Some(SnapKind::Control),
            ..s_none
        };
        let s_window = Scene {
            snap_highlight: Some(snap_rect),
            snap_kind: Some(SnapKind::Window),
            ..s_none
        };
        let mut buf = composer.dimmed.clone();
        let _ = composer.compose_into_dirty(&s_none, &idle_overlay, &mut buf, None);
        assert_eq!(buf, composer.compose_with_overlay(&s_none, &idle_overlay));

        let _ = composer.compose_into_dirty(&s_control, &idle_overlay, &mut buf, Some(&s_none));
        let full_control = composer.compose_with_overlay(&s_control, &idle_overlay);
        assert_eq!(buf, full_control);

        let _ = composer.compose_into_dirty(&s_window, &idle_overlay, &mut buf, Some(&s_control));
        let full_window = composer.compose_with_overlay(&s_window, &idle_overlay);
        assert_eq!(buf, full_window);
        assert_ne!(
            full_control, full_window,
            "window vs control smart snap highlight should differ visually"
        );

        let _ = composer.compose_into_dirty(&s_none, &idle_overlay, &mut buf, Some(&s_window));
        assert_eq!(buf, composer.compose_with_overlay(&s_none, &idle_overlay));

        // 胶囊样式条悬停与移出:局部脏矩形合成必须与整帧合成逐字节一致。
        let selection = PhysicalRect {
            x: 120,
            y: 80,
            width: 360,
            height: 200,
        };
        let arrow_overlay = annotation_overlay(&empty, None, Some(AnnotationTool::Arrow), 0);
        let toolbar = unified_toolbar(
            composer.metrics,
            selection,
            (900, 600),
            no_magnifier_flags(),
            true,
        )
        .unwrap();
        let strip = style_strip(
            composer.metrics,
            toolbar.panel,
            selection,
            (900, 600),
            AnnotationTool::Arrow,
        )
        .unwrap();
        let chip_center = strip.chips[1].1.center();
        let s_bar = Scene {
            selection: Some(selection),
            cursor: (20, 20),
            cursor_valid: true,
            flags: no_magnifier_flags(),
            toolbar_visible: true,
            menu_open: false,
            menu_anchor: (0, 0),
            more_open: false,
            snap_highlight: None,
            snap_kind: None,
            menu_scroll: 0,
            color_format: ColorFormat::Hex,
        };
        let s_chip_hover = Scene {
            cursor: chip_center,
            ..s_bar
        };
        let _ = composer.compose_into_dirty(&s_bar, &arrow_overlay, &mut buf, None);
        assert_eq!(buf, composer.compose_with_overlay(&s_bar, &arrow_overlay));
        let _ = composer.compose_into_dirty(&s_chip_hover, &arrow_overlay, &mut buf, Some(&s_bar));
        let full_hover = composer.compose_with_overlay(&s_chip_hover, &arrow_overlay);
        assert_eq!(buf, full_hover);
        assert_ne!(
            full_hover,
            composer.compose_with_overlay(&s_bar, &arrow_overlay),
            "hovering a style capsule chip must render hover feedback"
        );
        let _ = composer.compose_into_dirty(&s_bar, &arrow_overlay, &mut buf, Some(&s_chip_hover));
        assert_eq!(buf, composer.compose_with_overlay(&s_bar, &arrow_overlay));
    }

    #[test]
    fn tooltip_and_menu_include_shortcut_hints() {
        assert_eq!(
            action_shortcut(SelectionAction::Tool(AnnotationTool::Rect)).as_deref(),
            Some("R")
        );
        assert_eq!(
            action_shortcut(SelectionAction::Tool(AnnotationTool::Bubble)).as_deref(),
            Some("C")
        );
        assert_eq!(
            action_shortcut(SelectionAction::Copy),
            Some(format!("{MOD_LABEL}+C"))
        );
        assert_eq!(
            action_shortcut(SelectionAction::Save),
            Some(format!("{MOD_LABEL}+S"))
        );
        assert_eq!(
            action_shortcut(SelectionAction::QuickSave),
            Some(format!("{MOD_LABEL}+Shift+S"))
        );
        let capture_list = capture_actions(FeatureFlags::default());
        assert!(capture_list.contains(&SelectionAction::QuickSave));
        assert_eq!(
            action_shortcut(SelectionAction::Undo),
            Some(format!("{MOD_LABEL}+Z"))
        );
        assert_eq!(
            action_shortcut(SelectionAction::Redo),
            Some(format!("{MOD_LABEL}+Y"))
        );
        assert_eq!(action_shortcut(SelectionAction::Cancel).as_deref(), Some("Esc"));
        assert!(tooltip_label(SelectionAction::Tool(AnnotationTool::Arrow)).contains("A"));
        assert_eq!(action_label(SelectionAction::More), i18n::t("selection.toolbar.more"));
        let metrics = metrics_1();
        let plain = [SelectionAction::Ocr, SelectionAction::Qr];
        let with_keys = [SelectionAction::Ocr, SelectionAction::Qr, SelectionAction::Redo];
        assert!(
            menu_row_width(metrics, &with_keys) > menu_row_width(metrics, &plain),
            "menu row width should reserve space for right-aligned shortcut hints"
        );
    }

    #[test]
    fn color_format_and_rgb_to_hsl_produce_accurate_readouts() {
        assert_eq!(rgb_to_hsl(255, 0, 0), (0, 100, 50));
        assert_eq!(rgb_to_hsl(0, 255, 0), (120, 100, 50));
        assert_eq!(rgb_to_hsl(0, 0, 255), (240, 100, 50));
        assert_eq!(rgb_to_hsl(128, 128, 128), (0, 0, 50));
        let teal = [0x2D, 0xD4, 0xBF, 255];
        assert_eq!(format_color(teal, ColorFormat::Hex), "#2DD4BF");
        assert_eq!(format_color(teal, ColorFormat::Rgb), "rgb(45, 212, 191)");
        assert_eq!(format_color(teal, ColorFormat::Hsl), "hsl(172, 66%, 50%)");
    }

    #[test]
    fn style_bar_aligns_seven_colors_and_localized_sticker_labels() {
        assert_eq!(STYLE_COLORS.len(), 7);
        assert!(STYLE_COLORS.contains(&"#7c3aed"));
        assert!(STYLE_COLORS.contains(&"#ffffff"));
        for (id, _) in crate::annotate::stickers::STICKERS {
            let label = style_chip_label(StyleChip::Sticker(id));
            assert_eq!(label, crate::ui::annotation::registry::sticker_label(id));
            assert!(!label.trim().is_empty());
        }
    }

    #[test]
    fn magnifier_redraws_when_color_format_changes_in_dirty_path() {
        let frame = solid_frame(400, 300, [45, 212, 191, 255]);
        let composer = Composer::new(&frame).unwrap();
        let hex_scene = Scene {
            selection: None,
            cursor: (120, 100),
            cursor_valid: true,
            flags: FeatureFlags::default(),
            toolbar_visible: false,
            menu_open: false,
            menu_anchor: (0, 0),
            more_open: false,
            snap_highlight: None,
            snap_kind: None,
            menu_scroll: 0,
            color_format: ColorFormat::Hex,
        };
        let hsl_scene = Scene {
            color_format: ColorFormat::Hsl,
            ..hex_scene
        };
        let empty: Vec<Annotation> = Vec::new();
        let overlay = annotation_overlay(&empty, None, None, 0);
        let mut buf = composer.compose_with_overlay(&hex_scene, &overlay);
        let full_hsl = composer.compose_with_overlay(&hsl_scene, &overlay);
        let dirty = composer.compose_into_dirty(&hsl_scene, &overlay, &mut buf, Some(&hex_scene));
        assert!(!dirty.is_empty());
        assert_eq!(buf, full_hsl, "dirty compose must match full compose after format cycle");
    }

    #[test]
    fn size_badge_width_stays_stable_across_narrow_and_wide_digits() {
        let composer = Composer::new(&solid_frame(800, 600, [40, 40, 40, 255])).unwrap();
        let narrow = PhysicalRect {
            x: 11,
            y: 11,
            width: 111,
            height: 111,
        };
        let wide = PhysicalRect {
            x: 88,
            y: 88,
            width: 888,
            height: 888,
        };
        if let (Some((_, a)), Some((_, b))) = (
            composer.size_badge_layout(narrow, (700, 500), None, 0, None),
            composer.size_badge_layout(wide, (700, 500), None, 0, None),
        ) {
            assert_eq!(a.width, b.width, "tabular digits keep badge width stable");
        }
        if let Some((label, _)) =
            composer.size_badge_layout(narrow, (700, 500), None, 0, Some(SnapKind::Control))
        {
            assert!(label.contains(&i18n::t("selection.snap.control")));
        }
        if let Some((label, _)) =
            composer.size_badge_layout(narrow, (700, 500), None, 0, Some(SnapKind::Window))
        {
            assert!(label.contains(&i18n::t("selection.snap.window")));
        }
    }

    #[test]
    fn wayland_dirty_rect_mapping_matches_exact_sampled_pixels_across_scales() {
        // 1:1 透传与越界钳制。
        assert_eq!(
            map_frame_dirty_to_surface(
                IntRect {
                    x: 12,
                    y: 34,
                    width: 56,
                    height: 78,
                },
                (1920, 1080),
                (1920, 1080)
            ),
            IntRect {
                x: 12,
                y: 34,
                width: 56,
                height: 78,
            }
        );
        assert_eq!(
            map_frame_dirty_to_surface(
                IntRect {
                    x: -10,
                    y: -5,
                    width: 20,
                    height: 15,
                },
                (100, 80),
                (100, 80)
            ),
            IntRect {
                x: 0,
                y: 0,
                width: 10,
                height: 10,
            }
        );
        // 空脏区或零尺寸返回空矩形。
        assert!(map_frame_dirty_to_surface(
            IntRect {
                x: 5,
                y: 5,
                width: 0,
                height: 10,
            },
            (100, 100),
            (50, 50)
        )
        .is_empty());
        assert!(map_frame_dirty_to_surface(
            IntRect {
                x: 0,
                y: 0,
                width: 10,
                height: 10,
            },
            (0, 100),
            (50, 50)
        )
        .is_empty());

        // 首帧/尺寸变化强制全量刷新。
        assert_eq!(
            plan_surface_dirty_rect(
                IntRect {
                    x: 4,
                    y: 4,
                    width: 2,
                    height: 2,
                },
                (100, 80),
                (50, 40),
                true
            ),
            IntRect {
                x: 0,
                y: 0,
                width: 50,
                height: 40,
            }
        );

        // 穷举降采样/升采样/非整数比例，验证映射出的表面矩形与实际采样到脏帧像素的集合完全一致。
        for &(frame_size, surface_size) in &[
            ((8u32, 6u32), (4u32, 3u32)),
            ((7, 5), (4, 3)),
            ((3, 4), (7, 9)),
            ((5, 5), (5, 5)),
        ] {
            let (fw, fh) = frame_size;
            let (sw, sh) = surface_size;
            for fx0 in 0..fw as i32 {
                for fx1 in (fx0 + 1)..=fw as i32 {
                    for fy0 in 0..fh as i32 {
                        for fy1 in (fy0 + 1)..=fh as i32 {
                            let dirty = IntRect {
                                x: fx0,
                                y: fy0,
                                width: fx1 - fx0,
                                height: fy1 - fy0,
                            };
                            let mapped = map_frame_dirty_to_surface(dirty, frame_size, surface_size);
                            for sy in 0..sh as i32 {
                                let fy = (u64::from(sy as u32) * u64::from(fh) / u64::from(sh))
                                    as i32;
                                for sx in 0..sw as i32 {
                                    let fx = (u64::from(sx as u32) * u64::from(fw) / u64::from(sw))
                                        as i32;
                                    let sampled_dirty = dirty.contains(fx, fy);
                                    assert_eq!(
                                        mapped.contains(sx, sy),
                                        sampled_dirty,
                                        "mismatch at surface ({sx},{sy}) -> frame ({fx},{fy}) for dirty {dirty:?} ({frame_size:?} -> {surface_size:?}), mapped={mapped:?}"
                                    );
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn wayland_incremental_repack_touches_only_dirty_rect_and_matches_full_repack() {
        for &(frame_size, surface_size, frame_dirty) in &[
            (
                (16u32, 12u32),
                (16u32, 12u32),
                IntRect {
                    x: 4,
                    y: 3,
                    width: 6,
                    height: 5,
                },
            ),
            (
                (16u32, 12u32),
                (10u32, 8u32),
                IntRect {
                    x: 3,
                    y: 2,
                    width: 7,
                    height: 6,
                },
            ),
            (
                (8u32, 6u32),
                (15u32, 11u32),
                IntRect {
                    x: 2,
                    y: 1,
                    width: 3,
                    height: 3,
                },
            ),
        ] {
            let (fw, fh) = frame_size;
            let (sw, sh) = surface_size;
            let mut frame_rgba = vec![0u8; fw as usize * fh as usize * 4];
            for y in 0..fh {
                for x in 0..fw {
                    let i = ((y * fw + x) * 4) as usize;
                    frame_rgba[i] = (x * 13) as u8;
                    frame_rgba[i + 1] = (y * 19) as u8;
                    frame_rgba[i + 2] = ((x + y) * 7) as u8;
                    frame_rgba[i + 3] = 255;
                }
            }

            let full_surface = plan_surface_dirty_rect(frame_dirty, frame_size, surface_size, true);
            let mut present_bgra = vec![0u8; sw as usize * sh as usize * 4];
            pack_rgba_to_argb8888_rect(
                &frame_rgba,
                frame_size,
                &mut present_bgra,
                surface_size,
                full_surface,
            );
            let mut shm_canvas = present_bgra.clone();

            // 仅修改 frame_dirty 内的帧像素。
            for y in frame_dirty.y..frame_dirty.bottom() {
                for x in frame_dirty.x..frame_dirty.right() {
                    let i = ((y as u32 * fw + x as u32) * 4) as usize;
                    frame_rgba[i] = 220;
                    frame_rgba[i + 1] = 110;
                    frame_rgba[i + 2] = 45;
                    frame_rgba[i + 3] = 250;
                }
            }

            // 1) 哨兵测试：向脏矩形外写入哨兵字节，证明增量打包与局部复制绝不扫脏区外像素。
            let surface_dirty =
                plan_surface_dirty_rect(frame_dirty, frame_size, surface_size, false);
            assert!(!surface_dirty.is_empty());
            let mut sentinel_bgra = vec![0xAAu8; sw as usize * sh as usize * 4];
            let mut sentinel_shm = vec![0x55u8; sw as usize * sh as usize * 4];
            pack_rgba_to_argb8888_rect(
                &frame_rgba,
                frame_size,
                &mut sentinel_bgra,
                surface_size,
                surface_dirty,
            );
            copy_surface_rect(&sentinel_bgra, &mut sentinel_shm, surface_size, surface_dirty);
            for sy in 0..sh as i32 {
                for sx in 0..sw as i32 {
                    let idx = ((sy as u32 * sw + sx as u32) * 4) as usize;
                    if !surface_dirty.contains(sx, sy) {
                        assert_eq!(&sentinel_bgra[idx..idx + 4], &[0xAA; 4]);
                        assert_eq!(&sentinel_shm[idx..idx + 4], &[0x55; 4]);
                    } else {
                        assert_eq!(&sentinel_shm[idx..idx + 4], &sentinel_bgra[idx..idx + 4]);
                    }
                }
            }

            // 2) 等价性测试：增量更新结果必须与整帧全量重打包逐字节一致。
            pack_rgba_to_argb8888_rect(
                &frame_rgba,
                frame_size,
                &mut present_bgra,
                surface_size,
                surface_dirty,
            );
            copy_surface_rect(&present_bgra, &mut shm_canvas, surface_size, surface_dirty);

            let mut expected_full = vec![0u8; sw as usize * sh as usize * 4];
            pack_rgba_to_argb8888_rect(
                &frame_rgba,
                frame_size,
                &mut expected_full,
                surface_size,
                full_surface,
            );
            assert_eq!(present_bgra, expected_full);
            assert_eq!(shm_canvas, expected_full);
        }
    }

    #[test]
    fn wayland_composer_dirty_rect_pipeline_matches_full_compose_and_avoids_full_damage() {
        let frame = solid_frame(320, 240, [48, 92, 160, 255]);
        let composer = Composer::new(&frame).unwrap();
        let scene_a = Scene {
            selection: None,
            cursor: (60, 60),
            cursor_valid: true,
            flags: FeatureFlags::default(),
            toolbar_visible: false,
            menu_open: false,
            menu_anchor: (0, 0),
            more_open: false,
            snap_highlight: None,
            snap_kind: None,
            menu_scroll: 0,
            color_format: ColorFormat::Hex,
        };
        let scene_b = Scene {
            cursor: (72, 68),
            ..scene_a
        };
        let empty: Vec<Annotation> = Vec::new();
        let overlay = annotation_overlay(&empty, None, None, 0);

        let frame_size = composer.size();
        let surface_size = (240, 180);
        let mut scratch = vec![0u8; frame_size.0 as usize * frame_size.1 as usize * 4];
        let mut present_bgra = vec![0u8; surface_size.0 as usize * surface_size.1 as usize * 4];

        // 首帧全量呈现。
        let first_dirty = composer.compose_into_dirty(&scene_a, &overlay, &mut scratch, None);
        let first_surface =
            plan_surface_dirty_rect(first_dirty, frame_size, surface_size, true);
        pack_rgba_to_argb8888_rect(
            &scratch,
            frame_size,
            &mut present_bgra,
            surface_size,
            first_surface,
        );

        // 光标微移：增量脏区必须严格小于全屏，且呈现结果与全量合成逐字节一致。
        let second_dirty =
            composer.compose_into_dirty(&scene_b, &overlay, &mut scratch, Some(&scene_a));
        let second_surface =
            plan_surface_dirty_rect(second_dirty, frame_size, surface_size, false);
        assert!(!second_surface.is_empty());
        assert!(
            second_surface.width < surface_size.0 as i32
                || second_surface.height < surface_size.1 as i32,
            "cursor move should damage only a sub-rect, got {second_surface:?}"
        );
        pack_rgba_to_argb8888_rect(
            &scratch,
            frame_size,
            &mut present_bgra,
            surface_size,
            second_surface,
        );

        let full_rgba = composer.compose_with_overlay(&scene_b, &overlay);
        let mut expected_bgra = vec![0u8; surface_size.0 as usize * surface_size.1 as usize * 4];
        pack_rgba_to_argb8888_rect(
            &full_rgba,
            frame_size,
            &mut expected_bgra,
            surface_size,
            IntRect {
                x: 0,
                y: 0,
                width: surface_size.0 as i32,
                height: surface_size.1 as i32,
            },
        );
        assert_eq!(present_bgra, expected_bgra);
    }
}
