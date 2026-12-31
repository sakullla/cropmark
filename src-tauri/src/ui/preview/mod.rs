//! 原生预览/标注编辑器（R4/R6/R11）。
//!
//! 会话状态与像素在 `crate::capture::session`，标注模型在
//! `ui::annotation`，OCR/二维码面板在 `ui::ocr`/`ui::qr`。本模块负责画布、
//! 裁剪/旋转/缩放/平移、工具条、图片区域交互与把用户动作转成
//! [`PreviewCommand`]；保存/复制/贴图/变换与识别由运行时执行。
//!
//! 画布上的标注是 egui 即时绘制，导出仍调用 `crate::annotate::rasterize`，
//! 因此复制/保存与所见同源。

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use egui::{
    Align2, Color32, CornerRadius, CursorIcon, Frame as EguiFrame, Id, Key, Modifiers, Pos2, Rect,
    RichText, Sense, Stroke, StrokeKind, Ui, Vec2,
};

use crate::annotate::{Annotation, FrameTransform};
use crate::capture::buffer::Frame;
use crate::hotkeys::CaptureMode;
use crate::i18n;
use crate::settings::{
    AnnotationDefaults, ExportQuality, ExportSettings, PreviewWheelMode, RegionTools,
    StoredSettings,
};
use crate::ui::design::{self, BadgeTone, BEAUTIFY_PRESETS};
use crate::ui::theme::Palette;

use super::annotation::{
    annotation_toolbar_ui, paint_annotations_with_options, style_panel_ui, AnnotationEditor,
    AnnotationStyle, FrameView, PointerFlow, ResizeHandle, ToolId,
};
use super::ocr::{OcrOutcome, OcrPanel, OcrState};
use super::qr::{QrOutcome, QrPanel, QrState};

#[cfg(test)]
mod tests;

/// 缩放档位（1 图像像素 = N 屏幕点）。
pub const ZOOM_STEPS: [f32; 11] = [0.1, 0.25, 0.5, 0.75, 1.0, 1.5, 2.0, 3.0, 4.0, 6.0, 8.0];
/// 与 Rust `session::MIN_CROP_EDGE` 一致的最小裁剪边长（物理像素）。
pub const MIN_CROP_EDGE: u32 = 8;
/// R2/ADR-2: 单画布叠图数量上限，避免多张大图叠加导致显存/内存峰值失控。
pub const MAX_OVERLAY_IMAGES: usize = 8;
/// R2/ADR-2: 单张叠图最长边分辨率上限，超限时等比降采样。
pub const MAX_OVERLAY_EDGE: u32 = 4096;
/// R2/ADR-2: 统一线性撤销/重做时间轴步数上限。
const PREVIEW_HISTORY_LIMIT: usize = 128;
const STATUS_HIDE: Duration = Duration::from_millis(3_600);
/// 右侧统一可折叠检视器宽度（美化 / OCR / 二维码）。
pub const INSPECTOR_WIDTH: f32 = 320.0;

/// 右侧统一检视器的当前页签。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InspectorTab {
    Beautify,
    Ocr,
    Qr,
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum ZoomMode {
    #[default]
    Fit,
    Manual(f32),
}

/// 导入预览的数据快照（由运行时从 `session::preview_snapshot` 取出）。
#[derive(Debug, Clone)]
pub struct PreviewInput {
    pub frame: Frame,
    pub annotations: Vec<Annotation>,
    pub writeback: Option<String>,
    pub mode: CaptureMode,
    pub long_capture: bool,
    /// 会话复制状态码（0=未自动复制，1=已复制，2=失败）。
    pub copy_state: u32,
    /// 会话代际：同一代际重复唤出不重载，避免丢掉正在编辑的标注。
    pub generation: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Notice {
    text: String,
    error: bool,
    until: Option<Instant>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CropHandle {
    Nw,
    N,
    Ne,
    E,
    Se,
    S,
    Sw,
    W,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum CropDragMode {
    Create {
        anchor: (f64, f64),
    },
    Move {
        grab: (f64, f64),
        orig: (f64, f64, f64, f64),
    },
    Resize {
        handle: CropHandle,
        orig: (f64, f64, f64, f64),
    },
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct CropState {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
    drag: Option<CropDragMode>,
}

impl CropState {
    fn from_bounds(x: f64, y: f64, width: f64, height: f64) -> Self {
        Self {
            x,
            y,
            width: width.max(0.0),
            height: height.max(0.0),
            drag: None,
        }
    }

    fn rect(&self) -> (f64, f64, f64, f64) {
        (self.x, self.y, self.width, self.height)
    }

    fn handle_points(&self) -> [(CropHandle, (f64, f64)); 8] {
        let x0 = self.x;
        let y0 = self.y;
        let x1 = self.x + self.width;
        let y1 = self.y + self.height;
        let mx = (x0 + x1) * 0.5;
        let my = (y0 + y1) * 0.5;
        [
            (CropHandle::Nw, (x0, y0)),
            (CropHandle::N, (mx, y0)),
            (CropHandle::Ne, (x1, y0)),
            (CropHandle::E, (x1, my)),
            (CropHandle::Se, (x1, y1)),
            (CropHandle::S, (mx, y1)),
            (CropHandle::Sw, (x0, y1)),
            (CropHandle::W, (x0, my)),
        ]
    }

    fn hit_handle(&self, x: f64, y: f64, tol: f64) -> Option<CropHandle> {
        let tol = tol.max(6.0);
        self.handle_points()
            .into_iter()
            .filter_map(|(handle, (hx, hy))| {
                let dist = (x - hx).hypot(y - hy);
                (dist <= tol).then_some((handle, dist))
            })
            .min_by(|(_, a), (_, b)| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal))
            .map(|(handle, _)| handle)
    }

    fn contains(&self, x: f64, y: f64) -> bool {
        x >= self.x && x <= self.x + self.width && y >= self.y && y <= self.y + self.height
    }

    fn begin_drag(&mut self, x: f64, y: f64, tol: f64, frame: (f64, f64)) {
        let x = x.clamp(0.0, frame.0.max(0.0));
        let y = y.clamp(0.0, frame.1.max(0.0));
        let orig = self.rect();
        if let Some(handle) = self.hit_handle(x, y, tol) {
            self.drag = Some(CropDragMode::Resize { handle, orig });
        } else if self.contains(x, y) {
            self.drag = Some(CropDragMode::Move {
                grab: (x, y),
                orig,
            });
        } else {
            self.x = x;
            self.y = y;
            self.width = 0.0;
            self.height = 0.0;
            self.drag = Some(CropDragMode::Create { anchor: (x, y) });
        }
    }

    fn update_drag(&mut self, x: f64, y: f64, shift: bool, frame: (f64, f64)) {
        let fw = frame.0.max(0.0);
        let fh = frame.1.max(0.0);
        let x = x.clamp(0.0, fw);
        let y = y.clamp(0.0, fh);
        let Some(mode) = self.drag else {
            return;
        };
        let min_edge = f64::from(MIN_CROP_EDGE).min(fw.min(fh));
        match mode {
            CropDragMode::Create { anchor } => {
                let (tx, ty) = if shift {
                    crop_square_point(anchor, (x, y), (fw, fh))
                } else {
                    (x, y)
                };
                self.x = anchor.0.min(tx);
                self.y = anchor.1.min(ty);
                self.width = (tx - anchor.0).abs();
                self.height = (ty - anchor.1).abs();
            }
            CropDragMode::Move { grab, orig } => {
                let dx = x - grab.0;
                let dy = y - grab.1;
                self.x = (orig.0 + dx).clamp(0.0, (fw - orig.2).max(0.0));
                self.y = (orig.1 + dy).clamp(0.0, (fh - orig.3).max(0.0));
                self.width = orig.2;
                self.height = orig.3;
            }
            CropDragMode::Resize { handle, orig } => {
                let (ox0, oy0, ow, oh) = orig;
                let ox1 = ox0 + ow;
                let oy1 = oy0 + oh;
                match handle {
                    CropHandle::N => {
                        let ny0 = y.min(oy1 - min_edge).max(0.0);
                        self.x = ox0;
                        self.y = ny0;
                        self.width = ow;
                        self.height = oy1 - ny0;
                    }
                    CropHandle::S => {
                        let ny1 = y.max(oy0 + min_edge).min(fh);
                        self.x = ox0;
                        self.y = oy0;
                        self.width = ow;
                        self.height = ny1 - oy0;
                    }
                    CropHandle::W => {
                        let nx0 = x.min(ox1 - min_edge).max(0.0);
                        self.x = nx0;
                        self.y = oy0;
                        self.width = ox1 - nx0;
                        self.height = oh;
                    }
                    CropHandle::E => {
                        let nx1 = x.max(ox0 + min_edge).min(fw);
                        self.x = ox0;
                        self.y = oy0;
                        self.width = nx1 - ox0;
                        self.height = oh;
                    }
                    CropHandle::Nw | CropHandle::Ne | CropHandle::Se | CropHandle::Sw => {
                        let anchor = match handle {
                            CropHandle::Nw => (ox1, oy1),
                            CropHandle::Ne => (ox0, oy1),
                            CropHandle::Se => (ox0, oy0),
                            CropHandle::Sw => (ox1, oy0),
                            _ => unreachable!(),
                        };
                        let (tx, ty) = if shift {
                            crop_square_point(anchor, (x, y), (fw, fh))
                        } else {
                            (x, y)
                        };
                        let nx0 = anchor.0.min(tx);
                        let ny0 = anchor.1.min(ty);
                        let nw = (anchor.0 - tx).abs().max(min_edge);
                        let nh = (anchor.1 - ty).abs().max(min_edge);
                        self.x = nx0.clamp(0.0, (fw - nw).max(0.0));
                        self.y = ny0.clamp(0.0, (fh - nh).max(0.0));
                        self.width = nw.min(fw);
                        self.height = nh.min(fh);
                    }
                }
            }
        }
    }

    fn end_drag(&mut self) {
        self.drag = None;
    }

    fn cursor_for(handle: CropHandle) -> CursorIcon {
        match handle {
            CropHandle::Nw | CropHandle::Se => CursorIcon::ResizeNwSe,
            CropHandle::Ne | CropHandle::Sw => CursorIcon::ResizeNeSw,
            CropHandle::N | CropHandle::S => CursorIcon::ResizeVertical,
            CropHandle::E | CropHandle::W => CursorIcon::ResizeHorizontal,
        }
    }
}

fn crop_square_point(anchor: (f64, f64), target: (f64, f64), frame: (f64, f64)) -> (f64, f64) {
    let dx = target.0 - anchor.0;
    let dy = target.1 - anchor.1;
    let sx = if dx < 0.0 { -1.0 } else { 1.0 };
    let sy = if dy < 0.0 { -1.0 } else { 1.0 };
    let max_x = if sx < 0.0 {
        anchor.0
    } else {
        (frame.0 - anchor.0).max(0.0)
    };
    let max_y = if sy < 0.0 {
        anchor.1
    } else {
        (frame.1 - anchor.1).max(0.0)
    };
    let side = dx.abs().max(dy.abs()).min(max_x.min(max_y));
    (anchor.0 + sx * side, anchor.1 + sy * side)
}

/// R2: 预览画布叠图对象（粘贴/导入第二张图片作为可拖动缩放叠层，导出时合成到主图）。
#[derive(Debug, Clone)]
pub struct OverlayImage {
    pub id: u64,
    pub frame: Arc<Frame>,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

type OverlayKey = Vec<(u64, usize, u64, u64, u64, u64)>;

fn overlay_key(overlays: &[OverlayImage]) -> OverlayKey {
    overlays
        .iter()
        .map(|o| {
            (
                o.id,
                Arc::as_ptr(&o.frame) as usize,
                o.x.to_bits(),
                o.y.to_bits(),
                o.width.to_bits(),
                o.height.to_bits(),
            )
        })
        .collect()
}

impl PartialEq for OverlayImage {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
            && (self.x - other.x).abs() < 1e-6
            && (self.y - other.y).abs() < 1e-6
            && (self.width - other.width).abs() < 1e-6
            && (self.height - other.height).abs() < 1e-6
            && (Arc::ptr_eq(&self.frame, &other.frame)
                || (self.frame.width == other.frame.width
                    && self.frame.height == other.frame.height
                    && self.frame.rgba == other.frame.rgba))
    }
}

impl OverlayImage {
    fn handle_points(&self) -> [(OverlayHandle, (f64, f64)); 4] {
        [
            (OverlayHandle::Nw, (self.x, self.y)),
            (OverlayHandle::Ne, (self.x + self.width, self.y)),
            (
                OverlayHandle::Se,
                (self.x + self.width, self.y + self.height),
            ),
            (OverlayHandle::Sw, (self.x, self.y + self.height)),
        ]
    }

    fn hit_handle(&self, x: f64, y: f64, tol: f64) -> Option<OverlayHandle> {
        let tol = tol.max(6.0);
        self.handle_points()
            .into_iter()
            .filter_map(|(h, (hx, hy))| {
                let d = (x - hx).hypot(y - hy);
                (d <= tol).then_some((h, d))
            })
            .min_by(|(_, a), (_, b)| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal))
            .map(|(h, _)| h)
    }

    fn contains(&self, x: f64, y: f64) -> bool {
        x >= self.x && x <= self.x + self.width && y >= self.y && y <= self.y + self.height
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OverlayHandle {
    Nw,
    Ne,
    Se,
    Sw,
}

#[derive(Debug, Clone)]
enum OverlayDragMode {
    Move {
        index: usize,
        grab: (f64, f64),
        before: Vec<OverlayImage>,
        orig_pos: (f64, f64),
        moved: bool,
    },
    Resize {
        index: usize,
        handle: OverlayHandle,
        before: Vec<OverlayImage>,
        orig: (f64, f64, f64, f64),
        resized: bool,
    },
}

/// R2: 将预览画布叠图按顺序源上覆（source-over）合成到主图帧，供复制/保存/贴图/拖出共用。
pub fn composite_overlays(base: &Frame, overlays: &[OverlayImage]) -> Frame {
    if overlays.is_empty() || base.width == 0 || base.height == 0 {
        return base.clone();
    }
    let mut out = base.clone();
    let bw = out.width as i64;
    let bh = out.height as i64;
    for overlay in overlays {
        let target_w = overlay.width.round().clamp(1.0, MAX_OVERLAY_EDGE as f64) as u32;
        let target_h = overlay.height.round().clamp(1.0, MAX_OVERLAY_EDGE as f64) as u32;
        let Some(src_img) = image::RgbaImage::from_raw(
            overlay.frame.width,
            overlay.frame.height,
            overlay.frame.rgba.clone(),
        ) else {
            continue;
        };
        let resized = if target_w == overlay.frame.width && target_h == overlay.frame.height {
            src_img
        } else {
            let filter = if target_w < overlay.frame.width || target_h < overlay.frame.height {
                image::imageops::FilterType::Lanczos3
            } else {
                image::imageops::FilterType::Triangle
            };
            image::imageops::resize(&src_img, target_w, target_h, filter)
        };
        let ox = overlay.x.round() as i64;
        let oy = overlay.y.round() as i64;
        let src_raw = resized.as_raw();
        let x0 = ox.max(0);
        let y0 = oy.max(0);
        let x1 = (ox + i64::from(target_w)).min(bw);
        let y1 = (oy + i64::from(target_h)).min(bh);
        if x1 <= x0 || y1 <= y0 {
            continue;
        }
        for dy in y0..y1 {
            let sy = (dy - oy) as usize;
            let dst_row = (dy as usize) * (out.width as usize) * 4;
            let src_row = sy * (target_w as usize) * 4;
            for dx in x0..x1 {
                let sx = (dx - ox) as usize;
                let s_idx = src_row + sx * 4;
                let sa = src_raw[s_idx + 3];
                if sa == 0 {
                    continue;
                }
                let d_idx = dst_row + (dx as usize) * 4;
                if sa == 255 {
                    out.rgba[d_idx..d_idx + 4].copy_from_slice(&src_raw[s_idx..s_idx + 4]);
                } else {
                    let a = f32::from(sa) / 255.0;
                    let inv = 1.0 - a;
                    for c in 0..3 {
                        let blended =
                            f32::from(src_raw[s_idx + c]) * a + f32::from(out.rgba[d_idx + c]) * inv;
                        out.rgba[d_idx + c] = blended.round().clamp(0.0, 255.0) as u8;
                    }
                    let da = f32::from(out.rgba[d_idx + 3]) / 255.0;
                    let out_a = (a + da * inv).clamp(0.0, 1.0);
                    out.rgba[d_idx + 3] = (out_a * 255.0).round() as u8;
                }
            }
        }
    }
    out
}

fn clamp_overlay_frame(frame: Frame) -> Frame {
    let max_dim = frame.width.max(frame.height);
    if max_dim <= MAX_OVERLAY_EDGE || frame.width == 0 || frame.height == 0 {
        return frame;
    }
    let ratio = f64::from(MAX_OVERLAY_EDGE) / f64::from(max_dim);
    let tw = ((f64::from(frame.width) * ratio).round() as u32).max(1);
    let th = ((f64::from(frame.height) * ratio).round() as u32).max(1);
    let Some(img) = image::RgbaImage::from_raw(frame.width, frame.height, frame.rgba.clone())
    else {
        return frame;
    };
    let resized = image::imageops::resize(&img, tw, th, image::imageops::FilterType::Lanczos3);
    Frame {
        width: tw,
        height: th,
        rgba: resized.into_raw(),
        scale: frame.scale,
    }
}

fn transform_overlays(
    overlays: &[OverlayImage],
    transform: FrameTransform,
    new_w: u32,
    new_h: u32,
) -> Vec<OverlayImage> {
    let max_w = f64::from(new_w);
    let max_h = f64::from(new_h);
    let is_crop = matches!(transform, FrameTransform::Crop { .. });
    let mut out = Vec::with_capacity(overlays.len());
    for item in overlays {
        let (nx, ny, nw, nh) = transform.map_bounds(item.x, item.y, item.width, item.height);
        if is_crop && (nx + nw <= 0.0 || ny + nh <= 0.0 || nx >= max_w || ny >= max_h) {
            continue;
        }
        let next_frame = match transform {
            FrameTransform::RotateCw { .. } => {
                Arc::new(crate::capture::buffer::rotate_frame_cw(&item.frame))
            }
            FrameTransform::RotateCcw { .. } => {
                Arc::new(crate::capture::buffer::rotate_frame_ccw(&item.frame))
            }
            FrameTransform::FlipHorizontal { .. } => {
                Arc::new(crate::capture::buffer::flip_frame_horizontal(&item.frame))
            }
            FrameTransform::FlipVertical { .. } => {
                Arc::new(crate::capture::buffer::flip_frame_vertical(&item.frame))
            }
            FrameTransform::Crop { .. } => Arc::clone(&item.frame),
        };
        out.push(OverlayImage {
            id: item.id,
            frame: next_frame,
            x: nx,
            y: ny,
            width: nw.max(1.0),
            height: nh.max(1.0),
        });
    }
    out
}

/// R2/ADR-2: 预览统一线性撤销/重做条目，涵盖标注、叠图与几何变换（旋转/翻转/裁剪）。
#[derive(Debug, Clone)]
enum PreviewHistoryEntry {
    Annotations {
        before: Vec<Annotation>,
        after: Vec<Annotation>,
    },
    Overlays {
        before: Vec<OverlayImage>,
        after: Vec<OverlayImage>,
    },
    Transform(Box<TransformHistorySnapshot>),
}

#[derive(Debug, Clone)]
struct TransformHistorySnapshot {
    forward: FrameTransform,
    inverse: FrameTransform,
    frame_before: Arc<Frame>,
    frame_after: Arc<Frame>,
    annotations_before: Vec<Annotation>,
    annotations_after: Vec<Annotation>,
    overlays_before: Vec<OverlayImage>,
    overlays_after: Vec<OverlayImage>,
    ocr_before: Option<crate::ocr::OcrDocument>,
    ocr_sensitive_before: Vec<crate::ocr::redact::SensitiveHit>,
    qr_before: (QrState, Vec<crate::qr::QrCode>, Option<String>),
    ocr_after: Option<crate::ocr::OcrDocument>,
    ocr_sensitive_after: Vec<crate::ocr::redact::SensitiveHit>,
    qr_after: (QrState, Vec<crate::qr::QrCode>, Option<String>),
}

/// 统计统一撤销栈中几何变换快照持有的唯一 `Arc<Frame>` 总字节数（按指针去重）。
fn transform_history_unique_bytes(history: &[PreviewHistoryEntry]) -> usize {
    let mut seen = std::collections::HashSet::new();
    let mut total = 0usize;
    for entry in history {
        if let PreviewHistoryEntry::Transform(snap) = entry {
            for frame in [&snap.frame_before, &snap.frame_after] {
                if seen.insert(Arc::as_ptr(frame) as usize) {
                    total = total.saturating_add(frame.rgba.len());
                }
            }
        }
    }
    total
}

#[derive(Debug, Clone)]
enum UndoStepResult {
    Nothing,
    Applied,
    AppliedFrame(Arc<Frame>),
}

/// 视图发给运行时的副作用。运行时负责会话、剪贴板、导出与贴图。
#[derive(Debug, Clone)]
pub enum PreviewCommand {
    Close,
    Copy,
    /// 复制当前含标注与美化的图片，异步写入剪贴板成功后再关闭预览窗口。
    CopyAndClose,
    /// 将当前成品物化为文件并以系统文件对象写入剪贴板（R2）。
    CopyFile,
    /// 从拖动手柄发起系统原生文件拖出（R2）。
    DragOut,
    Save,
    /// 按默认目录与模板静默一键快存（R2）。
    QuickSave,
    Pin,
    UpdatePin,
    CaptureAgain,
    RotateLeft,
    RotateRight,
    /// R2: 水平翻转预览图像。
    FlipHorizontal,
    /// R2: 垂直翻转预览图像。
    FlipVertical,
    Crop {
        x: u32,
        y: u32,
        width: u32,
        height: u32,
    },
    UndoTransform,
    RedoTransform,
    /// R2: 统一时间轴撤销/重做穿越几何变换后，将还原帧同步回 `CaptureRuntime`。
    SyncSessionFrame(Arc<Frame>),
    /// R2: 切换预览窗口置顶状态。
    SetAlwaysOnTop(bool),
    /// R2: 从剪贴板贴入图片作为画布叠图。
    PasteOverlay,
    /// R2: 弹出文件选择器导入本地图片作为画布叠图。
    ImportOverlay,
    RecognizeOcr,
    CancelOcr,
    RecognizeQr,
    CopyOcrAll,
    CopyOcrSelected,
    CopyOcrFragment(String),
    CopyQr(String),
    OpenQrUrl(String),
    /// 复制取色器色值或像素标尺读数至剪贴板并展示状态提示。
    CopyText {
        text: String,
        note_key: &'static str,
    },
    SaveAnnotationDefaults(AnnotationDefaults),
    SetQuality(ExportQuality),
    SetBeautify(bool),
    SetBeautifyPreset(String),
    SetBeautifyOptions(crate::beautify::BeautifyOptions),
    /// 显式将当前预览会话的美化开关与参数保存为全局默认（R4/R9）。
    SaveBeautifyDefaults {
        apply_beautify: bool,
        options: crate::beautify::BeautifyOptions,
    },
    /// 异步弹出系统文件选择框挑选本地美化背景图片（R4）。
    PickBeautifyImage,
    /// 载入失败后的重试：重新读取当前会话。
    Reload,
}

impl PartialEq for PreviewCommand {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Close, Self::Close)
            | (Self::Copy, Self::Copy)
            | (Self::CopyAndClose, Self::CopyAndClose)
            | (Self::CopyFile, Self::CopyFile)
            | (Self::DragOut, Self::DragOut)
            | (Self::Save, Self::Save)
            | (Self::QuickSave, Self::QuickSave)
            | (Self::Pin, Self::Pin)
            | (Self::UpdatePin, Self::UpdatePin)
            | (Self::CaptureAgain, Self::CaptureAgain)
            | (Self::RotateLeft, Self::RotateLeft)
            | (Self::RotateRight, Self::RotateRight)
            | (Self::FlipHorizontal, Self::FlipHorizontal)
            | (Self::FlipVertical, Self::FlipVertical)
            | (Self::UndoTransform, Self::UndoTransform)
            | (Self::RedoTransform, Self::RedoTransform)
            | (Self::PasteOverlay, Self::PasteOverlay)
            | (Self::ImportOverlay, Self::ImportOverlay)
            | (Self::RecognizeOcr, Self::RecognizeOcr)
            | (Self::CancelOcr, Self::CancelOcr)
            | (Self::RecognizeQr, Self::RecognizeQr)
            | (Self::CopyOcrAll, Self::CopyOcrAll)
            | (Self::CopyOcrSelected, Self::CopyOcrSelected)
            | (Self::PickBeautifyImage, Self::PickBeautifyImage)
            | (Self::Reload, Self::Reload) => true,
            (
                Self::Crop {
                    x: ax,
                    y: ay,
                    width: aw,
                    height: ah,
                },
                Self::Crop {
                    x: bx,
                    y: by,
                    width: bw,
                    height: bh,
                },
            ) => ax == bx && ay == by && aw == bw && ah == bh,
            (Self::SyncSessionFrame(a), Self::SyncSessionFrame(b)) => {
                Arc::ptr_eq(a, b) || (a.width == b.width && a.height == b.height && a.rgba == b.rgba)
            }
            (Self::SetAlwaysOnTop(a), Self::SetAlwaysOnTop(b)) => a == b,
            (Self::CopyOcrFragment(a), Self::CopyOcrFragment(b)) => a == b,
            (Self::CopyQr(a), Self::CopyQr(b)) => a == b,
            (Self::OpenQrUrl(a), Self::OpenQrUrl(b)) => a == b,
            (
                Self::CopyText {
                    text: at,
                    note_key: ak,
                },
                Self::CopyText {
                    text: bt,
                    note_key: bk,
                },
            ) => at == bt && ak == bk,
            (Self::SaveAnnotationDefaults(a), Self::SaveAnnotationDefaults(b)) => a == b,
            (Self::SetQuality(a), Self::SetQuality(b)) => a == b,
            (Self::SetBeautify(a), Self::SetBeautify(b)) => a == b,
            (Self::SetBeautifyPreset(a), Self::SetBeautifyPreset(b)) => a == b,
            (Self::SetBeautifyOptions(a), Self::SetBeautifyOptions(b)) => a == b,
            (
                Self::SaveBeautifyDefaults {
                    apply_beautify: aa,
                    options: ao,
                },
                Self::SaveBeautifyDefaults {
                    apply_beautify: ba,
                    options: bo,
                },
            ) => aa == ba && ao == bo,
            _ => false,
        }
    }
}

/// 一次预览几何变换的来源：新操作、撤销或重做。视图据此维护自己的取字
/// 坐标镜像（原生取字结果不在 core 的 legacy 运行时里）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum TransformDirection {
    Apply(FrameTransform),
    Undo,
    Redo,
}

#[derive(Debug, Clone, Copy)]
struct TransformRecord {
    forward: FrameTransform,
    inverse: FrameTransform,
}

#[derive(Debug, Clone, PartialEq)]
pub enum PreviewOutcome {
    None,
    Commands(Vec<PreviewCommand>),
    Close,
}

impl PreviewOutcome {
    pub fn is_empty(&self) -> bool {
        matches!(self, Self::None)
    }
}

#[derive(Debug, Clone)]
struct BgFittedCache {
    path: String,
    mtime: Option<u64>,
    fit: crate::beautify::BackgroundImageFit,
    width: u32,
    height: u32,
    fallback_rgb: [u8; 3],
    rgba: Vec<u8>,
}

/// 预览窗口的展示状态。
pub struct PreviewView {
    pub editor: AnnotationEditor,
    pub ocr: OcrPanel,
    pub qr: QrPanel,
    /// 右侧统一检视器（默认 `None` 收起，把画布空间还给内容）。
    pub inspector: Option<InspectorTab>,
    pub export: ExportSettings,
    pub tools: RegionTools,
    /// R2: 画布滚轮默认行为（平移优先 / 缩放优先），随设置同步。
    pub wheel_mode: PreviewWheelMode,
    /// R2: 预览窗口始终置顶开关（默认 `true`，对齐 `WindowSpec::always_on_top`）。
    pub always_on_top: bool,
    pub writeback: Option<String>,
    pub mode: CaptureMode,
    pub long_capture: bool,
    pub busy: bool,
    pub transform_can_undo: bool,
    pub transform_can_redo: bool,
    pub zoom: ZoomMode,
    pub pan: Vec2,
    pub note: Option<Notice>,
    pub beautify_advanced_open: bool,
    pub focused: Option<Id>,
    /// 最近一次画布矩形：缩放控制与外部脚本共用。
    pub canvas_rect: Rect,
    size: (u32, u32),
    copy_state: u32,
    loaded_generation: u64,
    crop: Option<CropState>,
    texture: Option<egui::TextureHandle>,
    /// 保留当前预览原始帧，用于按需在克隆缓冲上烘焙马赛克/模糊/放大镜/擦除真实像素预览；
    /// 窗口销毁时随视图自动释放。
    source_frame: Option<Arc<Frame>>,
    frame_rev: u64,
    /// R2: 粘贴/导入到画布上的可移动/缩放叠图列表（上限 `MAX_OVERLAY_IMAGES`）。
    overlays: Vec<OverlayImage>,
    selected_overlay: Option<usize>,
    overlay_drag: Option<OverlayDragMode>,
    overlay_textures: HashMap<(u64, usize), egui::TextureHandle>,
    next_overlay_id: u64,
    /// R2/ADR-2: 统一线性撤销/重做时间轴（标注 + 叠图 + 旋转/翻转/裁剪）。
    history: Vec<PreviewHistoryEntry>,
    history_pos: usize,
    /// 长截图首次 Fit 或复位适应时将视口对齐图像顶部，方便从头向下滚动阅读。
    align_top_on_fit: bool,
    /// 含叠图的底图合成缓存（R2）：存在叠图且需要像素烘焙/圆角裁切时与导出链路同源。
    composited_base_key: Option<(u64, OverlayKey)>,
    composited_base_frame: Option<Arc<Frame>>,
    /// 已确认前缀标注的底图缓存（R9）：拖拽绘制或缩放/移动像素标注期间直接复用，避免 4K 全图重烘。
    pre_draft_key: Option<(u64, OverlayKey, Vec<Annotation>)>,
    pre_draft_rgba: Option<Arc<Vec<u8>>>,
    working_rgba: Vec<u8>,
    working_tail_key: Option<Vec<Annotation>>,
    last_draft_dirty: Option<PixelDirtyRect>,
    baked_key: Option<(u64, OverlayKey, Vec<Annotation>, Option<Annotation>)>,
    baked_texture: Option<egui::TextureHandle>,
    /// 本地美化背景图 GPU 纹理缓存（按路径、模糊、适配与目标尺寸键控）。
    bg_image_key: Option<(String, u32, crate::beautify::BackgroundImageFit, u32, u32)>,
    bg_image_texture: Option<egui::TextureHandle>,
    bg_image_missing: bool,
    /// 已解码壁纸原图缓存（按路径与文件修改时间戳键控），避免拖动模糊/留白滑块时重复读盘与解码。
    bg_decoded_cache: Option<(String, Option<u64>, image::RgbaImage)>,
    /// 已适配目标尺寸的未模糊壁纸缓存，拖动模糊滑块时跳过重采样。
    bg_fitted_cache: Option<BgFittedCache>,
    /// 全局默认美化开关与参数（与当次预览会话态 `self.export` 分离，R4）。
    default_apply_beautify: bool,
    default_beautify: crate::beautify::BeautifyOptions,
    /// R10: 全局默认 1× 逻辑导出偏好与当次预览会话是否手动覆盖。
    default_export_1x: bool,
    export_1x_overridden: bool,
    upload_pending: bool,
    pan_target: Option<Vec2>,
    loaded: bool,
    load_error: Option<String>,
    defaults: AnnotationDefaults,
    style_touched: bool,
    defaults_dirty: bool,
    beautify_options_dirty: bool,
    tool_island_rect: Rect,
    /// Measured bottom controls, including wrapped style rows at narrow widths.
    controls_height: f32,
    transform_history: Vec<TransformRecord>,
    transform_position: usize,
    /// R8: 跨帧持久化跟踪输入法组合态（收到非空 Preedit 置 true，Commit/空 Preedit 置 false），
    /// 防止候选框交互期间误截 Enter/Esc 或因短暂失焦提前关闭文本框。
    ime_composing: bool,
    /// 当前帧是否处于 IME 保护窗口（进入本帧前在组合态，或本帧收到任一 ImeEvent）。
    ime_active_frame: bool,
    /// 预览内置吸管取色格式（HEX / RGB / HSL）。
    pub eyedropper_format: crate::capture::selection::ColorFormat,
    /// 像素标尺悬停自动边缘测距结果（帧物理像素）。
    ruler_hover: Option<crate::annotate::ContrastEdges>,
    /// 原生文件拖出手柄拖拽起点与本轮已触发标记（R2）。
    drag_out_origin: Option<Pos2>,
    drag_out_triggered: bool,
    dirty: bool,
}

impl PreviewView {
    pub fn new(settings: &StoredSettings) -> Self {
        let defaults = settings.annotation_defaults.clone();
        let enabled: Vec<ToolId> = tool_mask(&settings.region_tools);
        Self {
            editor: AnnotationEditor::new(&defaults, enabled),
            ocr: OcrPanel::new(),
            qr: QrPanel::new(),
            inspector: None,
            export: settings.export.clone(),
            tools: settings.region_tools,
            wheel_mode: settings.preview.wheel_mode,
            always_on_top: true,
            writeback: None,
            mode: CaptureMode::Region,
            long_capture: false,
            busy: false,
            transform_can_undo: false,
            transform_can_redo: false,
            zoom: ZoomMode::Fit,
            pan: Vec2::ZERO,
            note: None,
            beautify_advanced_open: beautify_has_custom_advanced(&settings.export.beautify),
            focused: None,
            canvas_rect: Rect::NOTHING,
            size: (0, 0),
            copy_state: 0,
            loaded_generation: 0,
            crop: None,
            texture: None,
            source_frame: None,
            frame_rev: 0,
            overlays: Vec::new(),
            selected_overlay: None,
            overlay_drag: None,
            overlay_textures: HashMap::new(),
            next_overlay_id: 1,
            history: Vec::new(),
            history_pos: 0,
            align_top_on_fit: true,
            composited_base_key: None,
            composited_base_frame: None,
            pre_draft_key: None,
            pre_draft_rgba: None,
            working_rgba: Vec::new(),
            working_tail_key: None,
            last_draft_dirty: None,
            baked_key: None,
            baked_texture: None,
            bg_image_key: None,
            bg_image_texture: None,
            bg_image_missing: false,
            bg_decoded_cache: None,
            bg_fitted_cache: None,
            default_apply_beautify: settings.export.apply_beautify,
            default_beautify: settings.export.beautify.clone(),
            default_export_1x: settings.export.export_1x,
            export_1x_overridden: false,
            upload_pending: false,
            pan_target: None,
            loaded: false,
            load_error: None,
            defaults,
            style_touched: false,
            defaults_dirty: false,
            beautify_options_dirty: false,
            tool_island_rect: Rect::NOTHING,
            controls_height: 110.0,
            transform_history: Vec::new(),
            transform_position: 0,
            ime_composing: false,
            ime_active_frame: false,
            eyedropper_format: crate::capture::selection::ColorFormat::Hex,
            ruler_hover: None,
            drag_out_origin: None,
            drag_out_triggered: false,
            dirty: true,
        }
    }

    /// 测试/无会话构造：注入帧与标注。
    pub fn with_frame(
        settings: &StoredSettings,
        frame: Frame,
        annotations: Vec<Annotation>,
    ) -> Self {
        let mut view = Self::new(settings);
        view.load(PreviewInput {
            frame,
            annotations,
            writeback: None,
            mode: CaptureMode::Region,
            long_capture: false,
            copy_state: 0,
            generation: 0,
        });
        view
    }

    pub fn sync(&mut self, settings: &StoredSettings) {
        self.default_apply_beautify = settings.export.apply_beautify;
        self.default_beautify = settings.export.beautify.clone();
        self.default_export_1x = settings.export.export_1x;
        self.wheel_mode = settings.preview.wheel_mode;
        let preserved = self
            .beautify_options_dirty
            .then_some((self.export.apply_beautify, self.export.beautify.clone()));
        let preserved_export_1x = self.export_1x_overridden.then_some(self.export.export_1x);
        self.export = settings.export.clone();
        if let Some((apply_beautify, beautify)) = preserved {
            self.export.apply_beautify = apply_beautify;
            self.export.beautify = beautify;
        }
        if let Some(export_1x) = preserved_export_1x {
            self.export.export_1x = export_1x;
        }
        self.tools = settings.region_tools;
        let enabled = tool_mask(&settings.region_tools);
        if self.editor.enabled != enabled {
            self.editor.enabled = enabled;
            if !self.editor.enabled.contains(&self.editor.tool) {
                let fallback = self
                    .editor
                    .enabled
                    .iter()
                    .copied()
                    .find(|tool| *tool == ToolId::Arrow)
                    .or_else(|| self.editor.enabled.first().copied())
                    .unwrap_or(ToolId::Select);
                self.editor.select_tool(fallback);
            }
            self.dirty = true;
        }
        if self.defaults != settings.annotation_defaults {
            self.defaults = settings.annotation_defaults.clone();
            // 未在本次预览里手动改过样式时才跟随设置，避免覆盖用户选择。
            if !self.style_touched {
                self.editor
                    .set_style(AnnotationStyle::from_defaults(&self.defaults));
            }
        }
        self.dirty = true;
    }

    /// 当前预览帧的逻辑缩放倍率（1.0 / 2.0 / 3.0）。
    pub fn frame_scale(&self) -> f64 {
        self.source_frame
            .as_ref()
            .map(|f| f.scale)
            .filter(|s| s.is_finite() && *s > 0.0)
            .unwrap_or(1.0)
    }

    /// 当前画布上的全部叠图快照（用于复制/保存/贴图/拖出合成导出）。
    pub fn overlays(&self) -> Vec<OverlayImage> {
        self.overlays.clone()
    }

    /// 统一时间轴是否可撤销（涵盖标注、叠图与旋转/翻转/裁剪）。
    pub fn can_undo(&self) -> bool {
        self.history_pos > 0 || self.editor.has_committed_before() || self.transform_can_undo
    }

    /// 统一时间轴是否可重做。
    pub fn can_redo(&self) -> bool {
        self.history_pos < self.history.len() || self.transform_can_redo
    }

    fn push_history_entry(&mut self, entry: PreviewHistoryEntry) {
        /// 统一撤销栈内几何变换快照的总唯一帧像素预算（192 MiB），避免在 4K/5K 图上连续变换撑爆内存。
        const TRANSFORM_HISTORY_MAX_BYTES: usize = 192 * 1024 * 1024;
        self.history.truncate(self.history_pos);
        self.history.push(entry);
        self.history_pos = self.history.len();
        if self.history.len() > PREVIEW_HISTORY_LIMIT {
            self.history.remove(0);
            self.history_pos = self.history_pos.saturating_sub(1);
        }
        while self.history.len() > 1 && transform_history_unique_bytes(&self.history) > TRANSFORM_HISTORY_MAX_BYTES {
            self.history.remove(0);
            self.history_pos = self.history_pos.saturating_sub(1);
        }
        self.transform_can_undo = self.history_pos > 0;
        self.transform_can_redo = self.history_pos < self.history.len();
    }

    /// 将 `AnnotationEditor` 新产生的已提交快照同步并入统一线性撤销栈。
    pub fn sync_editor_history(&mut self) {
        let snapshots = self.editor.take_committed_before();
        if snapshots.is_empty() {
            return;
        }
        let current_ops = self.editor.annotations();
        let mut iter = snapshots.into_iter().peekable();
        while let Some(before) = iter.next() {
            let after = iter.peek().cloned().unwrap_or_else(|| current_ops.clone());
            self.push_history_entry(PreviewHistoryEntry::Annotations { before, after });
        }
    }

    /// 添加一张叠图到当前画布（默认居中、过大时缩放到画布 60% 内），记入统一撤销栈。
    pub fn add_overlay(&mut self, frame: Frame) -> bool {
        if self.overlays.len() >= MAX_OVERLAY_IMAGES {
            self.set_note_key_params(
                "preview.overlay.limit_reached",
                &[("max", &MAX_OVERLAY_IMAGES.to_string())],
            );
            return false;
        }
        if frame.width == 0 || frame.height == 0 || self.size.0 == 0 || self.size.1 == 0 {
            return false;
        }
        self.editor.commit_text();
        self.editor.commit_style_draft();
        self.sync_editor_history();
        let clamped = clamp_overlay_frame(frame);
        let fw = f64::from(self.size.0);
        let fh = f64::from(self.size.1);
        let mut w = f64::from(clamped.width);
        let mut h = f64::from(clamped.height);
        let max_w = (fw * 0.65).max(32.0);
        let max_h = (fh * 0.65).max(32.0);
        if w > max_w || h > max_h {
            let ratio = (max_w / w).min(max_h / h);
            w = (w * ratio).max(16.0);
            h = (h * ratio).max(16.0);
        }
        let offset = (self.overlays.len() as f64) * 18.0;
        let x = ((fw - w) * 0.5 + offset).clamp(0.0, (fw - w).max(0.0));
        let y = ((fh - h) * 0.5 + offset).clamp(0.0, (fh - h).max(0.0));
        let id = self.next_overlay_id;
        self.next_overlay_id = self.next_overlay_id.wrapping_add(1);
        let before = self.overlays.clone();
        self.overlays.push(OverlayImage {
            id,
            frame: Arc::new(clamped),
            x,
            y,
            width: w,
            height: h,
        });
        let after = self.overlays.clone();
        self.push_history_entry(PreviewHistoryEntry::Overlays { before, after });
        self.editor.clear_selection();
        self.selected_overlay = Some(self.overlays.len() - 1);
        self.set_note_key("preview.note.overlay_added");
        self.dirty = true;
        true
    }

    /// 删除当前选中的叠图（记入统一撤销栈）。
    pub fn delete_selected_overlay(&mut self) -> bool {
        let Some(index) = self.selected_overlay else {
            return false;
        };
        if index >= self.overlays.len() {
            self.selected_overlay = None;
            return false;
        }
        self.editor.commit_style_draft();
        self.sync_editor_history();
        let before = self.overlays.clone();
        self.overlays.remove(index);
        let after = self.overlays.clone();
        self.push_history_entry(PreviewHistoryEntry::Overlays { before, after });
        self.selected_overlay = None;
        self.overlay_drag = None;
        self.set_note_key("preview.note.overlay_removed");
        self.dirty = true;
        true
    }

    /// 键盘方向键微调选中叠图位置（记入统一撤销栈）。
    pub fn nudge_selected_overlay(&mut self, dx: f64, dy: f64) -> bool {
        let Some(index) = self.selected_overlay else {
            return false;
        };
        if index >= self.overlays.len() {
            self.selected_overlay = None;
            return false;
        }
        self.editor.commit_style_draft();
        self.sync_editor_history();
        let before = self.overlays.clone();
        let fw = f64::from(self.size.0);
        let fh = f64::from(self.size.1);
        let item = &mut self.overlays[index];
        let nx = (item.x + dx).clamp(-item.width + 8.0, (fw - 8.0).max(0.0));
        let ny = (item.y + dy).clamp(-item.height + 8.0, (fh - 8.0).max(0.0));
        if (nx - item.x).abs() < 1e-6 && (ny - item.y).abs() < 1e-6 {
            return false;
        }
        item.x = nx;
        item.y = ny;
        let after = self.overlays.clone();
        self.push_history_entry(PreviewHistoryEntry::Overlays { before, after });
        self.dirty = true;
        true
    }

    /// 统一线性时间轴撤销：无缝回退标注、叠图与几何变换（旋转/翻转/裁剪），同步还原 OCR 与 QR 坐标。
    fn undo_unified(&mut self) -> UndoStepResult {
        if self.editor.text.is_some() {
            return UndoStepResult::Nothing;
        }
        self.editor.commit_style_draft();
        self.sync_editor_history();
        if self.history_pos == 0 {
            return UndoStepResult::Nothing;
        }
        self.history_pos -= 1;
        let entry = self.history[self.history_pos].clone();
        self.transform_can_undo = self.history_pos > 0;
        self.transform_can_redo = self.history_pos < self.history.len();
        self.selected_overlay = None;
        self.overlay_drag = None;
        match entry {
            PreviewHistoryEntry::Annotations { before, .. } => {
                self.editor.replace_annotations_silently(before);
                self.dirty = true;
                UndoStepResult::Applied
            }
            PreviewHistoryEntry::Overlays { before, .. } => {
                self.overlays = before;
                self.dirty = true;
                UndoStepResult::Applied
            }
            PreviewHistoryEntry::Transform(snap) => {
                let TransformHistorySnapshot {
                    inverse,
                    frame_before,
                    annotations_before,
                    overlays_before,
                    ocr_before,
                    ocr_sensitive_before,
                    qr_before,
                    ..
                } = *snap;
                self.size = (frame_before.width, frame_before.height);
                self.editor.set_frame_size(frame_before.width, frame_before.height);
                self.editor.set_frame_scale(frame_before.scale);
                self.editor.replace_annotations_silently(annotations_before);
                self.overlays = overlays_before;
                self.source_frame = Some(Arc::clone(&frame_before));
                self.frame_rev = self.frame_rev.wrapping_add(1);
                self.clear_pixel_bake_cache();
                self.upload_pending = true;
                if let Some(doc) = ocr_before {
                    self.ocr.document = Some(doc);
                    self.ocr.sensitive_hits = ocr_sensitive_before;
                    self.ocr.state = OcrState::Ready;
                    self.ocr.run_search();
                } else if self.ocr.document.is_some() {
                    self.ocr.remap(inverse);
                }
                if qr_before.0 != QrState::Idle {
                    self.qr.restore(qr_before.0, qr_before.1, qr_before.2);
                } else if self.qr.state == QrState::Ready {
                    self.qr.remap(inverse, frame_before.width, frame_before.height);
                }
                self.crop = None;
                self.zoom = ZoomMode::Fit;
                self.pan = Vec2::ZERO;
                self.pan_target = None;
                self.align_top_on_fit = true;
                self.set_note_key("preview.note.transform_undone");
                self.dirty = true;
                UndoStepResult::AppliedFrame(frame_before)
            }
        }
    }

    /// 统一线性时间轴重做：按序恢复标注、叠图与几何变换，同步还原 OCR 与 QR 坐标。
    fn redo_unified(&mut self) -> UndoStepResult {
        if self.editor.text.is_some() {
            return UndoStepResult::Nothing;
        }
        self.editor.commit_style_draft();
        self.sync_editor_history();
        if self.history_pos >= self.history.len() {
            return UndoStepResult::Nothing;
        }
        let entry = self.history[self.history_pos].clone();
        self.history_pos += 1;
        self.transform_can_undo = self.history_pos > 0;
        self.transform_can_redo = self.history_pos < self.history.len();
        self.selected_overlay = None;
        self.overlay_drag = None;
        match entry {
            PreviewHistoryEntry::Annotations { after, .. } => {
                self.editor.replace_annotations_silently(after);
                self.dirty = true;
                UndoStepResult::Applied
            }
            PreviewHistoryEntry::Overlays { after, .. } => {
                self.overlays = after;
                self.dirty = true;
                UndoStepResult::Applied
            }
            PreviewHistoryEntry::Transform(snap) => {
                let TransformHistorySnapshot {
                    forward,
                    frame_after,
                    annotations_after,
                    overlays_after,
                    ocr_after,
                    ocr_sensitive_after,
                    qr_after,
                    ..
                } = *snap;
                self.size = (frame_after.width, frame_after.height);
                self.editor.set_frame_size(frame_after.width, frame_after.height);
                self.editor.set_frame_scale(frame_after.scale);
                self.editor.replace_annotations_silently(annotations_after);
                self.overlays = overlays_after;
                self.source_frame = Some(Arc::clone(&frame_after));
                self.frame_rev = self.frame_rev.wrapping_add(1);
                self.clear_pixel_bake_cache();
                self.upload_pending = true;
                if let Some(doc) = ocr_after {
                    self.ocr.document = Some(doc);
                    self.ocr.sensitive_hits = ocr_sensitive_after;
                    self.ocr.state = OcrState::Ready;
                    self.ocr.run_search();
                } else if self.ocr.document.is_some() {
                    self.ocr.remap(forward);
                }
                if qr_after.0 != QrState::Idle {
                    self.qr.restore(qr_after.0, qr_after.1, qr_after.2);
                } else if self.qr.state == QrState::Ready {
                    self.qr.remap(forward, frame_after.width, frame_after.height);
                }
                self.crop = None;
                self.zoom = ZoomMode::Fit;
                self.pan = Vec2::ZERO;
                self.pan_target = None;
                self.align_top_on_fit = true;
                self.set_note_key("preview.note.transform_redone");
                self.dirty = true;
                UndoStepResult::AppliedFrame(frame_after)
            }
        }
    }

    /// 已载入的会话代际；运行时同一代际重复唤出直接跳过重载。
    pub fn generation(&self) -> u64 {
        self.loaded_generation
    }

    pub fn is_loaded(&self) -> bool {
        self.loaded
    }

    /// 让下一次 `seed_preview_view` 强制重读会话（载入失败后的重试）。
    pub fn invalidate_session(&mut self) {
        self.loaded = false;
        self.loaded_generation = 0;
        self.dirty = true;
    }

    pub fn take_dirty(&mut self) -> bool {
        std::mem::take(&mut self.dirty)
            | self.editor.take_dirty()
            | self.ocr.take_dirty()
            | self.qr.take_dirty()
    }

    /// 供运行时检查预览内美化参数是否有未持久化的会话态自定义。
    #[allow(dead_code)]
    pub fn take_beautify_options_dirty(&mut self) -> bool {
        std::mem::take(&mut self.beautify_options_dirty)
    }

    /// 设置本次预览会话的本地背景图片路径（不污染全局默认）。
    pub fn set_beautify_image_path(&mut self, path: String) {
        let (blur, fit) = match &self.export.beautify.background_mode {
            crate::beautify::BeautifyBackgroundMode::Image { blur, fit, .. } => (*blur, *fit),
            _ => (0.0, crate::beautify::BackgroundImageFit::Cover),
        };
        self.export.beautify.background_mode = crate::beautify::BeautifyBackgroundMode::Image {
            path,
            blur,
            fit,
        };
        self.export.apply_beautify = true;
        self.beautify_options_dirty = true;
        self.bg_image_key = None;
        self.bg_image_texture = None;
        self.bg_image_missing = false;
        self.dirty = true;
    }

    /// 将当前会话美化参数同步为已保存默认值并提示用户。
    pub fn mark_beautify_defaults_saved(&mut self) {
        self.default_apply_beautify = self.export.apply_beautify;
        self.default_beautify = self.export.beautify.clone();
        self.beautify_options_dirty = false;
        self.set_note_key("preview.beautify.saved_default");
    }

    /// 重置本次预览会话的美化参数到当前全局默认值（不写盘）。
    pub fn reset_session_beautify(&mut self) {
        self.export.apply_beautify = self.default_apply_beautify;
        self.export.beautify = self.default_beautify.clone();
        self.beautify_options_dirty = false;
        self.bg_image_key = None;
        self.bg_image_texture = None;
        self.bg_image_missing = false;
        self.set_note_key("preview.beautify.reset_done");
    }

    fn clear_pixel_bake_cache(&mut self) {
        self.composited_base_key = None;
        self.composited_base_frame = None;
        self.pre_draft_key = None;
        self.pre_draft_rgba = None;
        self.working_rgba.clear();
        self.working_tail_key = None;
        self.last_draft_dirty = None;
        self.baked_key = None;
        self.baked_texture = None;
    }

    /// 载入（或重载）一次预览会话。新会话从全局默认美化偏好起步，不继承上次临时调参。
    pub fn load(&mut self, input: PreviewInput) {
        let PreviewInput {
            frame,
            annotations,
            writeback,
            mode,
            long_capture,
            copy_state,
            generation,
        } = input;
        self.loaded_generation = generation;
        self.size = (frame.width, frame.height);
        self.editor.set_frame_size(self.size.0, self.size.1);
        self.editor.set_frame_scale(frame.scale);
        self.source_frame = Some(Arc::new(frame));
        self.frame_rev = self.frame_rev.wrapping_add(1);
        self.overlays.clear();
        self.selected_overlay = None;
        self.overlay_drag = None;
        self.overlay_textures.clear();
        self.history.clear();
        self.history_pos = 0;
        self.align_top_on_fit = true;
        self.clear_pixel_bake_cache();
        self.bg_image_key = None;
        self.bg_image_texture = None;
        self.bg_image_missing = false;
        self.export.apply_beautify = self.default_apply_beautify;
        self.export.beautify = self.default_beautify.clone();
        self.export.export_1x = self.default_export_1x;
        self.export_1x_overridden = false;
        self.upload_pending = true;
        self.editor.set_annotations(annotations);
        self.writeback = writeback;
        self.mode = mode;
        self.long_capture = long_capture;
        self.copy_state = copy_state;
        self.zoom = ZoomMode::Fit;
        self.pan = Vec2::ZERO;
        self.pan_target = None;
        self.crop = None;
        self.busy = false;
        self.transform_can_undo = false;
        self.transform_can_redo = false;
        self.transform_history.clear();
        self.transform_position = 0;
        self.inspector = None;
        self.beautify_advanced_open = beautify_has_custom_advanced(&self.export.beautify);
        self.beautify_options_dirty = false;
        self.tool_island_rect = Rect::NOTHING;
        self.ocr.reset();
        self.qr.reset();
        self.loaded = true;
        self.load_error = None;
        self.note = None;
        self.ime_composing = false;
        self.ime_active_frame = false;
        self.dirty = true;
        // 打开即取字/二维码由运行时在此之后调用 `show_ocr`/`show_qr`。
    }

    pub fn set_load_error(&mut self, message: impl Into<String>) {
        self.loaded = false;
        self.load_error = Some(message.into());
        self.upload_pending = false;
        self.source_frame = None;
        self.overlays.clear();
        self.selected_overlay = None;
        self.overlay_drag = None;
        self.overlay_textures.clear();
        self.history.clear();
        self.history_pos = 0;
        self.clear_pixel_bake_cache();
        self.texture = None;
        self.pan_target = None;
        self.size = (0, 0);
        self.dirty = true;
    }

    /// 变换后只换像素，不动标注/文字/提示。
    pub fn set_frame_pixels(&mut self, frame: Frame) {
        if self.size != (frame.width, frame.height) {
            self.editor.set_frame_size(frame.width, frame.height);
        }
        self.editor.set_frame_scale(frame.scale);
        self.size = (frame.width, frame.height);
        self.source_frame = Some(Arc::new(frame));
        self.frame_rev = self.frame_rev.wrapping_add(1);
        self.clear_pixel_bake_cache();
        self.upload_pending = true;
        self.pan_target = None;
        self.dirty = true;
    }

    /// R2/R7: 应用一次旋转/翻转/裁剪结果（带新帧），纳入统一线性撤销时间轴，
    /// 不清空既有标注历史，并同步按 `FrameTransform` 重映射标注、叠图、OCR 与 QR 定位框。
    pub fn apply_transform_with_frame(
        &mut self,
        outcome: crate::capture::session::PreviewTransformOutcome,
        frame: Frame,
        direction: TransformDirection,
        note_key: &str,
    ) {
        self.editor.commit_style_draft();
        self.sync_editor_history();
        let frame_after = Arc::new(frame);
        match direction {
            TransformDirection::Apply(forward) => {
                let frame_before = self
                    .source_frame
                    .clone()
                    .unwrap_or_else(|| Arc::clone(&frame_after));
                let annotations_before = self.editor.annotations();
                let overlays_before = self.overlays.clone();
                let ocr_before = self.ocr.document.clone();
                let ocr_sensitive_before = self.ocr.sensitive_hits.clone();
                let qr_before = self.qr.snapshot();

                let inverse = inverse_transform(forward, outcome.width, outcome.height);
                self.transform_history.truncate(self.transform_position);
                self.transform_history
                    .push(TransformRecord { forward, inverse });
                self.transform_position = self.transform_history.len();

                let overlays_after = transform_overlays(
                    &overlays_before,
                    forward,
                    outcome.width,
                    outcome.height,
                );
                self.ocr.remap(forward);
                self.qr.remap(forward, outcome.width, outcome.height);
                let ocr_after = self.ocr.document.clone();
                let ocr_sensitive_after = self.ocr.sensitive_hits.clone();
                let qr_after = self.qr.snapshot();

                let annotations_after = outcome.annotations;
                self.size = (outcome.width, outcome.height);
                self.editor.set_frame_size(outcome.width, outcome.height);
                self.editor.set_frame_scale(frame_after.scale);
                self.editor
                    .replace_annotations_silently(annotations_after.clone());
                self.overlays = overlays_after.clone();
                self.selected_overlay = None;
                self.overlay_drag = None;
                self.source_frame = Some(Arc::clone(&frame_after));
                self.frame_rev = self.frame_rev.wrapping_add(1);
                self.clear_pixel_bake_cache();
                self.upload_pending = true;

                self.push_history_entry(PreviewHistoryEntry::Transform(Box::new(
                    TransformHistorySnapshot {
                        forward,
                        inverse,
                        frame_before,
                        frame_after,
                        annotations_before,
                        annotations_after,
                        overlays_before,
                        overlays_after,
                        ocr_before,
                        ocr_sensitive_before,
                        qr_before,
                        ocr_after,
                        ocr_sensitive_after,
                        qr_after,
                    },
                )));
            }
            TransformDirection::Undo | TransformDirection::Redo => {
                self.apply_transform(outcome, direction, note_key);
                self.source_frame = Some(frame_after);
                self.frame_rev = self.frame_rev.wrapping_add(1);
                self.clear_pixel_bake_cache();
                self.upload_pending = true;
                return;
            }
        }
        self.crop = None;
        self.zoom = ZoomMode::Fit;
        self.pan = Vec2::ZERO;
        self.pan_target = None;
        self.align_top_on_fit = true;
        self.busy = false;
        self.set_note_key(note_key);
    }

    /// 兼容入口：应用一次旋转/翻转/裁剪结果（图元、OCR 与 QR 按同一仿射变换重映射）。
    pub fn apply_transform(
        &mut self,
        outcome: crate::capture::session::PreviewTransformOutcome,
        direction: TransformDirection,
        note_key: &str,
    ) {
        let remap = match direction {
            TransformDirection::Apply(forward) => {
                let inverse = inverse_transform(forward, outcome.width, outcome.height);
                self.transform_history.truncate(self.transform_position);
                self.transform_history
                    .push(TransformRecord { forward, inverse });
                self.transform_position = self.transform_history.len();
                Some(forward)
            }
            TransformDirection::Undo => {
                if self.transform_position == 0 {
                    None
                } else {
                    self.transform_position -= 1;
                    Some(self.transform_history[self.transform_position].inverse)
                }
            }
            TransformDirection::Redo => {
                let record = self.transform_history.get(self.transform_position).copied();
                if record.is_some() {
                    self.transform_position += 1;
                }
                record.map(|record| record.forward)
            }
        };
        self.size = (outcome.width, outcome.height);
        self.editor.set_frame_size(outcome.width, outcome.height);
        self.editor.replace_annotations_silently(outcome.annotations);
        self.transform_can_undo = outcome.can_undo || self.history_pos > 0;
        self.transform_can_redo = outcome.can_redo || self.history_pos < self.history.len();
        if let Some(transform) = remap {
            self.overlays =
                transform_overlays(&self.overlays, transform, outcome.width, outcome.height);
            self.ocr.remap(transform);
            self.qr.remap(transform, outcome.width, outcome.height);
        }
        self.crop = None;
        self.zoom = ZoomMode::Fit;
        self.pan = Vec2::ZERO;
        self.pan_target = None;
        self.align_top_on_fit = true;
        self.busy = false;
        self.set_note_key(note_key);
    }

    pub fn apply_ocr(&mut self, result: Result<crate::ocr::OcrDocument, String>) {
        match result {
            Ok(document) => self.ocr.set_document(document),
            Err(message) => self.ocr.fail(message),
        }
        self.busy = false;
        self.dirty = true;
    }

    /// 将勾选的离线敏感信息批量生成为单步可撤销马赛克/模糊标注，并取消已打码项的勾选避免重复叠加。
    pub fn apply_sensitive_redaction(
        &mut self,
        hits: &[crate::ocr::redact::SensitiveHit],
        style: crate::ocr::redact::RedactStyle,
    ) -> usize {
        let annotations = crate::ocr::redact::build_redaction_annotations(
            hits,
            style,
            self.editor.block,
            self.editor.blur_sigma,
        );
        let added = self.editor.push_batch(annotations);
        if added > 0 {
            let applied_ids: std::collections::HashSet<usize> =
                hits.iter().filter(|h| h.selected).map(|h| h.id).collect();
            for hit in &mut self.ocr.sensitive_hits {
                if applied_ids.contains(&hit.id) {
                    hit.selected = false;
                }
            }
            self.dirty = true;
        }
        added
    }

    pub fn apply_qr(&mut self, result: Result<crate::qr::QrPayload, String>) {
        match result {
            Ok(payload) => self.qr.set_payload(payload),
            Err(message) => self.qr.fail(message),
        }
        self.busy = false;
        self.dirty = true;
    }

    pub fn show_beautify(&mut self) {
        self.ocr.close();
        self.qr.close();
        self.inspector = Some(InspectorTab::Beautify);
        self.dirty = true;
    }

    pub fn show_ocr(&mut self) {
        // 与旧版激活取字一致：先提交文字、退出绘制与选中，画布只服务文本选择。
        self.editor.commit_text();
        self.editor.cancel_draft();
        self.editor.clear_selection();
        self.ocr.show();
        self.qr.close();
        self.inspector = Some(InspectorTab::Ocr);
        self.dirty = true;
    }

    pub fn show_qr(&mut self) {
        self.editor.commit_text();
        self.editor.cancel_draft();
        self.editor.clear_selection();
        self.qr.show();
        self.ocr.close();
        self.inspector = Some(InspectorTab::Qr);
        self.dirty = true;
    }

    pub fn close_inspector(&mut self) {
        if self.inspector.take().is_some() || self.ocr.open || self.qr.open {
            self.ocr.close();
            self.qr.close();
            self.dirty = true;
        }
    }

    /// 手动切回标注工具时退出取字/二维码识别（旧版 onToolChange 语义）；美化检视器不受影响。
    pub fn dismiss_recognition(&mut self) {
        if self.ocr.open || self.qr.open {
            self.ocr.close();
            self.qr.close();
            if matches!(self.inspector, Some(InspectorTab::Ocr | InspectorTab::Qr)) {
                self.inspector = None;
            }
            self.dirty = true;
        }
    }

    /// 与外部直接修改 `ocr.open` / `qr.open`（如离屏截图夹具）保持统一检视器状态同步。
    fn reconcile_inspector(&mut self) {
        if self.ocr.open && self.inspector != Some(InspectorTab::Ocr) {
            self.qr.close();
            self.inspector = Some(InspectorTab::Ocr);
        } else if self.qr.open && self.inspector != Some(InspectorTab::Qr) {
            self.ocr.close();
            self.inspector = Some(InspectorTab::Qr);
        } else if (!self.ocr.open && self.inspector == Some(InspectorTab::Ocr))
            || (!self.qr.open && self.inspector == Some(InspectorTab::Qr))
        {
            self.inspector = None;
        }
    }

    pub fn set_busy(&mut self, busy: bool) {
        self.busy = busy;
        self.dirty = true;
    }

    pub fn set_note_key(&mut self, key: &str) {
        self.set_note_text(i18n::t(key), false);
    }

    pub fn set_note_key_params(&mut self, key: &str, params: &[(&str, &str)]) {
        self.set_note_text(i18n::tp(key, params), false);
    }

    pub fn set_note_text(&mut self, text: impl Into<String>, error: bool) {
        let text = text.into();
        if text.trim().is_empty() {
            return;
        }
        self.note = Some(Notice {
            text,
            error,
            until: (!error).then(|| Instant::now() + STATUS_HIDE),
        });
        self.dirty = true;
    }

    pub fn set_error(&mut self, text: impl Into<String>) {
        self.set_note_text(text, true);
    }

    pub fn notice_text(&self) -> Option<&str> {
        self.note.as_ref().map(|notice| notice.text.as_str())
    }

    pub fn quality(&self) -> ExportQuality {
        self.export.quality
    }

    /// R10: 当前预览会话是否按 1× 逻辑尺寸导出（默认同步自全局配置，可单次覆盖）。
    pub fn export_1x(&self) -> bool {
        self.export.export_1x
    }

    /// R10: 切换当前预览会话的单次 1× 逻辑尺寸导出覆盖开关（不修改全局设置）。
    pub fn set_export_1x(&mut self, enabled: bool) {
        if self.export.export_1x != enabled {
            self.export.export_1x = enabled;
            self.export_1x_overridden = true;
            self.dirty = true;
        } else {
            self.export_1x_overridden = true;
        }
    }

    /// 将画布视口平滑居中至指定帧坐标点（OCR 搜索导航联动）。
    pub fn focus_frame_point(&mut self, point: crate::annotate::Point) {
        if self.canvas_rect.width() <= 0.0 || self.canvas_rect.height() <= 0.0 {
            return;
        }
        let scale = self.scale_for(self.canvas_rect);
        let (display, frame_offset) = self.display_geometry_for_scale(scale);
        let desired =
            display / 2.0 - (frame_offset + Vec2::new(point.x as f32, point.y as f32) * scale);
        let clamped = clamped_pan_with(desired, self.image_viewport(self.canvas_rect), display);
        self.pan_target = Some(clamped);
        self.dirty = true;
    }

    fn advance_pan_animation(&mut self, ctx: &egui::Context) {
        let Some(target) = self.pan_target else {
            return;
        };
        let delta = target - self.pan;
        if delta.length() < 0.75 {
            self.pan = target;
            self.pan_target = None;
            return;
        }
        let dt = ctx.input(|input| input.stable_dt).clamp(1.0 / 240.0, 0.1);
        let factor = (dt * 16.0).clamp(0.45, 1.0);
        self.pan += delta * factor;
        if (target - self.pan).length() < 0.75 {
            self.pan = target;
            self.pan_target = None;
        } else {
            ctx.request_repaint();
        }
        self.dirty = true;
    }

    /// 当存在像素类标注（马赛克/模糊/放大镜/擦除）、像素类草稿，或美化圆角开启且存在标注时，
    /// 将需要烘焙的标注按原始 Z-order 合成到底图纹理：
    /// - 拖拽新建草稿或拖拽缩放/移动已有图元时，将静态前缀 `base_slice` 缓存为 `pre_draft_rgba`，
    ///   拖动期间零全图克隆与零重复重烘；
    /// - 仅还原上一帧脏区并增量重算受影响的局部区域，通过 `set_partial` 局部更新 GPU 纹理，
    ///   显著降低 4K 截图绘制与缩放/移动拖动帧耗时（R9）。
    fn update_pixel_preview(
        &mut self,
        ctx: &egui::Context,
        ops: &[Annotation],
        draft: Option<&Annotation>,
        active_edit_index: Option<usize>,
        force_bake_all: bool,
    ) -> Option<PixelPreviewBake> {
        let has_overlays = !self.overlays.is_empty();
        let Some((baked_prefix, draft_baked)) =
            pixel_bake_plan_ex(ops, draft, force_bake_all, has_overlays)
        else {
            if self.baked_texture.is_some()
                || self.baked_key.is_some()
                || self.pre_draft_rgba.is_some()
                || self.composited_base_frame.is_some()
            {
                self.clear_pixel_bake_cache();
            }
            return None;
        };
        let committed_slice = &ops[..baked_prefix];
        let active_draft = draft_baked.then_some(draft).flatten();
        let ov_key = overlay_key(&self.overlays);

        let exact_hit =
            self.baked_key
                .as_ref()
                .is_some_and(|(rev, prev_ov, prev_ops, prev_draft)| {
                    *rev == self.frame_rev
                        && *prev_ov == ov_key
                        && prev_ops.as_slice() == committed_slice
                        && prev_draft.as_ref() == active_draft
                });
        if exact_hit && self.baked_texture.is_some() {
            return Some(PixelPreviewBake {
                baked_prefix,
                draft_baked,
            });
        }

        // 若存在叠图，将 `composite_overlays` 结果作为烘焙底图（与导出管线严格同源：先叠图、再标注、再美化）。
        let effective_source: Arc<Frame> = if !has_overlays {
            self.composited_base_key = None;
            self.composited_base_frame = None;
            Arc::clone(self.source_frame.as_ref()?)
        } else {
            let need_recomposite = self
                .composited_base_key
                .as_ref()
                .is_none_or(|(rev, prev_ov)| *rev != self.frame_rev || *prev_ov != ov_key);
            if need_recomposite || self.composited_base_frame.is_none() {
                let source = self.source_frame.as_ref()?;
                let composited = composite_overlays(source, &self.overlays);
                self.composited_base_frame = Some(Arc::new(composited));
                self.composited_base_key = Some((self.frame_rev, ov_key.clone()));
            }
            Arc::clone(self.composited_base_frame.as_ref()?)
        };

        // 切分静态底图前缀、当前正在编辑/拖画的动态图元，以及其上方受影响的静态尾段。
        let (base_slice, edited_op, edited_is_draft, tail_after) = if active_draft.is_some() {
            (committed_slice, active_draft, true, &committed_slice[0..0])
        } else if let Some(edit_idx) = active_edit_index.filter(|&idx| idx < baked_prefix) {
            (
                &committed_slice[..edit_idx],
                Some(&committed_slice[edit_idx]),
                false,
                &committed_slice[edit_idx + 1..],
            )
        } else {
            (committed_slice, None, false, &committed_slice[0..0])
        };

        // R3: 参与烘焙的图元存在多个聚光灯且被切分到编辑项或尾段时，不可分步调用单图元 `apply_annotation`
        // （否则各聚光灯独立压暗外部会互相压暗并双重压暗背景），回退为整组并集单次烘焙。
        let spotlight_count = committed_slice
            .iter()
            .filter(|op| matches!(op, Annotation::Spotlight { .. }))
            .count()
            + usize::from(matches!(active_draft, Some(Annotation::Spotlight { .. })));
        let split_has_spotlight = matches!(edited_op, Some(Annotation::Spotlight { .. }))
            || tail_after
                .iter()
                .any(|op| matches!(op, Annotation::Spotlight { .. }));
        let force_union_bake = spotlight_count >= 2 && split_has_spotlight;

        let mut need_full_upload = self.baked_texture.is_none();
        let upload_dirty = if force_union_bake {
            self.working_rgba =
                render_union_bake_rgba(&effective_source, committed_slice, active_draft);
            self.working_tail_key = None;
            self.last_draft_dirty = None;
            need_full_upload = true;
            None
        } else {
            // 1. 维护静态前缀 `pre_draft_rgba` 缓存：仅在帧、叠图或静态前缀变化时重建。
            let base_hit = self
                .pre_draft_key
                .as_ref()
                .is_some_and(|(rev, prev_ov, prev_ops)| {
                    *rev == self.frame_rev && *prev_ov == ov_key && prev_ops.as_slice() == base_slice
                });
            if !base_hit || self.pre_draft_rgba.is_none() {
                let base = render_committed_bake_rgba(&effective_source, base_slice);
                self.pre_draft_rgba = Some(Arc::new(base));
                self.pre_draft_key = Some((self.frame_rev, ov_key.clone(), base_slice.to_vec()));
                self.working_tail_key = None;
                self.last_draft_dirty = None;
                need_full_upload = true;
            }

            let base_arc = self.pre_draft_rgba.as_ref()?;
            let tail_after_hit = self.working_tail_key.as_deref() == Some(tail_after);
            if !tail_after_hit || self.working_rgba.len() != base_arc.len() {
                self.working_rgba.clear();
                self.working_rgba.extend_from_slice(base_arc);
                if let Some(op) = edited_op {
                    if edited_is_draft || op.is_exportable() {
                        let _ = crate::annotate::raster::apply_annotation(
                            &mut self.working_rgba,
                            effective_source.width,
                            effective_source.height,
                            effective_source.scale,
                            op,
                        );
                    }
                }
                for op in tail_after {
                    if op.is_exportable() {
                        let _ = crate::annotate::raster::apply_annotation(
                            &mut self.working_rgba,
                            effective_source.width,
                            effective_source.height,
                            effective_source.scale,
                            op,
                        );
                    }
                }
                self.last_draft_dirty = edited_op.and_then(|op| {
                    if edited_is_draft || op.is_exportable() {
                        annotation_dirty_rect(
                            op,
                            effective_source.width,
                            effective_source.height,
                            effective_source.scale,
                        )
                    } else {
                        None
                    }
                });
                self.working_tail_key = Some(tail_after.to_vec());
                need_full_upload = true;
                None
            } else {
                // 2. 增量还原并重算当前脏矩形（含其上方交叠尾段）。
                let (dirty, next_dirty) = apply_tail_incremental(
                    &mut self.working_rgba,
                    base_arc,
                    effective_source.width,
                    effective_source.height,
                    effective_source.scale,
                    self.last_draft_dirty,
                    edited_op,
                    edited_is_draft,
                    tail_after,
                );
                self.last_draft_dirty = next_dirty;
                dirty
            }
        };

        let max_side = ctx.input(|i| i.max_texture_side).max(1024) as u32;
        // 3. 按需全量或局部 `set_partial` 上传纹理（仅全量上传分支克隆/降采样整幅像素，避免局部更新退化）。
        if need_full_upload
            || effective_source.width > max_side
            || effective_source.height > max_side
        {
            let image = color_image_clamped_to_max_side(
                effective_source.width,
                effective_source.height,
                &self.working_rgba,
                max_side,
            );
            if let Some(handle) = self.baked_texture.as_mut() {
                handle.set(image, egui::TextureOptions::LINEAR);
            } else {
                self.baked_texture = Some(ctx.load_texture(
                    "preview-image-baked",
                    image,
                    egui::TextureOptions::LINEAR,
                ));
            }
        } else if let (Some(handle), Some(dirty)) = (self.baked_texture.as_mut(), upload_dirty) {
            if dirty.width > 0 && dirty.height > 0 {
                let patch = extract_rgba_patch(&self.working_rgba, effective_source.width, dirty);
                let patch_image = egui::ColorImage::from_rgba_unmultiplied(
                    [dirty.width as usize, dirty.height as usize],
                    &patch,
                );
                handle.set_partial(
                    [dirty.x as usize, dirty.y as usize],
                    patch_image,
                    egui::TextureOptions::LINEAR,
                );
            }
        }

        self.baked_key = Some((
            self.frame_rev,
            ov_key,
            committed_slice.to_vec(),
            active_draft.cloned(),
        ));
        self.baked_texture.is_some().then_some(PixelPreviewBake {
            baked_prefix,
            draft_baked,
        })
    }

    /// 缓存本地美化壁纸的 GPU 纹理（按路径/模糊/适配/目标尺寸键控，最大边 1024px 保显存）。
    fn update_bg_image_texture(
        &mut self,
        ctx: &egui::Context,
        options: &crate::beautify::BeautifyOptions,
        output_w: u32,
        output_h: u32,
    ) -> Option<egui::TextureId> {
        let crate::beautify::BeautifyBackgroundMode::Image { path, blur, fit } =
            &options.background_mode
        else {
            self.bg_image_missing = false;
            self.bg_decoded_cache = None;
            self.bg_fitted_cache = None;
            return None;
        };
        let trimmed = path.trim();
        if trimmed.is_empty() {
            self.bg_image_missing = false;
            self.bg_image_key = None;
            self.bg_image_texture = None;
            self.bg_decoded_cache = None;
            self.bg_fitted_cache = None;
            return None;
        }
        let max_preview_edge = 1024u32;
        let max_dim = output_w.max(output_h).max(1);
        let (tw, th) = if max_dim > max_preview_edge {
            let s = f64::from(max_preview_edge) / f64::from(max_dim);
            (
                ((f64::from(output_w) * s).round() as u32).max(2),
                ((f64::from(output_h) * s).round() as u32).max(2),
            )
        } else {
            (output_w.max(2), output_h.max(2))
        };
        let blur_q = (blur.clamp(0.0, crate::beautify::MAX_BG_IMAGE_BLUR) * 10.0).round() as u32;
        let scale_q = (crate::beautify::effective_scale(self.frame_scale()) * 100.0).round() as u32;
        let key = (trimmed.to_string(), blur_q.wrapping_mul(1000).wrapping_add(scale_q), *fit, tw, th);
        if self.bg_image_key.as_ref() != Some(&key) {
            let (fallback_rgb, _) = crate::beautify::preset_colors(&options.preset);
            let beautify_s = crate::beautify::effective_scale(self.frame_scale());
            let phys_blur = (*blur * beautify_s).min(crate::beautify::MAX_BG_IMAGE_BLUR * 2.0);
            let scaled_blur = if max_dim > max_preview_edge {
                phys_blur * (tw.max(th) as f32 / max_dim as f32)
            } else {
                phys_blur
            };
            let mtime = std::fs::metadata(trimmed)
                .ok()
                .and_then(|meta| meta.modified().ok())
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as u64);
            let decoded_hit = self
                .bg_decoded_cache
                .as_ref()
                .is_some_and(|(p, m, _)| p == trimmed && *m == mtime);
            if !decoded_hit {
                match crate::beautify::decode_wallpaper_file(trimmed) {
                    Ok(img) => {
                        self.bg_decoded_cache = Some((trimmed.to_string(), mtime, img));
                        self.bg_fitted_cache = None;
                    }
                    Err(_) => {
                        self.bg_decoded_cache = None;
                        self.bg_fitted_cache = None;
                        self.bg_image_missing = true;
                        self.bg_image_texture = None;
                        self.bg_image_key = Some(key);
                        return None;
                    }
                }
            }
            let fitted_hit = self.bg_fitted_cache.as_ref().is_some_and(|cached| {
                cached.path == trimmed
                    && cached.mtime == mtime
                    && cached.fit == *fit
                    && cached.width == tw
                    && cached.height == th
                    && cached.fallback_rgb == fallback_rgb
            });
            if !fitted_hit {
                if let Some((_, _, decoded)) = self.bg_decoded_cache.as_ref() {
                    let fitted = crate::beautify::fit_decoded_wallpaper_rgba(
                        decoded,
                        tw,
                        th,
                        *fit,
                        fallback_rgb,
                    );
                    self.bg_fitted_cache = Some(BgFittedCache {
                        path: trimmed.to_string(),
                        mtime,
                        fit: *fit,
                        width: tw,
                        height: th,
                        fallback_rgb,
                        rgba: fitted,
                    });
                }
            }
            let rendered = self
                .bg_fitted_cache
                .as_ref()
                .ok_or_else(String::new)
                .and_then(|cached| {
                    crate::beautify::blur_fitted_wallpaper_rgba(&cached.rgba, tw, th, scaled_blur)
                });
            match rendered {
                Ok(rgba) => {
                    let image =
                        egui::ColorImage::from_rgba_unmultiplied([tw as usize, th as usize], &rgba);
                    if let Some(handle) = self.bg_image_texture.as_mut() {
                        handle.set(image, egui::TextureOptions::LINEAR);
                    } else {
                        self.bg_image_texture = Some(ctx.load_texture(
                            "preview-beautify-bg",
                            image,
                            egui::TextureOptions::LINEAR,
                        ));
                    }
                    self.bg_image_missing = false;
                    self.bg_image_key = Some(key);
                }
                Err(_) => {
                    self.bg_image_missing = true;
                    self.bg_image_texture = None;
                    self.bg_image_key = Some(key);
                }
            }
        }
        self.bg_image_texture.as_ref().map(|t| t.id())
    }

    fn upload_pending(&mut self, ctx: &egui::Context) {
        if !std::mem::take(&mut self.upload_pending) {
            return;
        }
        let Some(frame) = self.source_frame.as_ref() else {
            return;
        };
        let expected = frame.width as usize * frame.height as usize * 4;
        if frame.width == 0 || frame.height == 0 || frame.rgba.len() != expected {
            self.load_error = Some(i18n::t("preview.note.image_failed"));
            self.loaded = false;
            return;
        }
        let max_side = ctx.input(|i| i.max_texture_side).max(1024) as u32;
        let image =
            color_image_clamped_to_max_side(frame.width, frame.height, &frame.rgba, max_side);
        self.texture = Some(ctx.load_texture("preview-image", image, egui::TextureOptions::LINEAR));
        self.loaded = true;
        self.load_error = None;
        self.dirty = true;
    }

    fn image_size(&self) -> Vec2 {
        Vec2::new(self.size.0 as f32, self.size.1 as f32)
    }

    /// Use the same unobstructed viewport for fitting, zoom anchors, panning and OCR.
    /// Retain the last measurement while text or a tool menu temporarily hides the style row.
    fn image_viewport(&self, mut rect: Rect) -> Rect {
        if !self.canvas_rect.is_positive() {
            return rect;
        }
        let height = rect.height().max(0.0);
        let top = if rect.width() < 560.0 { 44.0_f32 } else { 12.0 };
        rect.min.y += top.min(height * 0.16);
        rect.max.y -= self.controls_height.min(height * 0.52);
        rect
    }

    /// 返回指定缩放倍率下的画布显示尺寸与原图在美化画布中的左上偏移。
    /// 美化开启时使用 `beautify::layout_for_scale` 按 `frame.scale` 计算真实输出宽高，保证 1×/2×/3× 与导出比例一致。
    fn display_geometry_for_scale(&self, scale: f32) -> (Vec2, Vec2) {
        if self.export.apply_beautify {
            let layout = crate::beautify::layout_for_scale(
                self.size.0,
                self.size.1,
                &self.export.beautify,
                self.frame_scale(),
            );
            (
                Vec2::new(layout.output_width as f32, layout.output_height as f32) * scale,
                Vec2::new(layout.origin_x as f32, layout.origin_y as f32) * scale,
            )
        } else {
            (self.image_size() * scale, Vec2::ZERO)
        }
    }

    fn is_tall_scrollable(&self, rect: Rect) -> bool {
        let (output, _) = self.display_geometry_for_scale(1.0);
        let viewport = self.image_viewport(rect);
        output.x > 0.0
            && output.y > 0.0
            && viewport.height() > 0.0
            && (self.long_capture || (output.y > output.x * 2.2 && output.y > viewport.height()))
    }

    fn scale_for(&self, rect: Rect) -> f32 {
        let size = self.image_size();
        if size.x <= 0.0 || size.y <= 0.0 || rect.width() <= 0.0 || rect.height() <= 0.0 {
            return 1.0;
        }
        match self.zoom {
            ZoomMode::Manual(scale) => scale.clamp(ZOOM_STEPS[0], ZOOM_STEPS[ZOOM_STEPS.len() - 1]),
            ZoomMode::Fit => {
                let (output, _) = self.display_geometry_for_scale(1.0);
                let viewport = self.image_viewport(rect);
                let margin = (viewport.width().min(viewport.height()) * 0.04).min(16.0);
                let avail = viewport.shrink(margin).size();
                if self.is_tall_scrollable(rect) {
                    (avail.x / output.x).min(1.0)
                } else {
                    (avail / output).min_elem().min(1.0)
                }
            }
        }
    }

    fn frame_view(&self, rect: Rect) -> FrameView {
        let scale = self.scale_for(rect);
        let rect = self.image_viewport(rect);
        let (display, frame_offset) = self.display_geometry_for_scale(scale);
        let pan = clamped_pan_with(self.pan, rect, display);
        let origin = rect.center() - display / 2.0 + pan + frame_offset;
        FrameView { origin, scale }
    }

    fn ensure_tall_top_alignment(&mut self, rect: Rect) {
        if !self.align_top_on_fit || !rect.is_positive() {
            return;
        }
        self.align_top_on_fit = false;
        if self.zoom == ZoomMode::Fit && self.is_tall_scrollable(rect) {
            let scale = self.scale_for(rect);
            let viewport = self.image_viewport(rect);
            let (display, _) = self.display_geometry_for_scale(scale);
            let max_y = ((display.y - viewport.height()) / 2.0).max(0.0);
            self.pan = Vec2::new(0.0, max_y);
        }
    }

    fn is_fit(&self) -> bool {
        matches!(self.zoom, ZoomMode::Fit)
    }

    fn zoom_percent(&self, rect: Rect) -> f32 {
        self.scale_for(rect) * 100.0
    }

    fn zoom_step(&mut self, rect: Rect, zoom_in: bool, anchor: Option<Pos2>) {
        let current = self.scale_for(rect);
        let next = if zoom_in {
            ZOOM_STEPS
                .iter()
                .copied()
                .find(|step| *step > current + 0.001)
                .unwrap_or(*ZOOM_STEPS.last().unwrap())
        } else {
            ZOOM_STEPS
                .iter()
                .rev()
                .copied()
                .find(|step| *step < current - 0.001)
                .unwrap_or(ZOOM_STEPS[0])
        };
        self.set_scale(rect, next, anchor);
    }

    /// 以 `anchor` 为不动点切换缩放倍率；`anchor` 下的图像坐标保持不变。
    fn set_scale(&mut self, rect: Rect, scale: f32, anchor: Option<Pos2>) {
        let scale = scale.clamp(ZOOM_STEPS[0], ZOOM_STEPS[ZOOM_STEPS.len() - 1]);
        let before = self.frame_view(rect);
        let rect = self.image_viewport(rect);
        let anchor = anchor.unwrap_or_else(|| rect.center());
        let (fx, fy) = before.to_frame(anchor);
        self.zoom = ZoomMode::Manual(scale);
        let (display, frame_offset) = self.display_geometry_for_scale(scale);
        let pan = anchor - rect.center() + display / 2.0
            - (frame_offset + Vec2::new(fx as f32, fy as f32) * scale);
        self.pan = clamped_pan_with(pan, rect, display);
        self.pan_target = None;
        self.dirty = true;
    }

    fn toggle_fit(&mut self, rect: Rect) {
        if self.is_fit() {
            self.set_scale(rect, 1.0, None);
        } else {
            self.zoom = ZoomMode::Fit;
            self.pan = Vec2::ZERO;
            self.pan_target = None;
            self.align_top_on_fit = true;
            self.ensure_tall_top_alignment(rect);
        }
        self.dirty = true;
    }

    fn fit(&mut self) {
        self.zoom = ZoomMode::Fit;
        self.pan = Vec2::ZERO;
        self.pan_target = None;
        self.align_top_on_fit = true;
        self.dirty = true;
    }

    fn crop_rect_pixels(&self) -> Option<(u32, u32, u32, u32)> {
        let crop = self.crop?;
        let (x, y, width, height) = crop.rect();
        let x0 = x.round().clamp(0.0, f64::from(self.size.0)) as u32;
        let y0 = y.round().clamp(0.0, f64::from(self.size.1)) as u32;
        let x1 = (x + width).round().clamp(0.0, f64::from(self.size.0)) as u32;
        let y1 = (y + height).round().clamp(0.0, f64::from(self.size.1)) as u32;
        Some((x0, y0, x1.saturating_sub(x0), y1.saturating_sub(y0)))
    }

    fn enter_crop(&mut self) {
        self.crop = Some(CropState::from_bounds(
            f64::from(self.size.0) * 0.1,
            f64::from(self.size.1) * 0.1,
            f64::from(self.size.0) * 0.8,
            f64::from(self.size.1) * 0.8,
        ));
        self.editor.more_open = false;
        self.editor.custom_color_open = false;
        self.editor.cancel_text();
        self.dirty = true;
    }

    fn exit_crop(&mut self) {
        if self.crop.take().is_some() {
            self.dirty = true;
        }
    }
}

fn color_image_clamped_to_max_side(
    width: u32,
    height: u32,
    rgba: &[u8],
    max_side: u32,
) -> egui::ColorImage {
    let longest = width.max(height);
    if longest <= max_side || max_side == 0 {
        return egui::ColorImage::from_rgba_unmultiplied(
            [width as usize, height as usize],
            rgba,
        );
    }
    let ratio = f64::from(max_side) / f64::from(longest);
    let tw = ((f64::from(width) * ratio).floor() as u32).clamp(1, max_side);
    let th = ((f64::from(height) * ratio).floor() as u32).clamp(1, max_side);
    if let Some(src) = image::ImageBuffer::<image::Rgba<u8>, &[u8]>::from_raw(width, height, rgba) {
        let resized = image::imageops::resize(&src, tw, th, image::imageops::FilterType::Triangle);
        return egui::ColorImage::from_rgba_unmultiplied(
            [tw as usize, th as usize],
            resized.as_raw(),
        );
    }
    egui::ColorImage::from_rgba_unmultiplied([width as usize, height as usize], rgba)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PixelPreviewBake {
    baked_prefix: usize,
    draft_baked: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PixelDirtyRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl PixelDirtyRect {
    pub(crate) fn from_bounds(
        x0: f64,
        y0: f64,
        x1: f64,
        y1: f64,
        pad: f64,
        frame_w: u32,
        frame_h: u32,
    ) -> Option<Self> {
        if frame_w == 0 || frame_h == 0 {
            return None;
        }
        let left = (x0.min(x1) - pad).floor().clamp(0.0, f64::from(frame_w)) as u32;
        let top = (y0.min(y1) - pad).floor().clamp(0.0, f64::from(frame_h)) as u32;
        let right = (x0.max(x1) + pad).ceil().clamp(0.0, f64::from(frame_w)) as u32;
        let bottom = (y0.max(y1) + pad).ceil().clamp(0.0, f64::from(frame_h)) as u32;
        if right <= left || bottom <= top {
            return None;
        }
        Some(Self {
            x: left,
            y: top,
            width: right - left,
            height: bottom - top,
        })
    }

    pub(crate) fn union(self, other: Self) -> Self {
        let x0 = self.x.min(other.x);
        let y0 = self.y.min(other.y);
        let x1 = (self.x + self.width).max(other.x + other.width);
        let y1 = (self.y + self.height).max(other.y + other.height);
        Self {
            x: x0,
            y: y0,
            width: x1.saturating_sub(x0),
            height: y1.saturating_sub(y0),
        }
    }

    pub(crate) fn intersects(self, other: Self) -> bool {
        let ax1 = self.x.saturating_add(self.width);
        let ay1 = self.y.saturating_add(self.height);
        let bx1 = other.x.saturating_add(other.width);
        let by1 = other.y.saturating_add(other.height);
        self.x < bx1 && other.x < ax1 && self.y < by1 && other.y < ay1
    }

    pub(crate) fn expanded(self, pad: u32, frame_w: u32, frame_h: u32) -> Self {
        let x0 = self.x.saturating_sub(pad);
        let y0 = self.y.saturating_sub(pad);
        let x1 = self
            .x
            .saturating_add(self.width)
            .saturating_add(pad)
            .min(frame_w);
        let y1 = self
            .y
            .saturating_add(self.height)
            .saturating_add(pad)
            .min(frame_h);
        Self {
            x: x0,
            y: y0,
            width: x1.saturating_sub(x0),
            height: y1.saturating_sub(y0),
        }
    }
}

fn is_pixel_effect(op: &Annotation) -> bool {
    matches!(
        op,
        Annotation::Mosaic { .. }
            | Annotation::MosaicBrush { .. }
            | Annotation::Blur { .. }
            | Annotation::BlurBrush { .. }
            | Annotation::Magnifier { .. }
            | Annotation::Erase { .. }
    )
}

/// 计算需要按原始 Z-order 烘焙到预览底图的图元前缀。
/// - `force_bake_all`（如美化圆角开启时）：有任意标注、草稿或叠图即全部烘焙，使所有矢量、像素标注与叠图统一受圆角裁切；
/// - 否则若存在像素类草稿：全部既有 `ops` + 该草稿均按顺序烘焙（`draft_baked = true`）；
/// - 否则若 `ops` 含像素类图元：定位最后一个像素类图元 `last_pixel`，烘焙 `ops[..=last_pixel]`；
/// - 其余情况无需烘焙，直接走零开销原图纹理 + 叠图/矢量叠加路径。
fn pixel_bake_plan_ex(
    ops: &[Annotation],
    draft: Option<&Annotation>,
    force_bake_all: bool,
    has_overlays: bool,
) -> Option<(usize, bool)> {
    if force_bake_all && (!ops.is_empty() || draft.is_some() || has_overlays) {
        return Some((ops.len(), draft.is_some()));
    }
    let draft_is_pixel = draft.is_some_and(is_pixel_effect);
    let draft_is_spotlight = draft.is_some_and(|op| matches!(op, Annotation::Spotlight { .. }));
    if draft_is_pixel {
        return Some((ops.len(), true));
    }
    let last_pixel = ops.iter().rposition(is_pixel_effect)?;
    let prefix = last_pixel + 1;
    // 若前缀已含聚光灯且其后仍有聚光灯（或聚光灯草稿），统一纳入烘焙确保多聚光灯按并集计算不互相压暗。
    let spotlight_in_prefix = ops[..prefix]
        .iter()
        .any(|op| matches!(op, Annotation::Spotlight { .. }));
    if spotlight_in_prefix {
        let spotlight_after = ops[prefix..]
            .iter()
            .any(|op| matches!(op, Annotation::Spotlight { .. }));
        if spotlight_after || draft_is_spotlight {
            return Some((ops.len(), draft_is_spotlight));
        }
    }
    Some((prefix, false))
}

fn render_committed_bake_rgba(source: &Frame, committed_ops: &[Annotation]) -> Vec<u8> {
    let mut rgba = source.rgba.clone();
    let _ = crate::annotate::raster::apply_annotations(
        &mut rgba,
        source.width,
        source.height,
        source.scale,
        committed_ops,
    );
    rgba
}

/// 将已提交前缀与可选草稿合并后单次调用 `apply_annotations` 烘焙，保证多聚光灯按并集镂空计算不互相压暗。
fn render_union_bake_rgba(
    source: &Frame,
    committed_ops: &[Annotation],
    active_draft: Option<&Annotation>,
) -> Vec<u8> {
    let mut combined = Vec::with_capacity(committed_ops.len() + usize::from(active_draft.is_some()));
    combined.extend_from_slice(committed_ops);
    if let Some(draft) = active_draft {
        combined.push(draft.clone());
    }
    render_committed_bake_rgba(source, &combined)
}

/// 估算单个图元可能改写的保守像素包围盒（用于增量还原与 `set_partial` 局部上传）。
/// 覆盖所有 `Annotation` 变体的真实光栅化范围（含粗线宽箭头/荧光笔、像素标尺读数胶囊与端点刻度、
/// 序号投影与外描边、文字底块与气泡尾尖），杜绝局部更新裁切或残影。
pub(crate) fn annotation_dirty_rect(
    op: &Annotation,
    frame_w: u32,
    frame_h: u32,
    scale: f64,
) -> Option<PixelDirtyRect> {
    let polyline_bounds = |points: &[crate::annotate::Point]| -> Option<(f64, f64, f64, f64)> {
        let first = points.first()?;
        let (mut min_x, mut min_y, mut max_x, mut max_y) = (first.x, first.y, first.x, first.y);
        for p in points {
            min_x = min_x.min(p.x);
            min_y = min_y.min(p.y);
            max_x = max_x.max(p.x);
            max_y = max_y.max(p.y);
        }
        Some((min_x, min_y, max_x, max_y))
    };

    match op {
        Annotation::Mosaic {
            x,
            y,
            width,
            height,
            ..
        }
        | Annotation::Blur {
            x,
            y,
            width,
            height,
            ..
        }
        | Annotation::Erase {
            x,
            y,
            width,
            height,
            ..
        }
        | Annotation::Sticker {
            x,
            y,
            width,
            height,
            ..
        } => PixelDirtyRect::from_bounds(*x, *y, *x + *width, *y + *height, 2.0, frame_w, frame_h),
        Annotation::Magnifier {
            x,
            y,
            width,
            height,
            ..
        } => {
            let pad = f64::from(crate::annotate::raster::resolve_stroke(scale, None)) * 0.5 + 4.0;
            PixelDirtyRect::from_bounds(*x, *y, *x + *width, *y + *height, pad, frame_w, frame_h)
        }
        Annotation::Spotlight { .. } => {
            // 聚光灯压暗选区外部，影响整幅画面。
            (frame_w > 0 && frame_h > 0).then_some(PixelDirtyRect {
                x: 0,
                y: 0,
                width: frame_w,
                height: frame_h,
            })
        }
        Annotation::Rect {
            x,
            y,
            width,
            height,
            stroke_width,
            ..
        }
        | Annotation::Ellipse {
            x,
            y,
            width,
            height,
            stroke_width,
            ..
        } => {
            let pad =
                f64::from(crate::annotate::raster::resolve_stroke(scale, *stroke_width)) * 0.5
                    + 4.0;
            PixelDirtyRect::from_bounds(*x, *y, *x + *width, *y + *height, pad, frame_w, frame_h)
        }
        Annotation::Line {
            from,
            to,
            stroke_width,
            ..
        } => {
            let pad =
                f64::from(crate::annotate::raster::resolve_stroke(scale, *stroke_width)) * 0.5
                    + 4.0;
            PixelDirtyRect::from_bounds(from.x, from.y, to.x, to.y, pad, frame_w, frame_h)
        }
        Annotation::Arrow {
            from,
            to,
            stroke_width,
            curve_offset,
            ..
        } => {
            let thickness = crate::annotate::raster::resolve_stroke(scale, *stroke_width);
            let head = crate::annotate::raster::resolve_arrow_head(thickness);
            let mut min_x = from.x.min(to.x);
            let mut min_y = from.y.min(to.y);
            let mut max_x = from.x.max(to.x);
            let mut max_y = from.y.max(to.y);
            if let Some(ctrl) = crate::annotate::arrow_control_point(*from, *to, *curve_offset) {
                min_x = min_x.min(ctrl.x);
                min_y = min_y.min(ctrl.y);
                max_x = max_x.max(ctrl.x);
                max_y = max_y.max(ctrl.y);
            }
            let pad = f64::from(head) + f64::from(thickness) * 0.5 + 4.0;
            PixelDirtyRect::from_bounds(min_x, min_y, max_x, max_y, pad, frame_w, frame_h)
        }
        Annotation::Highlighter {
            points,
            stroke_width,
            ..
        } => {
            let (min_x, min_y, max_x, max_y) = polyline_bounds(points)?;
            let thickness = crate::annotate::raster::resolve_stroke(scale, *stroke_width) * 2.4;
            let pad = f64::from(thickness) * 0.5 + 4.0;
            PixelDirtyRect::from_bounds(min_x, min_y, max_x, max_y, pad, frame_w, frame_h)
        }
        Annotation::Pen {
            points,
            stroke_width,
            ..
        } => {
            let (min_x, min_y, max_x, max_y) = polyline_bounds(points)?;
            let thickness = crate::annotate::raster::resolve_stroke(scale, *stroke_width);
            let pad = f64::from(thickness) * 0.5 + 4.0;
            PixelDirtyRect::from_bounds(min_x, min_y, max_x, max_y, pad, frame_w, frame_h)
        }
        Annotation::MosaicBrush {
            points,
            radius,
            block,
        } => {
            let (min_x, min_y, max_x, max_y) = polyline_bounds(points)?;
            let pad = radius.abs() + f64::from((*block).max(2)) + 4.0;
            PixelDirtyRect::from_bounds(min_x, min_y, max_x, max_y, pad, frame_w, frame_h)
        }
        Annotation::BlurBrush {
            points,
            radius,
            sigma,
        } => {
            let (min_x, min_y, max_x, max_y) = polyline_bounds(points)?;
            let pad = radius.abs() + sigma.clamp(0.5, 64.0) + 4.0;
            PixelDirtyRect::from_bounds(min_x, min_y, max_x, max_y, pad, frame_w, frame_h)
        }
        Annotation::Number { x, y, size, .. } => {
            let dpi = scale.max(1.0);
            let radius = f64::from((*size as f32 * 0.5).clamp(7.0, 64.0));
            let ring = f64::from((1.5 * dpi as f32).clamp(1.2, 6.0));
            let pad = radius + ring * 0.5 + 0.5 * dpi + 4.0;
            PixelDirtyRect::from_bounds(
                *x - pad,
                *y - pad,
                *x + pad,
                *y + pad + 1.5 * dpi,
                0.0,
                frame_w,
                frame_h,
            )
        }
        Annotation::Text {
            x,
            y,
            text,
            size,
            background,
            ..
        } => {
            let px_size = (*size as f32).max(10.0);
            let (tw, th) = crate::annotate::raster::measure_text_bounds(text, px_size);
            let bg_x = if *background {
                (px_size * 0.32).max(4.0)
            } else {
                0.0
            };
            let bg_y = if *background {
                (px_size * 0.18).max(3.0)
            } else {
                0.0
            };
            let pad_x = f64::from(bg_x) + f64::from(px_size * 0.25) + 8.0;
            let pad_y = f64::from(bg_y) + f64::from(px_size * 0.25) + 8.0;
            PixelDirtyRect::from_bounds(
                *x - pad_x,
                *y - pad_y,
                *x + f64::from(tw) + pad_x,
                *y + f64::from(th) + pad_y,
                0.0,
                frame_w,
                frame_h,
            )
        }
        Annotation::Bubble {
            x,
            y,
            width,
            height,
            tail,
            ..
        } => {
            let geom = crate::annotate::bubble_geometry(*x, *y, *width, *height, *tail);
            let min_x = geom.x.min(geom.apex.0);
            let min_y = geom.y.min(geom.apex.1);
            let max_x = (geom.x + geom.width).max(geom.apex.0);
            let max_y = (geom.y + geom.height).max(geom.apex.1);
            let pad = f64::from(crate::annotate::raster::resolve_stroke(scale, None)) * 0.5 + 6.0;
            PixelDirtyRect::from_bounds(min_x, min_y, max_x, max_y, pad, frame_w, frame_h)
        }
        Annotation::Ruler {
            x1,
            y1,
            x2,
            y2,
            scale_factor,
            ..
        } => {
            let dpi = scale.max(1.0) as f32;
            let thickness = (2.0 * dpi).clamp(1.5, 8.0);
            let tick = (6.0 * dpi).clamp(5.0, 20.0);
            let line_pad = f64::from(tick + thickness * 0.5 + 3.0);
            let mut min_x = x1.min(*x2) - line_pad;
            let mut min_y = y1.min(*y2) - line_pad;
            let mut max_x = x1.max(*x2) + line_pad;
            let mut max_y = y1.max(*y2) + line_pad;

            let label = crate::annotate::format_ruler_label(*x2 - *x1, *y2 - *y1, *scale_factor);
            let font_size = (12.0 * dpi).clamp(11.0, 32.0);
            let (tw, th) = crate::annotate::raster::measure_text_bounds(&label, font_size);
            let pad_x = (6.0 * dpi).max(4.0);
            let pad_y = (3.0 * dpi).max(2.0);
            let pill_w = tw + pad_x * 2.0;
            let pill_h = th + pad_y * 2.0;
            let mid_x = (*x1 as f32 + *x2 as f32) * 0.5;
            let mid_y = (*y1 as f32 + *y2 as f32) * 0.5;
            let px = (mid_x - pill_w * 0.5).clamp(2.0, (frame_w as f32 - pill_w - 2.0).max(2.0));
            let py = (mid_y - pill_h * 0.5).clamp(2.0, (frame_h as f32 - pill_h - 2.0).max(2.0));
            min_x = min_x.min(f64::from(px) - 4.0);
            min_y = min_y.min(f64::from(py) - 4.0);
            max_x = max_x.max(f64::from(px + pill_w) + 4.0);
            max_y = max_y.max(f64::from(py + pill_h) + 4.0);
            PixelDirtyRect::from_bounds(min_x, min_y, max_x, max_y, 2.0, frame_w, frame_h)
        }
    }
}

fn copy_rgba_rect(dst: &mut [u8], src: &[u8], frame_w: u32, rect: PixelDirtyRect) {
    let stride = frame_w as usize * 4;
    let row_bytes = rect.width as usize * 4;
    let x_off = rect.x as usize * 4;
    for row in 0..rect.height as usize {
        let start = (rect.y as usize + row) * stride + x_off;
        if start + row_bytes <= dst.len() && start + row_bytes <= src.len() {
            dst[start..start + row_bytes].copy_from_slice(&src[start..start + row_bytes]);
        }
    }
}

fn extract_rgba_patch(rgba: &[u8], frame_w: u32, rect: PixelDirtyRect) -> Vec<u8> {
    let stride = frame_w as usize * 4;
    let row_bytes = rect.width as usize * 4;
    let x_off = rect.x as usize * 4;
    let mut patch = Vec::with_capacity(row_bytes * rect.height as usize);
    for row in 0..rect.height as usize {
        let start = (rect.y as usize + row) * stride + x_off;
        if start + row_bytes <= rgba.len() {
            patch.extend_from_slice(&rgba[start..start + row_bytes]);
        }
    }
    patch
}

/// 增量应用草稿或正在移动/缩放的已提交图元及其上方交叠尾段：
/// - 仅从 `base` 恢复受影响脏区 `region`（`prev_dirty ∪ curr_dirty` 及其在 `tail_after` 上的交叠闭包），
/// - 按原 Z-order 仅重算被编辑图元与交叠尾段图元（不触碰画面中其余不相交图元），
/// - 返回 `(需要局部上传的脏区, 本帧被编辑图元脏区)`。
#[allow(clippy::too_many_arguments)]
pub(crate) fn apply_tail_incremental(
    working: &mut [u8],
    base: &[u8],
    frame_w: u32,
    frame_h: u32,
    scale: f64,
    prev_dirty: Option<PixelDirtyRect>,
    edited: Option<&Annotation>,
    edited_is_draft: bool,
    tail_after: &[Annotation],
) -> (Option<PixelDirtyRect>, Option<PixelDirtyRect>) {
    let curr_dirty = edited.and_then(|op| {
        if edited_is_draft || op.is_exportable() {
            annotation_dirty_rect(op, frame_w, frame_h, scale)
        } else {
            None
        }
    });
    let Some(mut region) = (match (prev_dirty, curr_dirty) {
        (Some(a), Some(b)) => Some(a.union(b)),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    }) else {
        return (None, None);
    };

    let mut reapply = vec![false; tail_after.len()];
    if !tail_after.is_empty() {
        let tail_rects: Vec<Option<(PixelDirtyRect, PixelDirtyRect)>> = tail_after
            .iter()
            .map(|op| {
                if !op.is_exportable() {
                    return None;
                }
                let write_rect = annotation_dirty_rect(op, frame_w, frame_h, scale)?;
                let read_rect = if matches!(op, Annotation::Erase { color: None, .. }) {
                    write_rect.expanded(crate::annotate::ERASE_SAMPLE_RING, frame_w, frame_h)
                } else {
                    write_rect
                };
                Some((write_rect, read_rect))
            })
            .collect();
        loop {
            let mut grew = false;
            for (i, rects) in tail_rects.iter().enumerate() {
                if reapply[i] {
                    continue;
                }
                if let Some((write_rect, read_rect)) = *rects {
                    if read_rect.intersects(region) || write_rect.intersects(region) {
                        reapply[i] = true;
                        region = region.union(write_rect);
                        grew = true;
                    }
                }
            }
            if !grew {
                break;
            }
        }
    }

    copy_rgba_rect(working, base, frame_w, region);
    if let Some(op) = edited {
        if edited_is_draft || op.is_exportable() {
            let _ = crate::annotate::raster::apply_annotation(
                working, frame_w, frame_h, scale, op,
            );
        }
    }
    for (i, op) in tail_after.iter().enumerate() {
        if reapply[i] && op.is_exportable() {
            let _ = crate::annotate::raster::apply_annotation(
                working, frame_w, frame_h, scale, op,
            );
        }
    }
    (Some(region), curr_dirty)
}

/// 撤销一次变换所需的逆映射；`width`/`height` 是变换后的帧尺寸。
fn inverse_transform(forward: FrameTransform, width: u32, height: u32) -> FrameTransform {
    match forward {
        FrameTransform::RotateCw { .. } => FrameTransform::RotateCcw {
            width: f64::from(width),
        },
        FrameTransform::RotateCcw { .. } => FrameTransform::RotateCw {
            height: f64::from(height),
        },
        FrameTransform::FlipHorizontal { .. } => FrameTransform::FlipHorizontal {
            width: f64::from(width),
        },
        FrameTransform::FlipVertical { .. } => FrameTransform::FlipVertical {
            height: f64::from(height),
        },
        FrameTransform::Crop { dx, dy } => FrameTransform::Crop { dx: -dx, dy: -dy },
    }
}

fn clamped_pan_with(pan: Vec2, rect: Rect, display: Vec2) -> Vec2 {
    let max_x = ((display.x - rect.width()) / 2.0).max(0.0);
    let max_y = ((display.y - rect.height()) / 2.0).max(0.0);
    Vec2::new(pan.x.clamp(-max_x, max_x), pan.y.clamp(-max_y, max_y))
}

fn tool_mask(tools: &RegionTools) -> Vec<ToolId> {
    let mut enabled = vec![ToolId::Select];
    for (tool, on) in [
        (ToolId::Arrow, tools.arrow),
        (ToolId::Rect, tools.rect),
        (ToolId::Ellipse, tools.ellipse),
        (ToolId::Highlighter, tools.highlighter),
        (ToolId::Mosaic, tools.mosaic),
        (ToolId::Text, tools.text),
        (ToolId::Number, tools.number),
        (ToolId::Spotlight, tools.spotlight),
        (ToolId::Magnifier, tools.magnifier),
        (ToolId::Bubble, tools.bubble),
        (ToolId::Sticker, tools.sticker),
        (ToolId::Erase, tools.erase),
        (ToolId::Eyedropper, tools.eyedropper),
        (ToolId::Ruler, tools.ruler),
    ] {
        if on {
            enabled.push(tool);
        }
    }
    enabled
}

/// 根据当前帧的 egui 事件流更新跨帧 IME 组合态（R8）。
///
/// 返回 `(active_this_frame, next_composing)`:
/// - `active_this_frame`：进入本帧时已在组合态，或本帧包含任一 `Event::Ime(_)`
///   （含提交瞬间的 `Commit`），本帧不得将 `Enter`/`Esc`/短暂失焦视作确认或关闭文本框；
/// - `next_composing`：持久化至下一帧的组合态——非空 `Preedit` 置 `true`，
///   `Commit`/空 `Preedit`/`Disabled` 置 `false`，其余事件保持原态。
pub(crate) fn advance_ime_composing(was_composing: bool, events: &[egui::Event]) -> (bool, bool) {
    let mut composing = was_composing;
    let mut saw_ime_event = false;
    for event in events {
        if let egui::Event::Ime(ime) = event {
            saw_ime_event = true;
            match ime {
                egui::ImeEvent::Preedit { text, .. } => {
                    composing = !text.is_empty();
                }
                egui::ImeEvent::Commit(_) => {
                    composing = false;
                }
                _ => {}
            }
        }
    }
    (was_composing || saw_ime_event || composing, composing)
}

/// 画整个预览窗口。返回需要运行时执行的动作。
pub fn preview_ui(root: &mut Ui, view: &mut PreviewView) -> PreviewOutcome {
    view.upload_pending(root.ctx());
    view.reconcile_inspector();
    view.advance_pan_animation(root.ctx());
    if view.editor.text.is_some() {
        let (active, next) =
            root.input(|input| advance_ime_composing(view.ime_composing, &input.events));
        view.ime_active_frame = active;
        view.ime_composing = next;
    } else {
        view.ime_composing = false;
        view.ime_active_frame = false;
    }
    let palette = Palette::from_ui(root);
    let mut commands: Vec<PreviewCommand> = Vec::new();
    let mut close = false;

    keyboard(root, view, &mut commands, &mut close);

    egui::Panel::top("preview-top")
        .frame(
            EguiFrame::new()
                .fill(palette.card)
                .inner_margin(egui::Margin::symmetric(14, 8)),
        )
        .show(root, |ui| {
            top_bar(ui, view, &mut commands, &mut close);
            let bottom = ui.max_rect().bottom() + 8.0;
            let full = ui.clip_rect();
            ui.painter().line_segment(
                [Pos2::new(full.left(), bottom), Pos2::new(full.right(), bottom)],
                Stroke::new(1.0, palette.line),
            );
        });

    if let Some(active_tab) = view.inspector {
        egui::Panel::right("preview-inspector")
            .default_size(INSPECTOR_WIDTH)
            .size_range(280.0..=520.0)
            .resizable(true)
            .frame(
                EguiFrame::new()
                    .fill(palette.card)
                    .inner_margin(egui::Margin::same(16)),
            )
            .show(root, |ui| {
                let left = ui.max_rect().left() - 16.0;
                let full = ui.clip_rect();
                ui.painter().line_segment(
                    [Pos2::new(left, full.top()), Pos2::new(left, full.bottom())],
                    Stroke::new(1.0, palette.line),
                );
                inspector_panel(ui, view, active_tab, &mut commands);
            });
    }

    egui::CentralPanel::default()
        .frame(EguiFrame::new().fill(palette.bg).inner_margin(0))
        .show(root, |ui| {
            canvas(ui, view, &mut commands);
        });

    if view.defaults_dirty && !view.editor.custom_color_dragging {
        view.defaults_dirty = false;
        let after_defaults = view.editor.style.to_defaults();
        if after_defaults != view.defaults {
            view.defaults = after_defaults.clone();
            commands.push(PreviewCommand::SaveAnnotationDefaults(after_defaults));
        }
    }

    view.sync_editor_history();
    view.focused = root.ctx().memory(|memory| memory.focused());

    if close {
        return PreviewOutcome::Close;
    }
    if commands.is_empty() {
        PreviewOutcome::None
    } else {
        PreviewOutcome::Commands(commands)
    }
}

fn keyboard(
    root: &mut Ui,
    view: &mut PreviewView,
    commands: &mut Vec<PreviewCommand>,
    close: &mut bool,
) {
    if egui::Popup::is_any_open(root.ctx()) {
        if root.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Escape)) {
            egui::Popup::close_all(root.ctx());
            view.dirty = true;
        }
        return;
    }

    let typing = view.editor.text.is_some() || root.ctx().egui_wants_keyboard_input();
    let command = Modifiers::COMMAND;

    // Esc 与裁剪 Enter 先处理；裁剪模式随后整体让位，避免 Ctrl+S/Z/Delete
    // 等快捷键在选区调整期间生效（旧版 cropping 分支只认 Enter/Esc）。
    // R8: 文本框处于 IME 组合态时不得抢占 Escape，让输入法先取消候选词。
    let ime_guard_esc = view.editor.text.is_some() && view.ime_active_frame;
    if !ime_guard_esc && root.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Escape)) {
        if view.editor.text.is_some() {
            view.editor.cancel_text();
            view.ime_composing = false;
            view.ime_active_frame = false;
        } else if view.crop.is_some() {
            view.exit_crop();
        } else if view.editor.more_open {
            view.editor.more_open = false;
            view.dirty = true;
        } else if view.editor.custom_color_open {
            view.editor.custom_color_open = false;
            view.editor.custom_color_dragging = false;
            view.editor.commit_style_draft();
            view.dirty = true;
        } else if view.selected_overlay.is_some() {
            view.selected_overlay = None;
            view.overlay_drag = None;
            view.dirty = true;
        } else if view.editor.has_selection() {
            view.editor.clear_selection();
            view.dirty = true;
        } else if view.inspector.is_some() || view.ocr.open || view.qr.open {
            view.close_inspector();
        } else {
            *close = true;
        }
    }
    if view.crop.is_some() && root.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Enter))
    {
        if let Some((x, y, width, height)) = view.crop_rect_pixels() {
            if width >= MIN_CROP_EDGE && height >= MIN_CROP_EDGE {
                commands.push(PreviewCommand::Crop {
                    x,
                    y,
                    width,
                    height,
                });
            } else {
                view.set_note_key_params(
                    "preview.crop.too_small",
                    &[("detail", &MIN_CROP_EDGE.to_string())],
                );
            }
        }
    }
    if view.crop.is_some() {
        return;
    }

    // 文字输入中把 Ctrl+C / Ctrl+Z / Delete 留给输入框，不抢文本编辑语义；
    // 变换/识别进行中也拦截同步复制/保存/撤销，避免拿到半更新状态。
    let copy_and_close =
        !typing && !view.busy && root.input_mut(|input| input.consume_key(command, Key::Enter));
    if copy_and_close {
        commands.push(PreviewCommand::CopyAndClose);
        return;
    }
    let copy_pressed =
        !typing && !view.busy && root.input_mut(|input| input.consume_key(command, Key::C));
    if copy_pressed {
        // OCR 检视面板打开且在画布选中了文字时，Cmd/Ctrl+C 优先复制选中的 OCR 文本而非整张图片。
        if view.ocr.open && view.ocr.selected_text().is_some() {
            commands.push(PreviewCommand::CopyOcrSelected);
        } else {
            commands.push(PreviewCommand::Copy);
        }
    }
    let inspector_typing = typing && view.editor.text.is_none();
    if !inspector_typing
        && !view.busy
        && root.input_mut(|input| input.consume_key(command | Modifiers::SHIFT, Key::S))
    {
        commands.push(PreviewCommand::QuickSave);
    } else if !inspector_typing
        && !view.busy
        && root.input_mut(|input| input.consume_key(command, Key::S))
    {
        commands.push(PreviewCommand::Save);
    }
    let duplicate_pressed =
        !typing && !view.busy && root.input_mut(|input| input.consume_key(command, Key::D));
    if duplicate_pressed && view.editor.duplicate_selected() {
        view.dirty = true;
    }
    // R3: Cmd/Ctrl+A 全选画布标注图元（未开启 OCR/QR 时）
    let select_all_pressed = !typing
        && !view.busy
        && !view.ocr.open
        && !view.qr.open
        && root.input_mut(|input| input.consume_key(command, Key::A));
    if select_all_pressed && view.editor.select_all() {
        view.selected_overlay = None;
        view.dirty = true;
    }
    // R2: Cmd/Ctrl+V 从剪贴板粘贴图片作为画布叠图
    let paste_pressed =
        !typing && !view.busy && root.input_mut(|input| input.consume_key(command, Key::V));
    if paste_pressed {
        commands.push(PreviewCommand::PasteOverlay);
    }
    let redo_pressed = !typing
        && !view.busy
        && (root.input_mut(|input| input.consume_key(command | Modifiers::SHIFT, Key::Z))
            || root.input_mut(|input| input.consume_key(command, Key::Y)));
    if redo_pressed {
        match view.redo_unified() {
            UndoStepResult::AppliedFrame(frame) => {
                commands.push(PreviewCommand::SyncSessionFrame(frame));
            }
            UndoStepResult::Applied => {}
            UndoStepResult::Nothing if view.transform_can_redo => {
                commands.push(PreviewCommand::RedoTransform);
            }
            UndoStepResult::Nothing => {}
        }
    }
    let undo_pressed =
        !typing && !view.busy && root.input_mut(|input| input.consume_key(command, Key::Z));
    if undo_pressed {
        match view.undo_unified() {
            UndoStepResult::AppliedFrame(frame) => {
                commands.push(PreviewCommand::SyncSessionFrame(frame));
            }
            UndoStepResult::Applied => {}
            UndoStepResult::Nothing if view.transform_can_undo => {
                commands.push(PreviewCommand::UndoTransform);
            }
            UndoStepResult::Nothing => {}
        }
    }
    let delete_pressed = !typing
        && !view.busy
        && (root.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Delete))
            || root.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Backspace)));
    if delete_pressed && (view.delete_selected_overlay() || view.editor.delete_selected()) {
        view.dirty = true;
    }
    if !typing && !view.busy && (view.selected_overlay.is_some() || view.editor.has_selection()) {
        let shift = root.input(|input| input.modifiers.shift);
        let step = if shift { 10.0 } else { 1.0 };
        let nudge = if root.input_mut(|input| input.consume_key(Modifiers::NONE, Key::ArrowLeft))
            || root.input_mut(|input| input.consume_key(Modifiers::SHIFT, Key::ArrowLeft))
        {
            Some((-step, 0.0))
        } else if root.input_mut(|input| input.consume_key(Modifiers::NONE, Key::ArrowRight))
            || root.input_mut(|input| input.consume_key(Modifiers::SHIFT, Key::ArrowRight))
        {
            Some((step, 0.0))
        } else if root.input_mut(|input| input.consume_key(Modifiers::NONE, Key::ArrowUp))
            || root.input_mut(|input| input.consume_key(Modifiers::SHIFT, Key::ArrowUp))
        {
            Some((0.0, -step))
        } else if root.input_mut(|input| input.consume_key(Modifiers::NONE, Key::ArrowDown))
            || root.input_mut(|input| input.consume_key(Modifiers::SHIFT, Key::ArrowDown))
        {
            Some((0.0, step))
        } else {
            None
        };
        if let Some((dx, dy)) = nudge {
            if view.selected_overlay.is_some() {
                if view.nudge_selected_overlay(dx, dy) {
                    view.dirty = true;
                }
            } else if view.editor.nudge_selected(dx, dy) {
                view.dirty = true;
            }
        }
    }
    if typing || view.busy {
        return;
    }
    let recording = view.mode == CaptureMode::Recording;
    if !recording && root.input_mut(|input| input.consume_key(Modifiers::SHIFT, Key::C)) {
        if view.crop.is_some() {
            view.exit_crop();
        } else {
            view.enter_crop();
        }
    }
    // R2: Shift+H 水平翻转，Shift+V 垂直翻转
    if !recording && root.input_mut(|input| input.consume_key(Modifiers::SHIFT, Key::H)) {
        commands.push(PreviewCommand::FlipHorizontal);
    }
    if !recording && root.input_mut(|input| input.consume_key(Modifiers::SHIFT, Key::V)) {
        commands.push(PreviewCommand::FlipVertical);
    }
    // 叠放层级快捷键：有选中标注时 ] / [ 调整 Z-order；无选中时 [ / ] 步进当前工具线宽/字号/马赛克强度。
    if view.editor.selected_index().is_some() {
        if root.input_mut(|input| input.consume_key(Modifiers::SHIFT, Key::CloseBracket)) {
            if view.editor.bring_selected_to_front() {
                view.dirty = true;
            }
        } else if root.input_mut(|input| input.consume_key(Modifiers::NONE, Key::CloseBracket)) {
            if view.editor.bring_selected_forward() {
                view.dirty = true;
            }
        } else if root.input_mut(|input| input.consume_key(Modifiers::SHIFT, Key::OpenBracket)) {
            if view.editor.send_selected_to_back() {
                view.dirty = true;
            }
        } else if root.input_mut(|input| input.consume_key(Modifiers::NONE, Key::OpenBracket))
            && view.editor.send_selected_backward()
        {
            view.dirty = true;
        }
    } else if root.input_mut(|input| input.consume_key(Modifiers::NONE, Key::OpenBracket)) {
        step_active_tool_size(view, -1);
    } else if root.input_mut(|input| input.consume_key(Modifiers::NONE, Key::CloseBracket)) {
        step_active_tool_size(view, 1);
    }
    if view.editor.tool == ToolId::Eyedropper
        && root.input_mut(|input| input.consume_key(Modifiers::NONE, Key::F))
    {
        view.eyedropper_format = view.eyedropper_format.next();
        view.dirty = true;
    }
    if root.input_mut(|input| input.consume_key(Modifiers::NONE, Key::I)) {
        commands.push(PreviewCommand::Pin);
    }
    if root.input_mut(|input| input.consume_key(Modifiers::NONE, Key::O)) {
        if view.inspector == Some(InspectorTab::Ocr) || view.ocr.open {
            view.close_inspector();
        } else {
            view.show_ocr();
            view.ocr.start();
            commands.push(PreviewCommand::RecognizeOcr);
        }
    }
    if root.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Q)) {
        if view.inspector == Some(InspectorTab::Qr) || view.qr.open {
            view.close_inspector();
        } else {
            view.show_qr();
            view.qr.start();
            commands.push(PreviewCommand::RecognizeQr);
        }
    }
    if !recording && root.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Comma)) {
        commands.push(PreviewCommand::RotateLeft);
    }
    if !recording && root.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Period)) {
        commands.push(PreviewCommand::RotateRight);
    }
    // Ctrl/⌘+0 适应窗口，Ctrl/⌘+1 实际大小（100%）。
    if root.input_mut(|input| input.consume_key(Modifiers::COMMAND, Key::Num0)) {
        view.fit();
    }
    if root.input_mut(|input| input.consume_key(Modifiers::COMMAND, Key::Num1)) {
        let rect = if view.canvas_rect.width() > 0.0 {
            view.canvas_rect
        } else {
            root.ctx().content_rect()
        };
        view.set_scale(rect, 1.0, None);
    }
    // 数字键 1-9 快速切换核心标注工具（兼容 Snipaste/PixPin/ShareX 肌肉记忆）。
    const NUMBER_TOOLS: [(Key, ToolId); 9] = [
        (Key::Num1, ToolId::Select),
        (Key::Num2, ToolId::Rect),
        (Key::Num3, ToolId::Ellipse),
        (Key::Num4, ToolId::Arrow),
        (Key::Num5, ToolId::Highlighter),
        (Key::Num6, ToolId::Mosaic),
        (Key::Num7, ToolId::Text),
        (Key::Num8, ToolId::Number),
        (Key::Num9, ToolId::Spotlight),
    ];
    for (num_key, tool) in NUMBER_TOOLS {
        if root.input_mut(|input| input.consume_key(Modifiers::NONE, num_key))
            && view.editor.enabled.contains(&tool)
        {
            view.editor.select_tool(tool);
            view.dismiss_recognition();
            view.dirty = true;
        }
    }
    // 单键工具切换（V/A/R/E/H/M/T/N/S/G/C/K/X/D/U + L/P/B 模式）。
    for key in [
        Key::V,
        Key::A,
        Key::R,
        Key::E,
        Key::H,
        Key::M,
        Key::T,
        Key::N,
        Key::S,
        Key::G,
        Key::C,
        Key::K,
        Key::X,
        Key::D,
        Key::U,
        Key::L,
        Key::P,
        Key::B,
    ] {
        if root.input_mut(|input| input.consume_key(Modifiers::NONE, key)) {
            let Some(character) = key.name().chars().next() else {
                continue;
            };
            if let Some((tool, mode)) = super::annotation::registry::tool_for_key(character) {
                if view.editor.enabled.contains(&tool) {
                    view.editor.select_tool(tool);
                    if let Some(mode) = mode {
                        view.editor.set_mode(mode);
                    }
                    view.dismiss_recognition();
                    view.dirty = true;
                }
            }
            break;
        }
    }
}

/// `[` / `]` 在未选中图元时快速步进当前工具的线宽、字号、马赛克块或画笔半径。
fn step_active_tool_size(view: &mut PreviewView, delta: i32) {
    use super::annotation::registry::ToolMode;
    match view.editor.tool {
        ToolId::Text | ToolId::Bubble => {
            let curr = view.editor.style.text_size_value();
            let next = (curr + f64::from(delta) * 2.0).clamp(10.0, 96.0);
            view.editor.style.text_size = Some(next);
            view.defaults_dirty = true;
            view.dirty = true;
        }
        ToolId::Mosaic => match view.editor.mode {
            ToolMode::Mosaic => {
                let next = (view.editor.block as i32 + delta * 2).clamp(4, 36) as u32;
                view.editor.block = next;
                view.dirty = true;
            }
            ToolMode::Blur => {
                let next = (view.editor.blur_sigma + f64::from(delta) * 2.0).clamp(3.0, 48.0);
                view.editor.blur_sigma = next;
                view.dirty = true;
            }
            ToolMode::MosaicBrush | ToolMode::BlurBrush => {
                let next = (view.editor.brush_radius + f64::from(delta) * 4.0).clamp(6.0, 96.0);
                view.editor.brush_radius = next;
                view.dirty = true;
            }
            _ => {}
        },
        ToolId::Arrow | ToolId::Rect | ToolId::Ellipse | ToolId::Highlighter => {
            let curr = view.editor.style.width_value().unwrap_or(3.0);
            let next = (curr + f64::from(delta)).clamp(1.0, 24.0);
            view.editor.style.width = Some(next);
            view.defaults_dirty = true;
            view.dirty = true;
        }
        ToolId::Magnifier => {
            let next = (view.editor.magnifier_zoom + f64::from(delta) * 0.5).clamp(1.5, 8.0);
            view.editor.magnifier_zoom = next;
            view.dirty = true;
        }
        _ => {}
    }
}

fn top_icon_button(
    ui: &mut Ui,
    icon: &str,
    label: &str,
    tip: &str,
    selected: bool,
) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(30.0), Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::selected(
            egui::accesskit::Role::Button,
            ui.is_enabled(),
            selected,
            label,
        )
    });
    let palette = Palette::from_ui(ui);
    let hover_t = ui
        .ctx()
        .animate_bool(response.id.with("top-icon-hover"), response.hovered());
    let fill = if selected {
        palette.accent_soft
    } else if hover_t > 0.0 && ui.is_enabled() {
        Color32::TRANSPARENT.lerp_to_gamma(palette.hover, hover_t)
    } else {
        Color32::TRANSPARENT
    };
    let stroke = if response.has_focus() {
        Stroke::new(1.5, palette.accent)
    } else if selected {
        Stroke::new(1.0, palette.accent.gamma_multiply(0.45))
    } else {
        Stroke::NONE
    };
    ui.painter()
        .rect(rect, CornerRadius::same(8), fill, stroke, StrokeKind::Inside);
    let tint = if !ui.is_enabled() {
        palette.muted.gamma_multiply(0.5)
    } else if selected {
        palette.accent
    } else if response.hovered() {
        palette.ink
    } else {
        palette.muted
    };
    design::paint(ui, icon, rect.center(), Vec2::splat(17.0), tint);
    response
        .on_hover_cursor(CursorIcon::PointingHand)
        .on_hover_text(tip)
}

fn export_1x_pill(ui: &mut Ui, selected: bool, label: &str, tip: &str) -> egui::Response {
    let palette = Palette::from_ui(ui);
    let enabled = ui.is_enabled();
    let tint = if !enabled {
        palette.muted.gamma_multiply(0.5)
    } else if selected {
        palette.accent
    } else {
        palette.ink
    };
    let galley = ui
        .painter()
        .layout_no_wrap("1×".to_owned(), egui::FontId::proportional(12.5), tint);
    let (rect, response) =
        ui.allocate_exact_size(Vec2::new((galley.size().x + 16.0).max(32.0), 30.0), Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::selected(
            egui::accesskit::Role::Button,
            enabled,
            selected,
            label,
        )
    });
    let hover_t = ui
        .ctx()
        .animate_bool(response.id.with("export-1x-hover"), response.hovered());
    let fill = if selected {
        palette.accent_soft
    } else if hover_t > 0.0 && enabled {
        Color32::TRANSPARENT.lerp_to_gamma(palette.hover, hover_t)
    } else {
        Color32::TRANSPARENT
    };
    let stroke = if response.has_focus() {
        Stroke::new(1.5, palette.accent)
    } else if selected {
        Stroke::new(1.0, palette.accent.gamma_multiply(0.45))
    } else {
        Stroke::new(1.0, palette.line)
    };
    ui.painter()
        .rect(rect, CornerRadius::same(8), fill, stroke, StrokeKind::Inside);
    ui.painter().galley(
        Pos2::new(
            rect.center().x - galley.size().x * 0.5,
            rect.center().y - galley.size().y * 0.5,
        ),
        galley,
        tint,
    );
    response
        .on_hover_cursor(CursorIcon::PointingHand)
        .on_hover_text(tip)
}

fn bar_divider(ui: &mut Ui) {
    let palette = Palette::from_ui(ui);
    let (rect, _) = ui.allocate_exact_size(Vec2::new(6.0, 20.0), Sense::hover());
    ui.painter().line_segment(
        [
            Pos2::new(rect.center().x, rect.top() + 2.0),
            Pos2::new(rect.center().x, rect.bottom() - 2.0),
        ],
        Stroke::new(1.0, palette.line),
    );
}

fn top_bar(
    ui: &mut Ui,
    view: &mut PreviewView,
    commands: &mut Vec<PreviewCommand>,
    close: &mut bool,
) {
    let palette = Palette::from_ui(ui);
    let avail = ui.available_width();
    let text_width = |label: &str| {
        ui.painter()
            .layout_no_wrap(
                label.to_owned(),
                egui::FontId::proportional(13.5),
                Color32::WHITE,
            )
            .size()
            .x
    };
    let label_cost = |key: &str| text_width(&i18n::t(key)) + 42.0 - 30.0;
    let extra =
        view.writeback.is_some() || (view.mode == CaptureMode::LongCapture && view.long_capture);
    let hidpi_toggle_cost = if view.frame_scale() > 1.0 { 42.0 } else { 0.0 };
    let fixed = 496.0 + text_width(&i18n::t("preview.action.copy")) + 42.0 + hidpi_toggle_cost;
    let hidden_tools = usize::from(!view.tools.qr) + usize::from(!view.tools.ocr);
    let room = avail - fixed + hidden_tools as f32 * 34.0 - if extra { 116.0 } else { 0.0 };
    let files = label_cost("preview.action.pin") + label_cost("preview.action.save");
    let tools = label_cost("preview.beautify.toggle")
        + if view.tools.ocr {
            label_cost("preview.action.ocr")
        } else {
            0.0
        };
    let medium = room >= files;
    let wide = room >= files + tools;
    let recording = view.mode == CaptureMode::Recording;

    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = if room >= 0.0 { 4.0 } else { 2.0 };

        // 几何变换操作（裁剪 / 旋转 / 水平与垂直翻转 / 导入叠图），录制模式或忙碌时禁用。
        let crop_tip = if recording {
            i18n::t("preview.action.recording_disabled")
        } else {
            i18n::t("preview.action.crop_title")
        };
        if ui
            .add_enabled(!view.busy && !recording, |ui: &mut Ui| {
                top_icon_button(
                    ui,
                    "crop",
                    &i18n::t("preview.action.crop"),
                    &crop_tip,
                    view.crop.is_some(),
                )
            })
            .clicked()
        {
            if view.crop.is_some() {
                view.exit_crop();
            } else {
                view.enter_crop();
            }
        }
        let rot_left_tip = if recording {
            i18n::t("preview.action.recording_disabled")
        } else {
            i18n::t("preview.action.rotate_left_title")
        };
        if ui
            .add_enabled(!view.busy && !recording, |ui: &mut Ui| {
                top_icon_button(
                    ui,
                    "left",
                    &i18n::t("preview.action.rotate_left"),
                    &rot_left_tip,
                    false,
                )
            })
            .clicked()
        {
            commands.push(PreviewCommand::RotateLeft);
        }
        let rot_right_tip = if recording {
            i18n::t("preview.action.recording_disabled")
        } else {
            i18n::t("preview.action.rotate_right_title")
        };
        if ui
            .add_enabled(!view.busy && !recording, |ui: &mut Ui| {
                top_icon_button(
                    ui,
                    "right",
                    &i18n::t("preview.action.rotate_right"),
                    &rot_right_tip,
                    false,
                )
            })
            .clicked()
        {
            commands.push(PreviewCommand::RotateRight);
        }
        let flip_h_tip = if recording {
            i18n::t("preview.action.recording_disabled")
        } else {
            i18n::t("preview.action.flip_h_title")
        };
        if ui
            .add_enabled(!view.busy && !recording, |ui: &mut Ui| {
                top_icon_button(
                    ui,
                    "flip-x",
                    &i18n::t("preview.action.flip_h"),
                    &flip_h_tip,
                    false,
                )
            })
            .clicked()
        {
            commands.push(PreviewCommand::FlipHorizontal);
        }
        let flip_v_tip = if recording {
            i18n::t("preview.action.recording_disabled")
        } else {
            i18n::t("preview.action.flip_v_title")
        };
        if ui
            .add_enabled(!view.busy && !recording, |ui: &mut Ui| {
                top_icon_button(
                    ui,
                    "flip-y",
                    &i18n::t("preview.action.flip_v"),
                    &flip_v_tip,
                    false,
                )
            })
            .clicked()
        {
            commands.push(PreviewCommand::FlipVertical);
        }
        if ui
            .add_enabled(!view.busy && !recording, |ui: &mut Ui| {
                top_icon_button(
                    ui,
                    "plus",
                    &i18n::t("preview.action.import_overlay"),
                    &i18n::t("preview.action.import_overlay_title"),
                    !view.overlays.is_empty(),
                )
            })
            .clicked()
        {
            commands.push(PreviewCommand::ImportOverlay);
        }

        bar_divider(ui);
        // 图像检视工具（美化 / OCR / QR）留在左侧。
        let beautify_open = view.inspector == Some(InspectorTab::Beautify);
        let beautify_active = beautify_open || view.export.apply_beautify;
        let beautify_label = i18n::t("preview.beautify.toggle");
        let beautify_tip = i18n::t("preview.beautify.toggle_title");
        let beautify_clicked = if wide {
            design::action(ui, "magic", &beautify_label, beautify_active)
                .on_hover_text(beautify_tip)
                .clicked()
        } else {
            top_icon_button(ui, "magic", &beautify_label, &beautify_tip, beautify_active).clicked()
        };
        if beautify_clicked {
            if beautify_open {
                view.close_inspector();
            } else {
                view.show_beautify();
                if !view.export.apply_beautify {
                    view.export.apply_beautify = true;
                    view.beautify_options_dirty = true;
                }
            }
        }
        if view.tools.ocr
            && ui
                .add_enabled(!view.busy, |ui: &mut Ui| {
                    let active = view.inspector == Some(InspectorTab::Ocr);
                    let label = i18n::t("preview.action.ocr");
                    let tip = i18n::t("preview.action.ocr_title");
                    if wide {
                        design::action(ui, "ocr", &label, active).on_hover_text(tip)
                    } else {
                        top_icon_button(ui, "ocr", &label, &tip, active)
                    }
                })
                .clicked()
        {
            if view.inspector == Some(InspectorTab::Ocr) {
                view.close_inspector();
            } else {
                view.show_ocr();
                view.ocr.start();
                commands.push(PreviewCommand::RecognizeOcr);
            }
        }
        if view.tools.qr
            && ui
                .add_enabled(!view.busy, |ui: &mut Ui| {
                    top_icon_button(
                        ui,
                        "qr",
                        &i18n::t("preview.action.qr"),
                        &i18n::t("preview.action.qr_title"),
                        view.inspector == Some(InspectorTab::Qr),
                    )
                })
                .clicked()
        {
            if view.inspector == Some(InspectorTab::Qr) {
                view.close_inspector();
            } else {
                view.show_qr();
                view.qr.start();
                commands.push(PreviewCommand::RecognizeQr);
            }
        }

        // 右侧聚焦核心交付：条件按钮 + 贴图 + 保存 + 更多导出菜单 + 复制（主按钮）+ 置顶开关 + 关闭。
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = if room >= 0.0 { 5.0 } else { 2.0 };
            if design::icon_button(ui, "close", &i18n::t("preview.close")).clicked() {
                *close = true;
            }
            if top_icon_button(
                ui,
                "up",
                &i18n::t("preview.action.always_on_top"),
                &i18n::t("preview.action.always_on_top_title"),
                view.always_on_top,
            )
            .clicked()
            {
                view.always_on_top = !view.always_on_top;
                view.dirty = true;
                commands.push(PreviewCommand::SetAlwaysOnTop(view.always_on_top));
            }
            ui.add_space(2.0);
            if ui
                .add_enabled(!view.busy, |ui: &mut Ui| {
                    design::action(ui, "copy", &i18n::t("preview.action.copy"), true)
                })
                .on_hover_text(i18n::t("preview.action.copy_title"))
                .clicked()
            {
                commands.push(PreviewCommand::Copy);
            }
            // 常驻原生文件拖出手柄（对齐 CleanShot X / Shottr，无需点开更多菜单再拖出）。
            if !view.busy {
                let drag_btn = top_icon_button(
                    ui,
                    "export",
                    &i18n::t("preview.action.drag_out"),
                    &i18n::t("preview.action.drag_out_title"),
                    false,
                )
                .interact(Sense::click_and_drag())
                .on_hover_cursor(CursorIcon::Grab);
                if drag_btn.drag_started() {
                    view.drag_out_origin = ui
                        .input(|i| i.pointer.press_origin().or(i.pointer.interact_pos()));
                    view.drag_out_triggered = false;
                }
                if drag_btn.dragged() && !view.drag_out_triggered {
                    if let (Some(origin), Some(curr)) = (
                        view.drag_out_origin,
                        ui.input(|i| i.pointer.interact_pos()),
                    ) {
                        if origin.distance(curr) >= 6.0 {
                            view.drag_out_triggered = true;
                            commands.push(PreviewCommand::DragOut);
                        }
                    }
                }
                if !ui.input(|i| i.pointer.primary_down()) {
                    view.drag_out_origin = None;
                    view.drag_out_triggered = false;
                }
                if drag_btn.clicked() && !view.drag_out_triggered {
                    commands.push(PreviewCommand::DragOut);
                }
            }
            let more_menu_id = Id::unique("cropmark-preview-more-menu");
            let more_open = egui::Popup::is_id_open(ui.ctx(), more_menu_id);
            let more_label = i18n::t("preview.action.more");
            let more_btn = ui.add_enabled(!view.busy, |ui: &mut Ui| {
                top_icon_button(ui, "more", &more_label, &more_label, more_open)
            });
            if !view.busy {
                egui::Popup::menu(&more_btn).id(more_menu_id).show(|ui| {
                    ui.set_min_width(184.0);
                    if ui
                        .button(i18n::t("preview.action.quick_save"))
                        .on_hover_text(i18n::t("preview.action.quick_save_title"))
                        .clicked()
                    {
                        commands.push(PreviewCommand::QuickSave);
                        ui.close();
                    }
                    if ui
                        .button(i18n::t("preview.action.copy_file"))
                        .on_hover_text(i18n::t("preview.action.copy_file_title"))
                        .clicked()
                    {
                        commands.push(PreviewCommand::CopyFile);
                        ui.close();
                    }
                    let drag_resp = ui
                        .add(
                            egui::Button::new(i18n::t("preview.action.drag_out"))
                                .sense(Sense::click_and_drag()),
                        )
                        .on_hover_text(i18n::t("preview.action.drag_out_title"))
                        .on_hover_cursor(CursorIcon::Grab);
                    if drag_resp.drag_started() {
                        view.drag_out_origin = ui
                            .input(|i| i.pointer.press_origin().or(i.pointer.interact_pos()));
                        view.drag_out_triggered = false;
                    }
                    if drag_resp.dragged() && !view.drag_out_triggered {
                        if let (Some(origin), Some(curr)) = (
                            view.drag_out_origin,
                            ui.input(|i| i.pointer.interact_pos()),
                        ) {
                            if origin.distance(curr) >= 6.0 {
                                view.drag_out_triggered = true;
                                commands.push(PreviewCommand::DragOut);
                                ui.close();
                            }
                        }
                    }
                    if !ui.input(|i| i.pointer.primary_down()) {
                        view.drag_out_origin = None;
                        view.drag_out_triggered = false;
                    }
                    if drag_resp.clicked() && !view.drag_out_triggered {
                        commands.push(PreviewCommand::DragOut);
                        ui.close();
                    }

                    ui.separator();
                    ui.label(
                        RichText::new(i18n::t("preview.quality.label"))
                            .size(12.0)
                            .color(palette.muted),
                    );
                    for quality in [
                        ExportQuality::High,
                        ExportQuality::Medium,
                        ExportQuality::Low,
                    ] {
                        if ui
                            .radio(view.export.quality == quality, quality_title(quality))
                            .clicked()
                        {
                            view.export.quality = quality;
                            view.dirty = true;
                            commands.push(PreviewCommand::SetQuality(quality));
                            ui.close();
                        }
                    }
                    if view.frame_scale() > 1.0 {
                        ui.separator();
                        let mut export_1x = view.export.export_1x;
                        if ui
                            .checkbox(
                                &mut export_1x,
                                i18n::t("settings.export.export_1x_label"),
                            )
                            .on_hover_text(i18n::t("settings.export.export_1x_hint"))
                            .changed()
                        {
                            view.set_export_1x(export_1x);
                        }
                    }
                });
            }
            if view.frame_scale() > 1.0
                && medium
                && ui
                    .add_enabled(!view.busy, |ui: &mut Ui| {
                        let label = i18n::t("settings.export.export_1x_label");
                        let tip = format!(
                            "{} — {}",
                            label,
                            i18n::t("settings.export.export_1x_hint")
                        );
                        export_1x_pill(ui, view.export.export_1x, &label, &tip)
                    })
                    .clicked()
            {
                view.set_export_1x(!view.export.export_1x);
            }
            if ui
                .add_enabled(!view.busy, |ui: &mut Ui| {
                    let label = i18n::t("preview.action.save");
                    let tip = i18n::t("preview.action.save_title");
                    if medium {
                        design::action(ui, "save", &label, false).on_hover_text(tip)
                    } else {
                        top_icon_button(ui, "save", &label, &tip, false)
                    }
                })
                .clicked()
            {
                commands.push(PreviewCommand::Save);
            }
            if ui
                .add_enabled(!view.busy, |ui: &mut Ui| {
                    let label = i18n::t("preview.action.pin");
                    let tip = i18n::t("preview.action.pin_title");
                    if medium {
                        design::action(ui, "pin", &label, false).on_hover_text(tip)
                    } else {
                        top_icon_button(ui, "pin", &label, &tip, false)
                    }
                })
                .clicked()
            {
                commands.push(PreviewCommand::Pin);
            }
            if view.writeback.is_some()
                && ui
                    .add_enabled(
                        !view.busy,
                        egui::Button::new(i18n::t("preview.action.update_pin")),
                    )
                    .on_hover_text(i18n::t("preview.action.update_pin_title"))
                    .clicked()
            {
                commands.push(PreviewCommand::UpdatePin);
            }
            if view.mode == CaptureMode::LongCapture
                && view.long_capture
                && ui
                    .add_enabled(
                        !view.busy,
                        egui::Button::new(i18n::t("preview.action.again")),
                    )
                    .on_hover_text(i18n::t("preview.action.again_title"))
                    .clicked()
            {
                commands.push(PreviewCommand::CaptureAgain);
            }
        });
    });
}

/// 质量菜单用带说明的标题（读屏与 kittest 都能稳定定位具体档位）。
fn quality_title(quality: ExportQuality) -> String {
    i18n::t(match quality {
        ExportQuality::High => "preview.quality.high_title",
        ExportQuality::Medium => "preview.quality.medium_title",
        ExportQuality::Low => "preview.quality.low_title",
    })
}

/// 右侧 320px 统一检视器：在美化、OCR 取字与二维码识别之间切换。
fn inspector_panel(
    ui: &mut Ui,
    view: &mut PreviewView,
    active_tab: InspectorTab,
    commands: &mut Vec<PreviewCommand>,
) {
    let beautify_label = i18n::t("preview.inspector.beautify");
    let ocr_label = i18n::t("preview.inspector.ocr");
    let qr_label = i18n::t("preview.inspector.qr");
    let tabs = [
        ("magic", beautify_label.as_str()),
        ("ocr", ocr_label.as_str()),
        ("qr", qr_label.as_str()),
    ];
    let active_idx = match active_tab {
        InspectorTab::Beautify => 0,
        InspectorTab::Ocr => 1,
        InspectorTab::Qr => 2,
    };

    let mut switch_to: Option<usize> = None;
    let mut close_clicked = false;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        let tabs_w = (ui.available_width() - 36.0).max(120.0);
        ui.allocate_ui_with_layout(
            Vec2::new(tabs_w, 38.0),
            egui::Layout::left_to_right(egui::Align::Center),
            |ui| {
                switch_to = design::inspector_tabs(ui, &tabs, active_idx);
            },
        );
        if design::icon_button(ui, "close", &i18n::t("preview.inspector.close")).clicked() {
            close_clicked = true;
        }
    });

    if close_clicked {
        view.close_inspector();
        return;
    }

    if let Some(index) = switch_to {
        match index {
            0 => view.show_beautify(),
            1 if !view.busy => {
                let need_start = view.ocr.state == OcrState::Idle;
                view.show_ocr();
                if need_start {
                    view.ocr.start();
                    commands.push(PreviewCommand::RecognizeOcr);
                }
            }
            2 if !view.busy => {
                let need_start = view.qr.state == QrState::Idle;
                view.show_qr();
                if need_start {
                    view.qr.start();
                    commands.push(PreviewCommand::RecognizeQr);
                }
            }
            _ => {}
        }
    }

    ui.add_space(12.0);

    match view.inspector {
        Some(InspectorTab::Beautify) => beautify_inspector_body(ui, view, commands),
        Some(InspectorTab::Ocr) => match super::ocr::ocr_panel_body_ui(ui, &mut view.ocr) {
            OcrOutcome::None => {}
            OcrOutcome::Close => view.close_inspector(),
            OcrOutcome::Cancel => {
                view.ocr.cancel();
                view.set_busy(false);
                commands.push(PreviewCommand::CancelOcr);
            }
            OcrOutcome::CopyAll => commands.push(PreviewCommand::CopyOcrAll),
            OcrOutcome::CopySelected => commands.push(PreviewCommand::CopyOcrSelected),
            OcrOutcome::CopyFragment(fragment) => {
                commands.push(PreviewCommand::CopyOcrFragment(fragment))
            }
            OcrOutcome::Select(index) => {
                view.ocr.select_span(index);
                if let Some(point) = view.ocr.span_focus_point(index) {
                    view.focus_frame_point(point);
                }
                view.dirty = true;
            }
            OcrOutcome::SelectLine(span_indices) => {
                let first = span_indices.first().copied();
                view.ocr.select_line(span_indices);
                if let Some(point) = first.and_then(|idx| view.ocr.span_focus_point(idx)) {
                    view.focus_frame_point(point);
                }
                view.dirty = true;
            }
            OcrOutcome::FocusPoint(point) => {
                view.focus_frame_point(point);
            }
            OcrOutcome::ApplyRedaction { hits, style } => {
                let added = view.apply_sensitive_redaction(&hits, style);
                if added > 0 {
                    view.set_note_text(
                        i18n::tp("preview.redact.applied", &[("count", &added.to_string())]),
                        false,
                    );
                }
            }
            OcrOutcome::Retry => {
                // 运行时的 start_preview_ocr 自己会在真正派生线程前
                // 设 busy；这里提前设会让它被守卫直接拒绝。
                if !view.busy {
                    view.ocr.start();
                    commands.push(PreviewCommand::RecognizeOcr);
                }
            }
        },
        Some(InspectorTab::Qr) => match super::qr::qr_panel_body_ui(ui, &mut view.qr) {
            QrOutcome::None => {}
            QrOutcome::Close => view.close_inspector(),
            QrOutcome::Copy(text) => commands.push(PreviewCommand::CopyQr(text)),
            QrOutcome::OpenUrl(url) => commands.push(PreviewCommand::OpenQrUrl(url)),
            QrOutcome::Retry => {
                if !view.busy {
                    view.qr.start();
                    commands.push(PreviewCommand::RecognizeQr);
                }
            }
        },
        None => {}
    }
}

fn beautify_preset_card(
    ui: &mut Ui,
    id: &str,
    label: &str,
    selected: bool,
    width: f32,
) -> egui::Response {
    let palette = Palette::from_ui(ui);
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, 54.0), Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::selected(
            egui::accesskit::Role::RadioButton,
            ui.is_enabled(),
            selected,
            label,
        )
    });
    let swatch = Rect::from_min_size(rect.min, Vec2::new(rect.width(), 34.0));
    let (start, end) = crate::beautify::preset_colors(id);
    paint_rounded_gradient_rect(ui.painter(), swatch, 8.0, start, end);
    let border = if selected || response.has_focus() {
        Stroke::new(2.0, palette.accent)
    } else if response.hovered() {
        Stroke::new(1.2, palette.line_strong)
    } else {
        Stroke::new(1.0, palette.line)
    };
    ui.painter().rect_stroke(
        swatch,
        CornerRadius::same(8),
        border,
        StrokeKind::Inside,
    );
    if selected {
        let badge_center = swatch.right_top() + Vec2::new(-10.0, 10.0);
        ui.painter().circle(
            badge_center,
            7.0,
            palette.accent,
            Stroke::new(1.5, palette.card),
        );
        design::paint(ui, "check", badge_center, Vec2::splat(10.0), palette.on_accent);
    }
    let text_color = if selected {
        palette.accent
    } else {
        palette.ink
    };
    ui.painter().text(
        Pos2::new(rect.center().x, rect.bottom() - 2.0),
        Align2::CENTER_BOTTOM,
        label,
        egui::FontId::proportional(12.0),
        text_color,
    );
    response
        .on_hover_cursor(CursorIcon::PointingHand)
        .on_hover_text(i18n::tp(
            "preview.beautify.preset_title",
            &[("preset", label)],
        ))
}

const BEAUTIFY_SWATCH_COLORS: [&str; 8] = [
    "#f4f1ea", "#ffffff", "#0b1220", "#334155", "#38bdf8", "#6366f1", "#fb7185", "#10b981",
];

fn paint_color_chip_row(
    ui: &mut Ui,
    current_hex: &mut String,
    id_prefix: &str,
    picker_title: &str,
    allow_alpha: bool,
) -> bool {
    let palette = Palette::from_ui(ui);
    let mut changed = false;
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = Vec2::new(5.0, 5.0);
        for &hex in &BEAUTIFY_SWATCH_COLORS {
            let rgb = crate::beautify::parse_rgb_hex(hex, [244, 241, 234]);
            let selected = current_hex.eq_ignore_ascii_case(hex);
            let (rect, resp) = ui.allocate_exact_size(Vec2::splat(20.0), Sense::click());
            resp.widget_info(|| {
                egui::WidgetInfo::selected(
                    egui::accesskit::Role::RadioButton,
                    ui.is_enabled(),
                    selected,
                    format!("{id_prefix} {hex}"),
                )
            });
            ui.painter().rect_filled(
                rect,
                CornerRadius::same(6),
                Color32::from_rgb(rgb[0], rgb[1], rgb[2]),
            );
            let stroke = if selected {
                Stroke::new(2.0, palette.accent)
            } else {
                Stroke::new(1.0, palette.line_strong)
            };
            ui.painter()
                .rect_stroke(rect, CornerRadius::same(6), stroke, StrokeKind::Inside);
            if resp.on_hover_cursor(CursorIcon::PointingHand).clicked() {
                *current_hex = hex.to_string();
                changed = true;
            }
        }
        if let Some(next_hex) = crate::ui::color_picker::color_swatch_button(
            ui,
            Id::unique(("preview-beautify-color", id_prefix)),
            current_hex,
            picker_title,
            allow_alpha,
        ) {
            *current_hex = next_hex;
            changed = true;
        }
    });
    changed
}

fn inspector_divider(ui: &mut Ui, palette: &Palette) {
    ui.add_space(4.0);
    let y = ui.cursor().top();
    let left = ui.min_rect().left();
    let right = left + ui.available_width();
    ui.painter()
        .line_segment([Pos2::new(left, y), Pos2::new(right, y)], Stroke::new(1.0, palette.line));
    ui.add_space(4.0);
}

fn disclosure_row(ui: &mut Ui, label: &str, open: bool, palette: &Palette) -> egui::Response {
    let (rect, response) =
        ui.allocate_exact_size(Vec2::new(ui.available_width().max(120.0), 30.0), Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::selected(
            egui::accesskit::Role::Button,
            ui.is_enabled(),
            open,
            label,
        )
    });
    let fill = if response.hovered() {
        palette.hover
    } else {
        Color32::TRANSPARENT
    };
    let stroke = if response.has_focus() {
        Stroke::new(1.5, palette.accent)
    } else {
        Stroke::NONE
    };
    ui.painter()
        .rect(rect, CornerRadius::same(8), fill, stroke, StrokeKind::Inside);
    let icon = if open { "down" } else { "right" };
    design::paint(
        ui,
        icon,
        Pos2::new(rect.left() + 12.0, rect.center().y),
        Vec2::splat(13.0),
        palette.muted,
    );
    ui.painter().text(
        Pos2::new(rect.left() + 26.0, rect.center().y),
        Align2::LEFT_CENTER,
        label,
        egui::FontId::proportional(13.0),
        palette.ink,
    );
    response.on_hover_cursor(CursorIcon::PointingHand)
}

fn beautify_inspector_body(
    ui: &mut Ui,
    view: &mut PreviewView,
    commands: &mut Vec<PreviewCommand>,
) {
    let palette = Palette::from_ui(ui);
    egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 8.0;

            // 1. 开启美化总开关 + 会话态「设为默认 / 重置」（R4/R9：预览调参仅改内存态，绝不每帧写盘）。
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(i18n::t("preview.beautify.enable"))
                        .strong()
                        .size(13.5)
                        .color(palette.ink),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let mut enabled = view.export.apply_beautify;
                    let toggle = ui.add(design::toggle(&mut enabled));
                    let label = i18n::t("preview.beautify.enable");
                    ui.ctx()
                        .accesskit_node_builder(toggle.id, |node| node.set_label(label));
                    if toggle.changed() {
                        view.export.apply_beautify = enabled;
                        view.beautify_options_dirty = true;
                        view.dirty = true;
                    }
                });
            });
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                if design::choice(ui, &i18n::t("preview.beautify.set_default"), false, None)
                    .clicked()
                {
                    commands.push(PreviewCommand::SaveBeautifyDefaults {
                        apply_beautify: view.export.apply_beautify,
                        options: view.export.beautify.clone().sanitized(),
                    });
                    view.mark_beautify_defaults_saved();
                }
                if design::choice(ui, &i18n::t("preview.beautify.reset"), false, None).clicked() {
                    view.reset_session_beautify();
                }
            });

            inspector_divider(ui, &palette);

            // 2. 背景来源与预设
            ui.label(
                RichText::new(i18n::t("preview.beautify.bg_mode"))
                    .strong()
                    .size(13.0)
                    .color(palette.ink),
            );
            let current_kind = match &view.export.beautify.background_mode {
                crate::beautify::BeautifyBackgroundMode::Preset => 0usize,
                crate::beautify::BeautifyBackgroundMode::Solid { .. } => 1,
                crate::beautify::BeautifyBackgroundMode::Gradient { .. } => 2,
                crate::beautify::BeautifyBackgroundMode::Image { .. } => 3,
                crate::beautify::BeautifyBackgroundMode::Transparent => 4,
            };
            let mode_labels = [
                (0usize, "preview.beautify.bg_mode.preset"),
                (1, "preview.beautify.bg_mode.solid"),
                (2, "preview.beautify.bg_mode.gradient"),
                (3, "preview.beautify.bg_mode.image"),
                (4, "preview.beautify.bg_mode.transparent"),
            ];
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = Vec2::new(5.0, 5.0);
                for (idx, key) in mode_labels {
                    if design::pill_filter(ui, &i18n::t(key), current_kind == idx, None).clicked()
                    {
                        view.export.beautify.background_mode = match idx {
                            0 => crate::beautify::BeautifyBackgroundMode::Preset,
                            1 => crate::beautify::BeautifyBackgroundMode::Solid {
                                color: crate::beautify::DEFAULT_SOLID_COLOR.into(),
                            },
                            2 => crate::beautify::BeautifyBackgroundMode::Gradient {
                                start: crate::beautify::DEFAULT_GRADIENT_START.into(),
                                end: crate::beautify::DEFAULT_GRADIENT_END.into(),
                                angle_deg: crate::beautify::DEFAULT_GRADIENT_ANGLE,
                            },
                            3 => crate::beautify::BeautifyBackgroundMode::Image {
                                path: String::new(),
                                blur: 0.0,
                                fit: crate::beautify::BackgroundImageFit::Cover,
                            },
                            _ => crate::beautify::BeautifyBackgroundMode::Transparent,
                        };
                        view.export.apply_beautify = true;
                        view.beautify_options_dirty = true;
                        view.dirty = true;
                    }
                }
            });

            match &mut view.export.beautify.background_mode {
                crate::beautify::BeautifyBackgroundMode::Preset => {
                    let gap = 8.0;
                    let card_w = ((ui.available_width() - gap * 2.0) / 3.0).max(52.0);
                    for row in BEAUTIFY_PRESETS.chunks(3) {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = gap;
                            for &(id, label_key, _, _) in row {
                                let label = i18n::t(label_key);
                                let selected = view.export.beautify.preset == id;
                                if beautify_preset_card(ui, id, &label, selected, card_w).clicked()
                                {
                                    view.export.beautify.preset = id.to_owned();
                                    view.export.apply_beautify = true;
                                    view.beautify_options_dirty = true;
                                    view.dirty = true;
                                }
                            }
                        });
                    }
                }
                crate::beautify::BeautifyBackgroundMode::Solid { color } => {
                    let title = i18n::t("preview.beautify.solid_color");
                    ui.label(RichText::new(&title).size(12.5).color(palette.muted));
                    if paint_color_chip_row(ui, color, "solid-bg", &title, false) {
                        view.export.apply_beautify = true;
                        view.beautify_options_dirty = true;
                        view.dirty = true;
                    }
                }
                crate::beautify::BeautifyBackgroundMode::Gradient {
                    start,
                    end,
                    angle_deg,
                } => {
                    let start_title = i18n::t("preview.beautify.gradient_start");
                    ui.label(RichText::new(&start_title).size(12.5).color(palette.muted));
                    if paint_color_chip_row(ui, start, "grad-start", &start_title, false) {
                        view.export.apply_beautify = true;
                        view.beautify_options_dirty = true;
                        view.dirty = true;
                    }
                    let end_title = i18n::t("preview.beautify.gradient_end");
                    ui.label(RichText::new(&end_title).size(12.5).color(palette.muted));
                    if paint_color_chip_row(ui, end, "grad-end", &end_title, false) {
                        view.export.apply_beautify = true;
                        view.beautify_options_dirty = true;
                        view.dirty = true;
                    }
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(i18n::t("preview.beautify.gradient_angle"))
                                .size(12.5)
                                .color(palette.ink),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.label(
                                RichText::new(format!("{:.0}°", *angle_deg))
                                    .monospace()
                                    .size(12.0)
                                    .color(palette.muted),
                            );
                        });
                    });
                    let angle_slider = ui.add(
                        egui::Slider::new(angle_deg, 0.0..=360.0)
                            .step_by(5.0)
                            .show_value(false),
                    );
                    let angle_label = i18n::t("preview.beautify.gradient_angle");
                    ui.ctx()
                        .accesskit_node_builder(angle_slider.id, |node| {
                            node.set_label(angle_label)
                        });
                    if angle_slider.changed() {
                        view.export.apply_beautify = true;
                        view.beautify_options_dirty = true;
                        view.dirty = true;
                    }
                }
                crate::beautify::BeautifyBackgroundMode::Image { path, blur, fit } => {
                    let has_path = !path.trim().is_empty();
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        if design::action(
                            ui,
                            "folder",
                            &i18n::t("preview.beautify.image_choose"),
                            false,
                        )
                        .clicked()
                        {
                            commands.push(PreviewCommand::PickBeautifyImage);
                        }
                        if has_path
                            && design::choice(
                                ui,
                                &i18n::t("preview.beautify.image_clear"),
                                false,
                                None,
                            )
                            .clicked()
                        {
                            path.clear();
                            view.bg_image_key = None;
                            view.bg_image_texture = None;
                            view.bg_image_missing = false;
                            view.beautify_options_dirty = true;
                            view.dirty = true;
                        }
                    });
                    let display_name = if has_path {
                        std::path::Path::new(path.trim())
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_else(|| path.clone())
                    } else {
                        i18n::t("preview.beautify.image_unset")
                    };
                    ui.add(
                        egui::Label::new(
                            RichText::new(display_name)
                                .size(12.0)
                                .color(palette.muted),
                        )
                        .truncate(),
                    );
                    if view.bg_image_missing
                        || (has_path && !std::path::Path::new(path.trim()).is_file())
                    {
                        design::status_badge(
                            ui,
                            &i18n::t("preview.beautify.image_missing"),
                            BadgeTone::Warning,
                        );
                    }
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(i18n::t("preview.beautify.image_blur"))
                                .size(12.5)
                                .color(palette.ink),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.label(
                                RichText::new(format!("{:.0} px", *blur))
                                    .monospace()
                                    .size(12.0)
                                    .color(palette.muted),
                            );
                        });
                    });
                    let blur_slider = ui.add(
                        egui::Slider::new(blur, 0.0..=crate::beautify::MAX_BG_IMAGE_BLUR)
                            .step_by(1.0)
                            .show_value(false),
                    );
                    let blur_label = i18n::t("preview.beautify.image_blur");
                    ui.ctx().accesskit_node_builder(blur_slider.id, |node| {
                        node.set_label(blur_label)
                    });
                    if blur_slider.changed() {
                        view.export.apply_beautify = true;
                        view.beautify_options_dirty = true;
                        view.dirty = true;
                    }
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = Vec2::new(5.0, 5.0);
                        for (mode, key) in [
                            (
                                crate::beautify::BackgroundImageFit::Cover,
                                "preview.beautify.image_fit.cover",
                            ),
                            (
                                crate::beautify::BackgroundImageFit::Contain,
                                "preview.beautify.image_fit.contain",
                            ),
                            (
                                crate::beautify::BackgroundImageFit::Stretch,
                                "preview.beautify.image_fit.stretch",
                            ),
                        ] {
                            if design::pill_filter(ui, &i18n::t(key), *fit == mode, None).clicked()
                            {
                                *fit = mode;
                                view.export.apply_beautify = true;
                                view.beautify_options_dirty = true;
                                view.dirty = true;
                            }
                        }
                    });
                }
                crate::beautify::BeautifyBackgroundMode::Transparent => {
                    ui.label(
                        RichText::new(i18n::t("preview.beautify.transparent_hint"))
                            .size(12.0)
                            .color(palette.muted),
                    );
                    if view.export.last_format == crate::settings::ExportFormat::Jpeg {
                        design::status_badge(
                            ui,
                            &i18n::t("preview.beautify.transparent_jpeg_hint"),
                            BadgeTone::Warning,
                        );
                    }
                }
            }

            inspector_divider(ui, &palette);

            // 3. 留白与圆角（高频核心参数首屏直显）
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(i18n::t("preview.beautify.padding"))
                        .size(13.0)
                        .color(palette.ink),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(
                        RichText::new(format!("{} px", view.export.beautify.padding))
                            .monospace()
                            .size(12.0)
                            .color(palette.muted),
                    );
                });
            });
            let mut padding = view.export.beautify.padding;
            let padding_slider = ui.add(
                egui::Slider::new(&mut padding, 0..=crate::beautify::MAX_PADDING)
                    .show_value(false),
            );
            let padding_label = i18n::t("preview.beautify.padding");
            ui.ctx().accesskit_node_builder(padding_slider.id, |node| {
                node.set_label(padding_label);
            });
            let mut padding_changed = padding_slider.changed();
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 5.0;
                for preset_px in [0u32, 24, 48, 80] {
                    let selected = padding == preset_px;
                    if design::pill_filter(ui, &format!("{preset_px}"), selected, None).clicked() {
                        padding = preset_px;
                        padding_changed = true;
                    }
                }
            });
            if padding_changed {
                view.export.beautify.padding = padding;
                view.export.apply_beautify = true;
                view.beautify_options_dirty = true;
                view.dirty = true;
            }

            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(i18n::t("preview.beautify.radius"))
                        .size(13.0)
                        .color(palette.ink),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(
                        RichText::new(format!("{} px", view.export.beautify.radius))
                            .monospace()
                            .size(12.0)
                            .color(palette.muted),
                    );
                });
            });
            let mut radius = view.export.beautify.radius;
            let radius_slider = ui.add(
                egui::Slider::new(&mut radius, 0..=crate::beautify::MAX_RADIUS).show_value(false),
            );
            let radius_label = i18n::t("preview.beautify.radius");
            ui.ctx().accesskit_node_builder(radius_slider.id, |node| {
                node.set_label(radius_label);
            });
            if radius_slider.changed() {
                view.export.beautify.radius = radius;
                view.export.apply_beautify = true;
                view.beautify_options_dirty = true;
                view.dirty = true;
            }

            inspector_divider(ui, &palette);

            // 4. 画幅比例预设
            ui.label(
                RichText::new(i18n::t("preview.beautify.aspect"))
                    .strong()
                    .size(13.0)
                    .color(palette.ink),
            );
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = Vec2::new(5.0, 5.0);
                for ratio in crate::beautify::BeautifyAspectRatio::ALL {
                    let label = ratio
                        .short_label()
                        .map(str::to_owned)
                        .unwrap_or_else(|| i18n::t("preview.beautify.aspect.auto"));
                    let selected = view.export.beautify.aspect_ratio == ratio;
                    if design::pill_filter(ui, &label, selected, None).clicked() {
                        view.export.beautify.aspect_ratio = ratio;
                        view.export.apply_beautify = true;
                        view.beautify_options_dirty = true;
                        view.dirty = true;
                    }
                }
            });

            inspector_divider(ui, &palette);

            // 5. 高级外观可展开区（内框 / 描边 / 窗口样机 / 阴影细节 / 文字水印）
            let adv_label = i18n::t("preview.beautify.advanced");
            if disclosure_row(ui, &adv_label, view.beautify_advanced_open, &palette).clicked() {
                view.beautify_advanced_open = !view.beautify_advanced_open;
                view.dirty = true;
            }

            if view.beautify_advanced_open {
                ui.add_space(4.0);

                // 内框留白 (Inset)
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(i18n::t("preview.beautify.inset"))
                            .size(13.0)
                            .color(palette.ink),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(
                            RichText::new(format!("{} px", view.export.beautify.inset))
                                .monospace()
                                .size(12.0)
                                .color(palette.muted),
                        );
                    });
                });
                let mut inset = view.export.beautify.inset;
                let inset_slider = ui.add(
                    egui::Slider::new(&mut inset, 0..=crate::beautify::MAX_INSET).show_value(false),
                );
                let inset_label = i18n::t("preview.beautify.inset");
                ui.ctx().accesskit_node_builder(inset_slider.id, |node| {
                    node.set_label(inset_label);
                });
                if inset_slider.changed() {
                    view.export.beautify.inset = inset;
                    view.export.apply_beautify = true;
                    view.beautify_options_dirty = true;
                    view.dirty = true;
                }

                // 内框描边
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(i18n::t("preview.beautify.border"))
                            .size(13.0)
                            .color(palette.ink),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(
                            RichText::new(format!("{:.0} px", view.export.beautify.border_width))
                                .monospace()
                                .size(12.0)
                                .color(palette.muted),
                        );
                    });
                });
                let mut bw = view.export.beautify.border_width;
                let bw_slider = ui.add(
                    egui::Slider::new(&mut bw, 0.0..=crate::beautify::MAX_BORDER_WIDTH)
                        .step_by(1.0)
                        .show_value(false),
                );
                let bw_label = i18n::t("preview.beautify.border");
                ui.ctx().accesskit_node_builder(bw_slider.id, |node| {
                    node.set_label(bw_label);
                });
                if bw_slider.changed() {
                    view.export.beautify.border_width = bw;
                    view.export.apply_beautify = true;
                    view.beautify_options_dirty = true;
                    view.dirty = true;
                }

                // R4: 内框描边颜色（公共 HSV+Alpha 拾色器）
                let border_color_title = i18n::t("preview.beautify.border_color");
                ui.label(
                    RichText::new(&border_color_title)
                        .size(12.5)
                        .color(palette.muted),
                );
                if paint_color_chip_row(
                    ui,
                    &mut view.export.beautify.border_color,
                    "border-color",
                    &border_color_title,
                    true,
                ) {
                    view.export.apply_beautify = true;
                    view.beautify_options_dirty = true;
                    view.dirty = true;
                }

                // 窗口样机
                ui.label(
                    RichText::new(i18n::t("preview.beautify.frame"))
                        .size(13.0)
                        .color(palette.ink),
                );
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = Vec2::new(5.0, 5.0);
                    for (style, key) in [
                        (
                            crate::beautify::BeautifyFrameStyle::None,
                            "preview.beautify.frame.none",
                        ),
                        (
                            crate::beautify::BeautifyFrameStyle::MacTitlebar,
                            "preview.beautify.frame.mac",
                        ),
                        (
                            crate::beautify::BeautifyFrameStyle::MinimalBar,
                            "preview.beautify.frame.minimal",
                        ),
                    ] {
                        let selected = view.export.beautify.frame_style == style;
                        if design::pill_filter(ui, &i18n::t(key), selected, None).clicked() {
                            view.export.beautify.frame_style = style;
                            view.export.apply_beautify = true;
                            view.beautify_options_dirty = true;
                            view.dirty = true;
                        }
                    }
                });

                inspector_divider(ui, &palette);

                // 阴影强度与柔化
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(i18n::t("preview.beautify.shadow"))
                            .strong()
                            .size(13.0)
                            .color(palette.ink),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let mut shadow = view.export.beautify.shadow;
                        let toggle = ui.add(design::toggle(&mut shadow));
                        let shadow_label = i18n::t("preview.beautify.shadow");
                        ui.ctx().accesskit_node_builder(toggle.id, |node| {
                            node.set_label(shadow_label);
                        });
                        if toggle.changed() {
                            view.export.beautify.shadow = shadow;
                            view.export.apply_beautify = true;
                            view.beautify_options_dirty = true;
                            view.dirty = true;
                        }
                    });
                });
                if view.export.beautify.shadow {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(i18n::t("preview.beautify.shadow_strength"))
                                .size(12.5)
                                .color(palette.ink),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.label(
                                RichText::new(format!(
                                    "{:.0}%",
                                    view.export.beautify.shadow_strength * 100.0
                                ))
                                .monospace()
                                .size(12.0)
                                .color(palette.muted),
                            );
                        });
                    });
                    let mut strength = view.export.beautify.shadow_strength;
                    let s_slider =
                        ui.add(egui::Slider::new(&mut strength, 0.0..=1.0).show_value(false));
                    let s_label = i18n::t("preview.beautify.shadow_strength");
                    ui.ctx()
                        .accesskit_node_builder(s_slider.id, |node| node.set_label(s_label));
                    if s_slider.changed() {
                        view.export.beautify.shadow_strength = strength;
                        view.export.apply_beautify = true;
                        view.beautify_options_dirty = true;
                        view.dirty = true;
                    }

                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(i18n::t("preview.beautify.shadow_blur"))
                                .size(12.5)
                                .color(palette.ink),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.label(
                                RichText::new(format!("{:.2}x", view.export.beautify.shadow_blur))
                                    .monospace()
                                    .size(12.0)
                                    .color(palette.muted),
                            );
                        });
                    });
                    let mut blur = view.export.beautify.shadow_blur;
                    let b_slider = ui.add(
                        egui::Slider::new(
                            &mut blur,
                            crate::beautify::MIN_SHADOW_BLUR..=crate::beautify::MAX_SHADOW_BLUR,
                        )
                        .show_value(false),
                    );
                    let b_label = i18n::t("preview.beautify.shadow_blur");
                    ui.ctx()
                        .accesskit_node_builder(b_slider.id, |node| node.set_label(b_label));
                    if b_slider.changed() {
                        view.export.beautify.shadow_blur = blur;
                        view.export.apply_beautify = true;
                        view.beautify_options_dirty = true;
                        view.dirty = true;
                    }
                }

                inspector_divider(ui, &palette);

                // 文字水印
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(i18n::t("preview.beautify.watermark"))
                            .strong()
                            .size(13.0)
                            .color(palette.ink),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let mut enabled = view.export.beautify.watermark.enabled;
                        let toggle = ui.add(design::toggle(&mut enabled));
                        let label = i18n::t("preview.beautify.watermark");
                        ui.ctx()
                            .accesskit_node_builder(toggle.id, |node| node.set_label(label));
                        if toggle.changed() {
                            view.export.beautify.watermark.enabled = enabled;
                            view.export.apply_beautify = true;
                            view.beautify_options_dirty = true;
                            view.dirty = true;
                        }
                    });
                });
                if view.export.beautify.watermark.enabled {
                    let wm_edit = ui.add(
                        egui::TextEdit::singleline(&mut view.export.beautify.watermark.text)
                            .desired_width(ui.available_width())
                            .char_limit(crate::beautify::MAX_WATERMARK_CHARS)
                            .hint_text(i18n::t("preview.beautify.watermark_placeholder")),
                    );
                    let wm_label = i18n::t("preview.beautify.watermark_placeholder");
                    ui.ctx()
                        .accesskit_node_builder(wm_edit.id, |node| node.set_label(wm_label));
                    if wm_edit.changed() {
                        view.export.apply_beautify = true;
                        view.beautify_options_dirty = true;
                        view.dirty = true;
                    }
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = Vec2::new(4.0, 4.0);
                        for (pos, key) in [
                            (
                                crate::beautify::WatermarkPosition::TopLeft,
                                "settings.quick_access.corner.top_left",
                            ),
                            (
                                crate::beautify::WatermarkPosition::TopRight,
                                "settings.quick_access.corner.top_right",
                            ),
                            (
                                crate::beautify::WatermarkPosition::BottomLeft,
                                "settings.quick_access.corner.bottom_left",
                            ),
                            (
                                crate::beautify::WatermarkPosition::BottomRight,
                                "settings.quick_access.corner.bottom_right",
                            ),
                            (
                                crate::beautify::WatermarkPosition::Center,
                                "preview.beautify.watermark_pos.center",
                            ),
                            (
                                crate::beautify::WatermarkPosition::Tiled,
                                "preview.beautify.watermark_pos.tiled",
                            ),
                        ] {
                            let selected = view.export.beautify.watermark.position == pos;
                            if design::pill_filter(ui, &i18n::t(key), selected, None).clicked() {
                                view.export.beautify.watermark.position = pos;
                                view.export.apply_beautify = true;
                                view.beautify_options_dirty = true;
                                view.dirty = true;
                            }
                        }
                    });
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(i18n::t("preview.beautify.watermark_size"))
                                .size(12.5)
                                .color(palette.ink),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.label(
                                RichText::new(format!(
                                    "{:.0} px",
                                    view.export.beautify.watermark.font_size
                                ))
                                .monospace()
                                .size(12.0)
                                .color(palette.muted),
                            );
                        });
                    });
                    let mut fs = view.export.beautify.watermark.font_size;
                    let fs_slider = ui.add(
                        egui::Slider::new(
                            &mut fs,
                            crate::beautify::MIN_WATERMARK_SIZE
                                ..=crate::beautify::MAX_WATERMARK_SIZE,
                        )
                        .step_by(1.0)
                        .show_value(false),
                    );
                    let fs_label = i18n::t("preview.beautify.watermark_size");
                    ui.ctx()
                        .accesskit_node_builder(fs_slider.id, |node| node.set_label(fs_label));
                    if fs_slider.changed() {
                        view.export.beautify.watermark.font_size = fs;
                        view.export.apply_beautify = true;
                        view.beautify_options_dirty = true;
                        view.dirty = true;
                    }
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(i18n::t("preview.beautify.watermark_opacity"))
                                .size(12.5)
                                .color(palette.ink),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.label(
                                RichText::new(format!(
                                    "{:.0}%",
                                    view.export.beautify.watermark.opacity * 100.0
                                ))
                                .monospace()
                                .size(12.0)
                                .color(palette.muted),
                            );
                        });
                    });
                    let mut op = view.export.beautify.watermark.opacity;
                    let op_slider = ui.add(
                        egui::Slider::new(
                            &mut op,
                            crate::beautify::MIN_WATERMARK_OPACITY
                                ..=crate::beautify::MAX_WATERMARK_OPACITY,
                        )
                        .show_value(false),
                    );
                    let op_label = i18n::t("preview.beautify.watermark_opacity");
                    ui.ctx()
                        .accesskit_node_builder(op_slider.id, |node| node.set_label(op_label));
                    if op_slider.changed() {
                        view.export.beautify.watermark.opacity = op;
                        view.export.apply_beautify = true;
                        view.beautify_options_dirty = true;
                        view.dirty = true;
                    }

                    // R4: 水印文字颜色（公共 HSV 拾色器）
                    let wm_color_title = i18n::t("preview.beautify.watermark_color");
                    ui.label(
                        RichText::new(&wm_color_title)
                            .size(12.5)
                            .color(palette.muted),
                    );
                    if paint_color_chip_row(
                        ui,
                        &mut view.export.beautify.watermark.color,
                        "watermark-color",
                        &wm_color_title,
                        false,
                    ) {
                        view.export.apply_beautify = true;
                        view.beautify_options_dirty = true;
                        view.dirty = true;
                    }
                }
            }
        });
}

fn beautify_has_custom_advanced(options: &crate::beautify::BeautifyOptions) -> bool {
    options.inset > 0
        || options.border_width > 0.0
        || options.frame_style != crate::beautify::BeautifyFrameStyle::None
        || !options.shadow
        || (options.shadow_strength - crate::beautify::DEFAULT_SHADOW_STRENGTH).abs() > 1e-4
        || (options.shadow_blur - crate::beautify::DEFAULT_SHADOW_BLUR).abs() > 1e-4
        || options.watermark.enabled
}

fn active_status_notice(ui: &Ui, view: &mut PreviewView) -> Option<(String, bool)> {
    if let Some(until) = view.note.as_ref().and_then(|notice| notice.until) {
        let now = Instant::now();
        if now >= until {
            view.note = None;
            view.dirty = true;
        } else {
            ui.ctx().request_repaint_after(until - now);
        }
    }
    if let Some(notice) = view.note.as_ref() {
        return Some((notice.text.clone(), notice.error));
    }
    if view.load_error.is_some() {
        return Some((i18n::t("preview.note.image_failed"), true));
    }
    if let Some(stage) = view.ocr.running_stage() {
        return Some((super::ocr::stage_label(stage), false));
    }
    if view.qr.state == QrState::Running {
        return Some((i18n::t("preview.note.qr_running"), false));
    }
    if view.busy {
        return Some((i18n::t("preview.note.transforming"), false));
    }
    None
}

fn paint_rounded_gradient_rect(
    painter: &egui::Painter,
    rect: Rect,
    radius: f32,
    start: [u8; 3],
    end: [u8; 3],
) {
    paint_rounded_gradient_rect_angled(
        painter,
        rect,
        radius,
        start,
        end,
        crate::beautify::DEFAULT_GRADIENT_ANGLE,
    );
}

fn paint_rounded_gradient_rect_angled(
    painter: &egui::Painter,
    rect: Rect,
    radius: f32,
    start: [u8; 3],
    end: [u8; 3],
    angle_deg: f32,
) {
    if rect.width() <= 0.0 || rect.height() <= 0.0 {
        return;
    }
    let first = Color32::from_rgb(start[0], start[1], start[2]);
    let last = Color32::from_rgb(end[0], end[1], end[2]);
    if start == end {
        painter.rect_filled(
            rect,
            CornerRadius::same(radius.round().clamp(0.0, 255.0) as u8),
            first,
        );
        return;
    }
    let radius = radius.clamp(0.0, (rect.width() * 0.5).min(rect.height() * 0.5));
    let color_at = |point: Pos2| -> Color32 {
        let t = crate::beautify::gradient_t_angled(
            point.x - rect.left(),
            point.y - rect.top(),
            rect.width().max(1.0),
            rect.height().max(1.0),
            angle_deg,
        );
        first.lerp_to_gamma(last, t)
    };
    let mut mesh = egui::Mesh::default();
    if radius <= 0.0 {
        for point in [
            rect.left_top(),
            rect.right_top(),
            rect.right_bottom(),
            rect.left_bottom(),
        ] {
            mesh.colored_vertex(point, color_at(point));
        }
        mesh.add_triangle(0, 1, 2);
        mesh.add_triangle(0, 2, 3);
        painter.add(egui::Shape::mesh(mesh));
        return;
    }

    const ARC_STEPS: usize = 6;
    let center = rect.center();
    mesh.colored_vertex(center, color_at(center));
    let corners = [
        (
            Pos2::new(rect.left() + radius, rect.top() + radius),
            std::f32::consts::PI,
            1.5 * std::f32::consts::PI,
        ),
        (
            Pos2::new(rect.right() - radius, rect.top() + radius),
            -0.5 * std::f32::consts::PI,
            0.0,
        ),
        (
            Pos2::new(rect.right() - radius, rect.bottom() - radius),
            0.0,
            0.5 * std::f32::consts::PI,
        ),
        (
            Pos2::new(rect.left() + radius, rect.bottom() - radius),
            0.5 * std::f32::consts::PI,
            std::f32::consts::PI,
        ),
    ];
    let mut perimeter: Vec<Pos2> = Vec::with_capacity(4 * (ARC_STEPS + 1));
    for (arc_center, start_angle, end_angle) in corners {
        for step in 0..=ARC_STEPS {
            let frac = step as f32 / ARC_STEPS as f32;
            let angle = start_angle + (end_angle - start_angle) * frac;
            let point = Pos2::new(
                (arc_center.x + radius * angle.cos()).clamp(rect.left(), rect.right()),
                (arc_center.y + radius * angle.sin()).clamp(rect.top(), rect.bottom()),
            );
            if perimeter
                .last()
                .is_none_or(|prev| prev.distance(point) > 1e-4)
            {
                perimeter.push(point);
            }
        }
    }
    if perimeter.len() > 1 && perimeter.first().unwrap().distance(*perimeter.last().unwrap()) <= 1e-4
    {
        perimeter.pop();
    }
    for &point in &perimeter {
        mesh.colored_vertex(point, color_at(point));
    }
    let count = perimeter.len();
    for i in 0..count {
        let a = 1 + i as u32;
        let b = 1 + ((i + 1) % count) as u32;
        mesh.add_triangle(0, a, b);
    }
    painter.add(egui::Shape::mesh(mesh));
}

/// 计算棋盘格在当前裁剪视口 `clip_rect` 内实际可见的矩形与行列索引区间，
/// 避免 4K 放大 200%–400% 时遍历整个 `backdrop_rect` 生成数十万个不可见矩形（R4/R9）。
pub(crate) fn checkerboard_visible_grid(
    rect: Rect,
    clip_rect: Rect,
    cell: f32,
) -> Option<(Rect, usize, usize, usize, usize)> {
    if !rect.is_positive() || cell <= 0.0 {
        return None;
    }
    let vis = rect.intersect(clip_rect);
    if !vis.is_positive() {
        return None;
    }
    let c0 = ((vis.min.x - rect.min.x) / cell).floor().max(0.0) as usize;
    let c1 = ((vis.max.x - rect.min.x) / cell).ceil().max(0.0) as usize;
    let r0 = ((vis.min.y - rect.min.y) / cell).floor().max(0.0) as usize;
    let r1 = ((vis.max.y - rect.min.y) / cell).ceil().max(0.0) as usize;
    Some((vis, r0, r1, c0, c1))
}

fn paint_checkerboard(painter: &egui::Painter, rect: Rect, dark_theme: bool) {
    let cell = 12.0f32;
    let Some((vis, r0, r1, c0, c1)) = checkerboard_visible_grid(rect, painter.clip_rect(), cell)
    else {
        return;
    };
    let light = if dark_theme {
        Color32::from_rgb(56, 62, 74)
    } else {
        Color32::from_rgb(240, 242, 246)
    };
    let dark = if dark_theme {
        Color32::from_rgb(40, 45, 55)
    } else {
        Color32::from_rgb(218, 222, 230)
    };
    painter.rect_filled(vis, CornerRadius::ZERO, light);
    for r in r0..r1 {
        for c in c0..c1 {
            if (r + c) % 2 == 1 {
                let tile = Rect::from_min_size(
                    rect.min + Vec2::new(c as f32 * cell, r as f32 * cell),
                    Vec2::splat(cell),
                )
                .intersect(vis);
                if tile.is_positive() {
                    painter.rect_filled(tile, CornerRadius::ZERO, dark);
                }
            }
        }
    }
}

fn image_corner_radius_for(radius: u32, scale: f32) -> u8 {
    (radius as f32 * scale).round().clamp(0.0, 255.0) as u8
}

/// 画布：图像、GPU 实时美化背景/阴影/圆角、标注、裁剪层、OCR/二维码高亮与悬浮岛浮层。
fn canvas(ui: &mut Ui, view: &mut PreviewView, commands: &mut Vec<PreviewCommand>) {
    let palette = Palette::from_ui(ui);
    let rect = ui.available_rect_before_wrap();
    view.canvas_rect = rect;
    if rect.width() < 32.0 || rect.height() < 32.0 {
        return;
    }
    let response = ui.allocate_rect(rect, Sense::click_and_drag());
    let painter = ui.painter().with_clip_rect(rect);

    // The workspace texture is outside the image pipeline and never enters an export.
    let base = palette.bg;
    design::wash(
        ui,
        rect,
        [
            base.lerp_to_gamma(palette.accent, 0.045),
            base,
            base.lerp_to_gamma(palette.accent, 0.025),
            base,
        ],
    );
    if view.load_error.is_some() || !view.loaded {
        painter.text(
            rect.center(),
            Align2::CENTER_CENTER,
            view.load_error
                .clone()
                .unwrap_or_else(|| i18n::t("preview.note.loading")),
            egui::FontId::proportional(14.0),
            palette.muted,
        );
        if ui
            .put(
                Rect::from_center_size(
                    rect.center() + Vec2::new(0.0, 40.0),
                    Vec2::new(120.0, 28.0),
                ),
                egui::Button::new(i18n::t("preview.ocr_panel.retry")),
            )
            .clicked()
        {
            commands.push(PreviewCommand::Reload);
        }
        return;
    }

    view.ensure_tall_top_alignment(rect);
    let view_transform = view.frame_view(rect);
    let display = view.image_size() * view_transform.scale;
    let image_rect = Rect::from_min_size(view_transform.origin, display);

    // 美化预览与 `beautify::layout_for_scale` / `beautify::apply` 同源几何与配色（R4 HiDPI 一致）。
    let frame_scale_f64 = view.frame_scale();
    let beautify_scale = crate::beautify::effective_scale(frame_scale_f64);
    let mut image_corner_radius = CornerRadius::ZERO;
    let mut clip_annotations_to_radius = false;
    let mut beautify_overlay: Option<(crate::beautify::BeautifyOptions, crate::beautify::BeautifyLayout, Rect, Rect)> = None;
    if view.export.apply_beautify {
        let options = view.export.beautify.clone().sanitized();
        let layout =
            crate::beautify::layout_for_scale(view.size.0, view.size.1, &options, frame_scale_f64);
        let scale = view_transform.scale;
        let backdrop_min =
            image_rect.min - Vec2::new(layout.origin_x as f32 * scale, layout.origin_y as f32 * scale);
        let backdrop_rect = Rect::from_min_size(
            backdrop_min,
            Vec2::new(layout.output_width as f32 * scale, layout.output_height as f32 * scale),
        );
        let card_rect = Rect::from_min_size(
            backdrop_min + Vec2::new(layout.card_x as f32 * scale, layout.card_y as f32 * scale),
            Vec2::new(layout.card_width as f32 * scale, layout.card_height as f32 * scale),
        );
        let card_r = image_corner_radius_for(layout.radius, scale);

        painter.add(
            egui::epaint::RectShape::filled(
                backdrop_rect.translate(Vec2::new(0.0, 6.0)),
                CornerRadius::same(4),
                Color32::from_black_alpha(palette.floating_shadow_alpha),
            )
            .with_blur_width(18.0),
        );

        let (preset_start, preset_end) = crate::beautify::preset_colors(&options.preset);
        match &options.background_mode {
            crate::beautify::BeautifyBackgroundMode::Preset => {
                paint_rounded_gradient_rect(&painter, backdrop_rect, 0.0, preset_start, preset_end);
            }
            crate::beautify::BeautifyBackgroundMode::Solid { color } => {
                let rgb = crate::beautify::parse_rgb_hex(color, preset_start);
                painter.rect_filled(
                    backdrop_rect,
                    CornerRadius::ZERO,
                    Color32::from_rgb(rgb[0], rgb[1], rgb[2]),
                );
            }
            crate::beautify::BeautifyBackgroundMode::Gradient {
                start,
                end,
                angle_deg,
            } => {
                let s = crate::beautify::parse_rgb_hex(start, preset_start);
                let e = crate::beautify::parse_rgb_hex(end, preset_end);
                paint_rounded_gradient_rect_angled(&painter, backdrop_rect, 0.0, s, e, *angle_deg);
            }
            crate::beautify::BeautifyBackgroundMode::Image { .. } => {
                if let Some(bg_id) = view.update_bg_image_texture(
                    ui.ctx(),
                    &options,
                    layout.output_width,
                    layout.output_height,
                ) {
                    painter.image(
                        bg_id,
                        backdrop_rect,
                        Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                        Color32::WHITE,
                    );
                } else {
                    paint_rounded_gradient_rect(
                        &painter,
                        backdrop_rect,
                        0.0,
                        preset_start,
                        preset_end,
                    );
                }
            }
            crate::beautify::BeautifyBackgroundMode::Transparent => {
                paint_checkerboard(&painter, backdrop_rect, palette.is_dark);
            }
        }

        painter.rect_stroke(
            backdrop_rect,
            CornerRadius::ZERO,
            Stroke::new(1.0, palette.line.gamma_multiply(0.8)),
            StrokeKind::Inside,
        );

        if layout.shadow_margin > 0 && options.shadow_strength > 0.0 {
            let dy = crate::beautify::shadow_offset_y(layout.shadow_margin) * scale;
            // `layout.shadow_margin` 已按 `options.shadow_blur` 线性缩放，不再重复乘算 `shadow_blur`。
            let blur = (crate::beautify::shadow_blur_radius(layout.shadow_margin) * 2.4 * scale)
                .clamp(2.0, 128.0);
            let alpha = (options.shadow_strength * 255.0).round().clamp(0.0, 230.0) as u8;
            painter.add(
                egui::epaint::RectShape::filled(
                    card_rect.translate(Vec2::new(0.0, dy)),
                    CornerRadius::same(card_r),
                    Color32::from_black_alpha(alpha),
                )
                .with_blur_width(blur),
            );
        }

        // 内框留白与窗口样机顶栏底色（位于截图下方，沿卡片圆角裁切）
        if layout.inset > 0 || layout.titlebar_height > 0 {
            let edge_rgb = view
                .source_frame
                .as_deref()
                .map(crate::beautify::sample_edge_color)
                .unwrap_or([0xF8, 0xFA, 0xFC]);
            let (bar_rgb, sep_rgb) = crate::beautify::titlebar_colors(edge_rgb);
            painter.rect_filled(
                card_rect,
                CornerRadius::same(card_r),
                Color32::from_rgb(edge_rgb[0], edge_rgb[1], edge_rgb[2]),
            );
            if layout.titlebar_height > 0 {
                let bar_h = layout.titlebar_height as f32 * scale;
                let bar_rect = Rect::from_min_size(card_rect.min, Vec2::new(card_rect.width(), bar_h));
                painter.rect_filled(
                    bar_rect,
                    CornerRadius {
                        nw: card_r,
                        ne: card_r,
                        sw: 0,
                        se: 0,
                    },
                    Color32::from_rgb(bar_rgb[0], bar_rgb[1], bar_rgb[2]),
                );
                painter.line_segment(
                    [
                        Pos2::new(bar_rect.left(), bar_rect.bottom()),
                        Pos2::new(bar_rect.right(), bar_rect.bottom()),
                    ],
                    Stroke::new(1.0, Color32::from_rgb(sep_rgb[0], sep_rgb[1], sep_rgb[2])),
                );
                let dot_colors = match options.frame_style {
                    crate::beautify::BeautifyFrameStyle::MacTitlebar => [
                        Color32::from_rgb(0xFF, 0x5F, 0x56),
                        Color32::from_rgb(0xFF, 0xBD, 0x2E),
                        Color32::from_rgb(0x27, 0xC9, 0x3F),
                    ],
                    crate::beautify::BeautifyFrameStyle::MinimalBar => {
                        let luma = 0.299 * f32::from(bar_rgb[0])
                            + 0.587 * f32::from(bar_rgb[1])
                            + 0.114 * f32::from(bar_rgb[2]);
                        let dot = if luma < 128.0 {
                            Color32::from_rgb(0x64, 0x74, 0x8B)
                        } else {
                            Color32::from_rgb(0xB4, 0xBE, 0xCC)
                        };
                        [dot, dot, dot]
                    }
                    crate::beautify::BeautifyFrameStyle::None => [Color32::TRANSPARENT; 3],
                };
                let dot_r = (bar_h * 0.19).clamp(2.0, 7.0);
                let dot_cy = bar_rect.center().y;
                let start_x = bar_rect.left() + (bar_h * 0.55).max(dot_r * 2.2);
                let spacing = dot_r * 3.1;
                for (idx, color) in dot_colors.into_iter().enumerate() {
                    let cx = start_x + idx as f32 * spacing;
                    if cx + dot_r < bar_rect.right() {
                        painter.circle_filled(Pos2::new(cx, dot_cy), dot_r, color);
                    }
                }
            }
        }

        // 计算截图区域的实际圆角裁切：有顶栏时顶角归顶栏、底角沿卡片圆角裁切；有内框时按差值收缩。
        if layout.inset == 0 && layout.titlebar_height == 0 {
            image_corner_radius = CornerRadius::same(card_r);
        } else if layout.inset == 0 && layout.titlebar_height > 0 {
            image_corner_radius = CornerRadius {
                nw: 0,
                ne: 0,
                sw: card_r,
                se: card_r,
            };
        } else {
            let inner_r = card_r.saturating_sub((layout.inset as f32 * scale).round() as u8);
            image_corner_radius = if layout.titlebar_height > 0 {
                CornerRadius {
                    nw: 0,
                    ne: 0,
                    sw: inner_r,
                    se: inner_r,
                }
            } else {
                CornerRadius::same(inner_r)
            };
        }
        clip_annotations_to_radius = image_corner_radius != CornerRadius::ZERO;
        beautify_overlay = Some((options, layout, backdrop_rect, card_rect));
    } else {
        painter.add(
            egui::epaint::RectShape::filled(
                image_rect.translate(Vec2::new(0.0, 5.0)),
                CornerRadius::same(2),
                Color32::from_black_alpha(palette.floating_shadow_alpha),
            )
            .with_blur_width(18.0),
        );
    }

    let annotations = view.editor.annotations();
    let draft = view.editor.draft_annotation();
    let active_edit_index = view.editor.active_edit_index();
    let pixel_bake = view.update_pixel_preview(
        ui.ctx(),
        &annotations,
        draft.as_ref(),
        active_edit_index,
        clip_annotations_to_radius,
    );
    let overlays_baked = pixel_bake.is_some() && !view.overlays.is_empty();
    let active_texture = if pixel_bake.is_some() {
        view.baked_texture.as_ref().or(view.texture.as_ref())
    } else {
        view.texture.as_ref()
    };

    if let Some(texture) = active_texture {
        if image_corner_radius != CornerRadius::ZERO {
            painter.add(
                egui::epaint::RectShape::filled(image_rect, image_corner_radius, Color32::WHITE)
                    .with_texture(
                        texture.id(),
                        Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                    ),
            );
        } else {
            painter.image(
                texture.id(),
                image_rect,
                Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                Color32::WHITE,
            );
        }
    }

    // R2: 当未走像素烘焙路径时，叠图紧随主图绘制、位于美化装饰（边框/水印）与标注之下，
    // 与导出链路（composite_overlays → annotated_frame → beautify）图层顺序严格一致。
    if !view.overlays.is_empty() && !overlays_baked {
        let active_keys: std::collections::HashSet<(u64, usize)> = view
            .overlays
            .iter()
            .map(|o| (o.id, Arc::as_ptr(&o.frame) as usize))
            .collect();
        view.overlay_textures.retain(|k, _| active_keys.contains(k));
        let clipped_image_painter = painter.with_clip_rect(image_rect.intersect(rect));
        let max_side = ui.ctx().input(|i| i.max_texture_side).max(1024) as u32;
        for overlay in &view.overlays {
            let key = (overlay.id, Arc::as_ptr(&overlay.frame) as usize);
            let tex_id = view
                .overlay_textures
                .entry(key)
                .or_insert_with(|| {
                    let img = color_image_clamped_to_max_side(
                        overlay.frame.width,
                        overlay.frame.height,
                        &overlay.frame.rgba,
                        max_side,
                    );
                    ui.ctx().load_texture(
                        format!("preview-overlay-{}", overlay.id),
                        img,
                        egui::TextureOptions::LINEAR,
                    )
                })
                .id();
            let orect = view_transform.rect(overlay.x, overlay.y, overlay.width, overlay.height);
            clipped_image_painter.image(
                tex_id,
                orect,
                Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                Color32::WHITE,
            );
        }
    } else if !view.overlay_textures.is_empty() {
        view.overlay_textures.clear();
    }

    if let Some((options, layout, backdrop_rect, card_rect)) = beautify_overlay {
        let scale = view_transform.scale;
        if options.border_width > 0.0 {
            let b = crate::beautify::parse_rgba_hex(&options.border_color, [255, 255, 255, 255]);
            let card_r = image_corner_radius_for(layout.radius, scale);
            painter.rect_stroke(
                card_rect,
                CornerRadius::same(card_r),
                Stroke::new(
                    (options.border_width * beautify_scale * scale).max(1.0),
                    Color32::from_rgba_unmultiplied(b[0], b[1], b[2], b[3]),
                ),
                StrokeKind::Inside,
            );
        }
        if options.watermark.is_active() {
            let text = options.watermark.text.trim();
            let phys_font_size = options
                .watermark
                .font_size
                .clamp(
                    crate::beautify::MIN_WATERMARK_SIZE,
                    crate::beautify::MAX_WATERMARK_SIZE,
                )
                * beautify_scale;
            let font_size = (phys_font_size * scale).clamp(8.0, 128.0);
            let font_id = egui::FontId::proportional(font_size);
            let rgb = crate::beautify::parse_rgb_hex(&options.watermark.color, [255, 255, 255]);
            let fg_alpha = (options.watermark.opacity * 255.0).round().clamp(1.0, 255.0) as u8;
            let sh_alpha =
                (options.watermark.opacity * 0.45 * 255.0).round().clamp(1.0, 255.0) as u8;
            let fg_color = Color32::from_rgba_unmultiplied(rgb[0], rgb[1], rgb[2], fg_alpha);
            let sh_color = Color32::from_rgba_unmultiplied(0, 0, 0, sh_alpha);
            let galley = painter.layout_no_wrap(text.to_string(), font_id.clone(), fg_color);
            let inv_scale = 1.0 / scale.max(f32::EPSILON);
            let sh_off = (beautify_scale * scale).max(1.0);
            if options.watermark.position == crate::beautify::WatermarkPosition::Tiled {
                let wm_painter = painter.with_clip_rect(backdrop_rect.intersect(rect));
                let origins = crate::beautify::watermark_tiled_origins(
                    layout.output_width as f32,
                    layout.output_height as f32,
                    galley.size().x * inv_scale,
                    galley.size().y * inv_scale,
                    phys_font_size,
                    frame_scale_f64,
                );
                let sh_galley = painter.layout_no_wrap(text.to_string(), font_id, sh_color);
                for (phys_wx, phys_wy) in origins {
                    let pos = backdrop_rect.min + Vec2::new(phys_wx * scale, phys_wy * scale);
                    wm_painter.galley(pos + Vec2::splat(sh_off), sh_galley.clone(), sh_color);
                    wm_painter.galley(pos, galley.clone(), fg_color);
                }
            } else {
                let (phys_wx, phys_wy) = crate::beautify::watermark_origin_for_scale(
                    layout.output_width as f32,
                    layout.output_height as f32,
                    galley.size().x * inv_scale,
                    galley.size().y * inv_scale,
                    phys_font_size,
                    options.watermark.position,
                    frame_scale_f64,
                );
                let pos = backdrop_rect.min + Vec2::new(phys_wx * scale, phys_wy * scale);
                let sh_galley = painter.layout_no_wrap(text.to_string(), font_id, sh_color);
                painter.galley(pos + Vec2::splat(sh_off), sh_galley, sh_color);
                painter.galley(pos, galley, fg_color);
            }
        }
    } else {
        painter.rect_stroke(
            image_rect,
            CornerRadius::ZERO,
            Stroke::new(1.0, palette.line),
            StrokeKind::Outside,
        );
    }

    // 裁剪层。
    if let Some(crop) = view.crop {
        let (x, y, width, height) = crop.rect();
        let crop_rect = view_transform.rect(x, y, width, height);
        let dim = Color32::from_rgba_unmultiplied(8, 12, 22, 145);
        for area in subtract(rect, crop_rect) {
            painter.rect_filled(area, 0.0, dim);
        }
        painter.rect_stroke(
            crop_rect,
            0.0,
            Stroke::new(1.5, palette.accent),
            StrokeKind::Inside,
        );
        for (_, (hx, hy)) in crop.handle_points() {
            let pos = view_transform.to_screen(hx, hy);
            painter.circle(pos, 4.5, Color32::WHITE, Stroke::new(1.5, palette.accent));
        }
        let label = format!("{:.0} × {:.0}", width, height);
        let badge_pos = Pos2::new(crop_rect.left() + 4.0, (crop_rect.top() - 8.0).max(rect.top() + 20.0));
        let galley = painter.layout_no_wrap(label, egui::FontId::monospace(12.0), palette.on_accent);
        let badge_rect = Rect::from_min_size(
            Pos2::new(badge_pos.x, badge_pos.y - galley.size().y - 6.0),
            galley.size() + Vec2::new(12.0, 6.0),
        );
        painter.rect_filled(badge_rect, CornerRadius::same(6), palette.accent);
        painter.galley(badge_rect.min + Vec2::new(6.0, 3.0), galley, palette.on_accent);
    }

    // 标注与草稿：像素类前缀已按原始 Z-order 烘焙进底图纹理，此处仅叠加其后的非像素图元与选中框/手柄。
    let frame_scale = view
        .source_frame
        .as_ref()
        .map_or(1.0, |frame| frame.scale.max(1.0) as f32);
    paint_annotations_with_options(
        &painter,
        view_transform,
        &annotations,
        draft.as_ref(),
        view.editor
            .selected_index()
            .map(|index| (index, palette.accent)),
        view_transform.scale,
        frame_scale,
        pixel_bake.map_or((0, false), |bake| (bake.baked_prefix, bake.draft_baked)),
    );
    // R2: 选中叠图的交互边框与四角缩放手柄始终绘制在最前，不遮挡但确保可清晰拖拉。
    if view.crop.is_none() {
        if let Some(overlay) = view.selected_overlay.and_then(|idx| view.overlays.get(idx)) {
            let orect = view_transform.rect(overlay.x, overlay.y, overlay.width, overlay.height);
            let stroke = Stroke::new(1.5, palette.accent);
            for edge in [
                [orect.left_top(), orect.right_top()],
                [orect.right_top(), orect.right_bottom()],
                [orect.right_bottom(), orect.left_bottom()],
                [orect.left_bottom(), orect.left_top()],
            ] {
                painter.extend(egui::Shape::dashed_line(&edge, stroke, 5.0, 3.5));
            }
            for (_, (hx, hy)) in overlay.handle_points() {
                let hp = view_transform.to_screen(hx, hy);
                painter.circle(hp, 4.5, Color32::WHITE, Stroke::new(1.5, palette.accent));
            }
        }
    }
    // R3: 多选联合包围盒 + 单项轻框 + Select 空白拉框多选矩形
    if view.editor.selected_indices().len() > 1 {
        let sub_stroke = Stroke::new(1.0, palette.accent.gamma_multiply(0.55));
        for &idx in view.editor.selected_indices() {
            if let Some(op) = annotations.get(idx) {
                if let Some((bx, by, bw, bh)) = super::annotation::bounds_of(op) {
                    let srect = view_transform.rect(bx, by, bw, bh);
                    painter.rect_stroke(srect, 0.0, sub_stroke, StrokeKind::Outside);
                }
            }
        }
        if let Some((ux, uy, uw, uh)) = view.editor.selected_union_bounds() {
            let urect = view_transform.rect(ux, uy, uw, uh).expand(3.0);
            let ustroke = Stroke::new(1.5, palette.accent);
            for edge in [
                [urect.left_top(), urect.right_top()],
                [urect.right_top(), urect.right_bottom()],
                [urect.right_bottom(), urect.left_bottom()],
                [urect.left_bottom(), urect.left_top()],
            ] {
                painter.extend(egui::Shape::dashed_line(&edge, ustroke, 6.0, 3.5));
            }
        }
    }
    if let Some((mx, my, mw, mh)) = view.editor.marquee_rect() {
        if mw >= 2.0 || mh >= 2.0 {
            let mrect = view_transform.rect(mx, my, mw, mh);
            painter.rect_filled(mrect, 2.0, palette.accent.gamma_multiply(0.14));
            painter.rect_stroke(
                mrect,
                2.0,
                Stroke::new(1.25, palette.accent),
                StrokeKind::Inside,
            );
        }
    }
    if view.ocr.open {
        super::ocr::paint_highlights(&painter, view_transform, &view.ocr, palette.accent);
    }
    if view.qr.open {
        super::qr::paint_highlights(&painter, view_transform, &view.qr, palette.accent);
    }

    // R2: 画布超出视口时绘制轻量滚动位置指示条（长截图浏览直观反馈当前阅读进度）。
    paint_scroll_indicators(&painter, view, rect, view_transform.scale, palette);

    interaction(ui, view, &response, rect, view_transform, commands);

    // 预览内置吸管取色放大镜 & 像素标尺悬停自动边缘测距层。
    if view.crop.is_none() && !view.ocr.open && !view.qr.open {
        if view.editor.tool == ToolId::Eyedropper {
            paint_preview_eyedropper(&painter, ui, view, view_transform, rect, palette);
        } else if view.editor.tool == ToolId::Ruler && draft.is_none() {
            paint_preview_ruler_hover(&painter, view, view_transform, palette);
        }
    }

    // 文字编辑：放在画布上层，提交/取消按钮保证鼠标可完成。
    text_editor(ui, view, view_transform, rect);

    // 悬浮轻 HUD：尺寸与瞬态状态提示、缩放轻浮标、底部居中标注悬浮岛与上下文样式胶囊。
    floating_hud_pill(ui, view, rect);
    floating_zoom_pill(ui, view, rect);
    let previous_height = view.controls_height;
    if view.crop.is_some() {
        let top = floating_crop_bar(ui, view, rect, commands);
        view.controls_height = rect.bottom() - top;
    } else {
        floating_annotation_island(ui, view, rect, commands);
        let has_style_capsule = view.selected_overlay.is_some()
            || view.editor.has_selection()
            || view.editor.tool != ToolId::Select;
        if view.ocr.open || view.qr.open || !has_style_capsule {
            view.controls_height = rect.bottom() - view.tool_island_rect.top();
        } else if view.editor.text.is_none() && !view.editor.more_open {
            let top = floating_style_capsule(ui, view, rect, commands);
            view.controls_height = rect.bottom() - top;
        }
    }
    if (previous_height - view.controls_height).abs() > 0.5 {
        ui.ctx().request_repaint();
    }
}

fn floating_hud_pill(ui: &mut Ui, view: &mut PreviewView, canvas_rect: Rect) {
    let Some((text, is_error)) = active_status_notice(ui, view) else {
        return;
    };
    let palette = Palette::from_ui(ui);
    // 窄画布下右上缩放浮标位于 top + 10（高 ~38px），瞬态提示下移避让以防重叠。
    let top_offset = if canvas_rect.width() < 560.0 {
        50.0
    } else {
        10.0
    };
    let max_width = (canvas_rect.width() - 24.0).max(120.0);
    egui::Area::new(Id::unique("preview-hud-pill"))
        .pivot(Align2::LEFT_TOP)
        .fixed_pos(Pos2::new(
            canvas_rect.left() + 12.0,
            canvas_rect.top() + top_offset,
        ))
        .constrain_to(canvas_rect.shrink(8.0))
        .order(egui::Order::Foreground)
        .show(ui.ctx(), |ui| {
            ui.set_max_width(max_width);
            if is_error {
                design::status_badge(ui, &text, BadgeTone::Danger);
            } else {
                EguiFrame::new()
                    .fill(palette.elevated.gamma_multiply(0.92))
                    .stroke(Stroke::NONE)
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(egui::Margin::symmetric(10, 4))
                    .show(ui, |ui| {
                        ui.label(RichText::new(&text).size(12.0).color(palette.ink));
                    });
            }
        });
}

fn floating_zoom_pill(ui: &mut Ui, view: &mut PreviewView, canvas_rect: Rect) {
    let palette = Palette::from_ui(ui);
    let narrow_badge = canvas_rect.width() < 760.0;
    let needed_right_space = if narrow_badge { 118.0 } else { 176.0 };
    let move_to_top = canvas_rect.width() < 560.0
        || (view.tool_island_rect.width() > 0.0
            && view.tool_island_rect.right() + needed_right_space > canvas_rect.right());
    let (pivot, pos) = if move_to_top {
        (
            Align2::RIGHT_TOP,
            Pos2::new(canvas_rect.right() - 12.0, canvas_rect.top() + 10.0),
        )
    } else {
        (
            Align2::RIGHT_BOTTOM,
            Pos2::new(canvas_rect.right() - 12.0, canvas_rect.bottom() - 14.0),
        )
    };
    egui::Area::new(Id::unique("preview-zoom-pill"))
        .pivot(pivot)
        .fixed_pos(pos)
        .constrain_to(canvas_rect.shrink(8.0))
        .order(egui::Order::Foreground)
        .show(ui.ctx(), |ui| {
            design::floating_island(ui)
                .corner_radius(CornerRadius::same(11))
                .inner_margin(egui::Margin::symmetric(6, 4))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 2.0;
                        if design::icon_button(ui, "minus", &i18n::t("preview.zoom.out")).clicked()
                        {
                            view.zoom_step(canvas_rect, false, None);
                        }
                        let percent = view.zoom_percent(canvas_rect).round() as i32;
                        let badge = i18n::tp(
                            "preview.zoom.badge",
                            &[("percent", &percent.to_string())],
                        );
                        let label = if view.is_fit() && !narrow_badge {
                            format!("{} {badge}", i18n::t("preview.zoom.fit"))
                        } else {
                            badge
                        };
                        let toggle = ui
                            .add(
                                egui::Button::new(
                                    RichText::new(label)
                                        .monospace()
                                        .size(12.0)
                                        .color(palette.ink),
                                )
                                .frame(false),
                            )
                            .on_hover_text(i18n::t("preview.zoom.toggle_title"));
                        toggle.widget_info(|| {
                            egui::WidgetInfo::labeled(
                                egui::accesskit::Role::Button,
                                true,
                                i18n::t("preview.zoom.toggle_title"),
                            )
                        });
                        if toggle.clicked() {
                            view.toggle_fit(canvas_rect);
                        }
                        if design::icon_button(ui, "plus", &i18n::t("preview.zoom.in")).clicked() {
                            view.zoom_step(canvas_rect, true, None);
                        }
                    });
                });
        });
}

fn paint_scroll_indicators(
    painter: &egui::Painter,
    view: &PreviewView,
    canvas_rect: Rect,
    scale: f32,
    palette: Palette,
) {
    let viewport = view.image_viewport(canvas_rect);
    let (display, _) = view.display_geometry_for_scale(scale);
    let pan = clamped_pan_with(view.pan, viewport, display);
    let thumb_color = palette.muted.gamma_multiply(0.55);
    let track_color = palette.line.gamma_multiply(0.35);

    if display.y > viewport.height() + 2.0 {
        let track_top = viewport.top() + 8.0;
        let track_bottom = (viewport.bottom() - 8.0).max(track_top + 24.0);
        let track_h = track_bottom - track_top;
        let ratio = (viewport.height() / display.y).clamp(0.08, 1.0);
        let thumb_h = (track_h * ratio).clamp(24.0, track_h);
        let max_y = ((display.y - viewport.height()) * 0.5).max(1.0);
        let progress = (0.5 - pan.y / (2.0 * max_y)).clamp(0.0, 1.0);
        let y0 = track_top + (track_h - thumb_h) * progress;
        let x0 = canvas_rect.right() - 9.0;
        let track = Rect::from_min_max(Pos2::new(x0, track_top), Pos2::new(x0 + 5.0, track_bottom));
        let thumb = Rect::from_min_max(Pos2::new(x0, y0), Pos2::new(x0 + 5.0, y0 + thumb_h));
        painter.rect_filled(track, CornerRadius::same(3), track_color);
        painter.rect_filled(thumb, CornerRadius::same(3), thumb_color);
    }

    if display.x > viewport.width() + 2.0 {
        let track_left = canvas_rect.left() + 12.0;
        let track_right = (canvas_rect.right() - 18.0).max(track_left + 24.0);
        let track_w = track_right - track_left;
        let ratio = (viewport.width() / display.x).clamp(0.08, 1.0);
        let thumb_w = (track_w * ratio).clamp(24.0, track_w);
        let max_x = ((display.x - viewport.width()) * 0.5).max(1.0);
        let progress = (0.5 - pan.x / (2.0 * max_x)).clamp(0.0, 1.0);
        let x0 = track_left + (track_w - thumb_w) * progress;
        let y0 = viewport.bottom() - 7.0;
        let track = Rect::from_min_max(Pos2::new(track_left, y0), Pos2::new(track_right, y0 + 5.0));
        let thumb = Rect::from_min_max(Pos2::new(x0, y0), Pos2::new(x0 + thumb_w, y0 + 5.0));
        painter.rect_filled(track, CornerRadius::same(3), track_color);
        painter.rect_filled(thumb, CornerRadius::same(3), thumb_color);
    }
}

fn annotation_island_actions(
    ui: &mut Ui,
    view: &mut PreviewView,
    commands: &mut Vec<PreviewCommand>,
) {
    let undo_enabled = !view.busy && view.can_undo();
    if ui
        .add_enabled(undo_enabled, |ui: &mut Ui| {
            design::icon_button_with_tip(
                ui,
                "undo",
                &i18n::t("preview.tool.undo"),
                &i18n::t("preview.tool.undo_title"),
            )
        })
        .clicked()
    {
        match view.undo_unified() {
            UndoStepResult::AppliedFrame(frame) => {
                commands.push(PreviewCommand::SyncSessionFrame(frame));
            }
            UndoStepResult::Applied => {}
            UndoStepResult::Nothing if view.transform_can_undo => {
                commands.push(PreviewCommand::UndoTransform);
            }
            UndoStepResult::Nothing => {}
        }
        view.dirty = true;
    }
    let redo_enabled = !view.busy && view.can_redo();
    if ui
        .add_enabled(redo_enabled, |ui: &mut Ui| {
            design::icon_button_with_tip(
                ui,
                "redo",
                &i18n::t("preview.tool.redo"),
                &i18n::t("preview.tool.redo_title"),
            )
        })
        .clicked()
    {
        match view.redo_unified() {
            UndoStepResult::AppliedFrame(frame) => {
                commands.push(PreviewCommand::SyncSessionFrame(frame));
            }
            UndoStepResult::Applied => {}
            UndoStepResult::Nothing if view.transform_can_redo => {
                commands.push(PreviewCommand::RedoTransform);
            }
            UndoStepResult::Nothing => {}
        }
        view.dirty = true;
    }
    let delete_enabled =
        !view.busy && (view.selected_overlay.is_some() || view.editor.has_selection());
    if ui
        .add_enabled(delete_enabled, |ui: &mut Ui| {
            design::icon_button_with_tip(
                ui,
                "trash",
                &i18n::t("preview.tool.delete"),
                &i18n::t("preview.tool.delete_title"),
            )
        })
        .clicked()
        && (view.delete_selected_overlay() || view.editor.delete_selected())
    {
        view.dirty = true;
    }
}

fn floating_annotation_island(
    ui: &mut Ui,
    view: &mut PreviewView,
    canvas_rect: Rect,
    commands: &mut Vec<PreviewCommand>,
) {
    let max_outer_width = (canvas_rect.width() - 16.0).max(160.0);
    let primary_count = super::annotation::registry::primary_tools()
        .filter(|tool| view.editor.enabled.contains(tool))
        .count();
    let has_secondary = super::annotation::registry::more_tools()
        .any(|tool| view.editor.enabled.contains(&tool));
    let active_secondary = super::annotation::registry::more_tools()
        .any(|tool| view.editor.enabled.contains(&tool) && view.editor.tool == tool);
    let tool_slots = primary_count + usize::from(has_secondary) + usize::from(active_secondary);
    let single_row_needed = tool_slots as f32 * 37.0 + 148.0;
    let compact = max_outer_width < single_row_needed;
    let (margin_x, margin_y): (i8, i8) = if compact { (6, 5) } else { (10, 6) };
    let inner_max_width = (max_outer_width - f32::from(margin_x) * 2.0 - 4.0).max(140.0);
    let island_top = (view.tool_island_rect.height() > 0.0).then_some(view.tool_island_rect.top());

    let area = egui::Area::new(Id::unique("preview-tool-island"))
        .pivot(Align2::CENTER_BOTTOM)
        .fixed_pos(Pos2::new(
            canvas_rect.center().x,
            canvas_rect.bottom() - 14.0,
        ))
        .constrain_to(canvas_rect.shrink(8.0))
        .order(egui::Order::Foreground)
        .show(ui.ctx(), |ui| {
            design::floating_island(ui)
                .corner_radius(CornerRadius::same(14))
                .inner_margin(egui::Margin::symmetric(margin_x, margin_y))
                .show(ui, |ui| {
                    ui.set_max_width(inner_max_width);
                    if compact {
                        let palette = Palette::from_ui(ui);
                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing.y = 4.0;
                            let tools_before = ui.min_rect();
                            if annotation_toolbar_ui(
                                ui,
                                &mut view.editor,
                                canvas_rect,
                                island_top,
                                true,
                            ) {
                                view.dismiss_recognition();
                                view.dirty = true;
                            }
                            let row1_w = ui.min_rect().width().max(tools_before.width());
                            let sep_y = ui.cursor().top();
                            let sep_left = ui.min_rect().left() + 4.0;
                            let sep_right = (ui.min_rect().left() + row1_w - 4.0).max(sep_left);
                            ui.painter().line_segment(
                                [Pos2::new(sep_left, sep_y), Pos2::new(sep_right, sep_y)],
                                Stroke::new(1.0, palette.line),
                            );
                            ui.add_space(2.0);
                            let actions_w = 98.0;
                            let pad = ((row1_w - actions_w) * 0.5).max(0.0);
                            ui.horizontal(|ui| {
                                if pad > 0.0 {
                                    ui.add_space(pad);
                                }
                                ui.spacing_mut().item_spacing.x = 4.0;
                                annotation_island_actions(ui, view, commands);
                            });
                        });
                    } else {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 4.0;
                            if annotation_toolbar_ui(
                                ui,
                                &mut view.editor,
                                canvas_rect,
                                island_top,
                                false,
                            ) {
                                view.dismiss_recognition();
                                view.dirty = true;
                            }
                            bar_divider(ui);
                            annotation_island_actions(ui, view, commands);
                        });
                    }
                });
        });
    view.tool_island_rect = area.response.rect;
}

fn floating_style_capsule(
    ui: &mut Ui,
    view: &mut PreviewView,
    canvas_rect: Rect,
    commands: &mut Vec<PreviewCommand>,
) -> f32 {
    let anchor_y = if view.tool_island_rect.height() > 0.0 {
        view.tool_island_rect.top() - 8.0
    } else {
        canvas_rect.bottom() - 64.0
    };
    let compact = canvas_rect.width() < 460.0;
    let margin_x: i8 = if compact { 8 } else { 10 };
    let max_inner_width =
        (canvas_rect.width() - 16.0 - f32::from(margin_x) * 2.0 - 4.0).max(160.0);
    egui::Area::new(Id::unique("preview-style-capsule"))
        .pivot(Align2::CENTER_BOTTOM)
        .fixed_pos(Pos2::new(canvas_rect.center().x, anchor_y))
        .constrain_to(canvas_rect.shrink(8.0))
        .order(egui::Order::Foreground)
        .show(ui.ctx(), |ui| {
            design::floating_island(ui)
                .corner_radius(CornerRadius::same(12))
                .inner_margin(egui::Margin::symmetric(margin_x, 5))
                .show(ui, |ui| {
                    ui.set_max_width(max_inner_width);
                    if view.selected_overlay.is_some() {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 6.0;
                            if design::choice(
                                ui,
                                &i18n::t("preview.overlay.delete"),
                                false,
                                None,
                            )
                            .clicked()
                            {
                                view.delete_selected_overlay();
                            }
                        });
                        return;
                    }
                    let editing_selected = view.editor.has_selection();
                    let before_defaults = view.editor.style.to_defaults();
                    if !editing_selected && view.editor.tool == ToolId::Eyedropper {
                        let palette = Palette::from_ui(ui);
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing = Vec2::new(5.0, 4.0);
                            ui.label(
                                RichText::new(i18n::t("preview.tool.eyedropper"))
                                    .size(12.5)
                                    .color(palette.muted),
                            );
                            for fmt in [
                                crate::capture::selection::ColorFormat::Hex,
                                crate::capture::selection::ColorFormat::Rgb,
                                crate::capture::selection::ColorFormat::Hsl,
                            ] {
                                if design::choice(
                                    ui,
                                    fmt.label(),
                                    view.eyedropper_format == fmt,
                                    None,
                                )
                                .clicked()
                                {
                                    view.eyedropper_format = fmt;
                                    view.dirty = true;
                                }
                            }
                        });
                        return;
                    }
                    let style_changed = ui
                        .add_enabled_ui(!view.busy, |ui| style_panel_ui(ui, &mut view.editor))
                        .inner;
                    if let Some(Annotation::Ruler {
                        x1,
                        y1,
                        x2,
                        y2,
                        scale_factor,
                        ..
                    }) = view.editor.selected_annotation()
                    {
                        let readout =
                            crate::annotate::format_ruler_label(x2 - x1, y2 - y1, *scale_factor);
                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            if design::choice(
                                ui,
                                &format!("{} ({readout})", i18n::t("preview.ruler.copy")),
                                false,
                                None,
                            )
                            .clicked()
                            {
                                commands.push(PreviewCommand::CopyText {
                                    text: readout,
                                    note_key: "preview.note.ruler_copied",
                                });
                            }
                        });
                    }
                    if style_changed {
                        if !editing_selected {
                            view.style_touched = true;
                            let after_defaults = view.editor.style.to_defaults();
                            if after_defaults != before_defaults {
                                view.defaults_dirty = true;
                            }
                        }
                        view.dirty = true;
                    }
                    if view.defaults_dirty && !view.editor.custom_color_dragging {
                        view.defaults_dirty = false;
                        let after_defaults = view.editor.style.to_defaults();
                        if after_defaults != view.defaults {
                            view.defaults = after_defaults.clone();
                            commands.push(PreviewCommand::SaveAnnotationDefaults(after_defaults));
                        }
                    }
                });
        })
        .response
        .rect
        .top()
}

fn floating_crop_bar(
    ui: &mut Ui,
    view: &mut PreviewView,
    canvas_rect: Rect,
    commands: &mut Vec<PreviewCommand>,
) -> f32 {
    let palette = Palette::from_ui(ui);
    let max_inner_width = (canvas_rect.width() - 44.0).max(160.0);
    egui::Area::new(Id::unique("preview-crop-bar"))
        .pivot(Align2::CENTER_BOTTOM)
        .fixed_pos(Pos2::new(
            canvas_rect.center().x,
            canvas_rect.bottom() - 14.0,
        ))
        .constrain_to(canvas_rect.shrink(8.0))
        .order(egui::Order::Foreground)
        .show(ui.ctx(), |ui| {
            design::floating_island(ui)
                .corner_radius(CornerRadius::same(13))
                .inner_margin(egui::Margin::symmetric(12, 7))
                .show(ui, |ui| {
                    ui.set_max_width(max_inner_width);
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = Vec2::new(8.0, 6.0);
                        ui.label(
                            RichText::new(i18n::t("preview.crop.hint"))
                                .size(12.5)
                                .color(palette.muted),
                        );
                        // 常用裁剪宽高比预设（居中内接当前帧，一键切换 1:1 / 16:9 / 4:3 / 9:16）。
                        let (fw, fh) = (f64::from(view.size.0), f64::from(view.size.1));
                        for (label, rw, rh) in [
                            ("1:1", 1.0, 1.0),
                            ("16:9", 16.0, 9.0),
                            ("4:3", 4.0, 3.0),
                            ("9:16", 9.0, 16.0),
                        ] {
                            if ui.small_button(label).clicked() && fw >= f64::from(MIN_CROP_EDGE) && fh >= f64::from(MIN_CROP_EDGE) {
                                let target_ratio = rw / rh;
                                let (nw, nh) = if fw / fh >= target_ratio {
                                    (fh * target_ratio, fh)
                                } else {
                                    (fw, fw / target_ratio)
                                };
                                let nw = nw.clamp(f64::from(MIN_CROP_EDGE), fw);
                                let nh = nh.clamp(f64::from(MIN_CROP_EDGE), fh);
                                if let Some(crop) = view.crop.as_mut() {
                                    crop.x = ((fw - nw) * 0.5).max(0.0);
                                    crop.y = ((fh - nh) * 0.5).max(0.0);
                                    crop.width = nw;
                                    crop.height = nh;
                                    crop.drag = None;
                                    view.dirty = true;
                                }
                            }
                        }
                        if ui
                            .add(
                                design::primary(ui, i18n::t("preview.crop.confirm"))
                                    .min_size(Vec2::new(68.0, 28.0)),
                            )
                            .clicked()
                        {
                            if let Some((x, y, width, height)) = view.crop_rect_pixels() {
                                if width >= MIN_CROP_EDGE && height >= MIN_CROP_EDGE {
                                    commands.push(PreviewCommand::Crop {
                                        x,
                                        y,
                                        width,
                                        height,
                                    });
                                } else {
                                    view.set_note_key_params(
                                        "preview.crop.too_small",
                                        &[("detail", &MIN_CROP_EDGE.to_string())],
                                    );
                                }
                            }
                        }
                        if ui.button(i18n::t("preview.crop.cancel")).clicked() {
                            view.exit_crop();
                        }
                    });
                });
        })
        .response
        .rect
        .top()
}

fn interaction(
    ui: &mut Ui,
    view: &mut PreviewView,
    response: &egui::Response,
    rect: Rect,
    view_transform: FrameView,
    commands: &mut Vec<PreviewCommand>,
) {
    let pointer = ui.input(|input| input.pointer.clone());
    let hovered = response.hovered();
    let space = ui.input(|input| input.key_down(Key::Space));

    // R2: 滚轮/双指交互：默认平移画布，Cmd/Ctrl+滚轮或捏合手势以光标为锚点缩放；
    // 设置切换为 `PreviewWheelMode::Zoom` 后恢复滚轮直接缩放习惯。
    if hovered {
        let smooth_scroll = ui.input(|input| input.smooth_scroll_delta);
        let zoom_delta = ui.input(|input| input.zoom_delta());
        let cmd_or_ctrl =
            ui.input(|input| input.modifiers.command || input.modifiers.ctrl);
        if (zoom_delta - 1.0).abs() > 0.001 {
            let current = view.scale_for(rect);
            let next =
                (current * zoom_delta).clamp(ZOOM_STEPS[0], ZOOM_STEPS[ZOOM_STEPS.len() - 1]);
            view.set_scale(rect, next, pointer.hover_pos());
        } else if smooth_scroll != Vec2::ZERO {
            let should_zoom = cmd_or_ctrl || view.wheel_mode == PreviewWheelMode::Zoom;
            if should_zoom {
                if smooth_scroll.y != 0.0 {
                    let factor = (smooth_scroll.y * 0.0015).exp();
                    let current = view.scale_for(rect);
                    let next =
                        (current * factor).clamp(ZOOM_STEPS[0], ZOOM_STEPS[ZOOM_STEPS.len() - 1]);
                    view.set_scale(rect, next, pointer.hover_pos());
                }
            } else {
                let scale = view.scale_for(rect);
                let (display, _) = view.display_geometry_for_scale(scale);
                let viewport = view.image_viewport(rect);
                let shift = ui.input(|input| input.modifiers.shift);
                let delta = if shift && smooth_scroll.x.abs() < 0.01 && smooth_scroll.y != 0.0 {
                    Vec2::new(smooth_scroll.y, 0.0)
                } else {
                    smooth_scroll
                };
                let next_pan = clamped_pan_with(view.pan + delta, viewport, display);
                if (next_pan - view.pan).length_sq() > 1e-4 {
                    view.pan = next_pan;
                    view.pan_target = None;
                    view.dirty = true;
                }
            }
        }
    }

    // 中键/空格拖移。
    let panning = response.dragged_by(egui::PointerButton::Middle)
        || (space && response.dragged_by(egui::PointerButton::Primary));
    if panning {
        let delta = pointer.delta();
        let scale = view.scale_for(rect);
        let (display, _) = view.display_geometry_for_scale(scale);
        view.zoom = ZoomMode::Manual(scale);
        view.pan = clamped_pan_with(view.pan + delta, view.image_viewport(rect), display);
        view.pan_target = None;
        view.dirty = true;
        ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
        return;
    }
    if hovered && space {
        ui.ctx().set_cursor_icon(CursorIcon::Grab);
    }

    // 变换/识别进行中不接受新的标注编辑，避免结果覆盖中途输入。
    if view.busy {
        return;
    }

    let press_origin = pointer.press_origin();
    let current_pos = pointer.latest_pos();
    let shift = ui.input(|input| input.modifiers.shift);
    let handle_tol = 10.0 / f64::from(view_transform.scale.max(0.1));

    // 裁剪拖选、四边/四角微调与整体平移。
    if let Some(crop) = view.crop.as_mut() {
        let frame_size = (f64::from(view.size.0), f64::from(view.size.1));
        if response.drag_started_by(egui::PointerButton::Primary) {
            if let Some(origin) = press_origin {
                let (x, y) = view_transform.to_frame(origin);
                crop.begin_drag(x, y, handle_tol, frame_size);
                view.dirty = true;
            }
        }
        if response.dragged_by(egui::PointerButton::Primary) {
            if let Some(position) = current_pos {
                let (x, y) = view_transform.to_frame(position);
                crop.update_drag(x, y, shift, frame_size);
                view.dirty = true;
            }
        }
        if response.drag_stopped_by(egui::PointerButton::Primary) {
            crop.end_drag();
            view.dirty = true;
        }
        if hovered {
            let cursor = match crop.drag {
                Some(CropDragMode::Resize { handle, .. }) => CropState::cursor_for(handle),
                Some(CropDragMode::Move { .. }) => CursorIcon::Grabbing,
                Some(CropDragMode::Create { .. }) => CursorIcon::Crosshair,
                None => pointer
                    .hover_pos()
                    .map(|pos| {
                        let (fx, fy) = view_transform.to_frame(pos);
                        if let Some(handle) = crop.hit_handle(fx, fy, handle_tol) {
                            CropState::cursor_for(handle)
                        } else if crop.contains(fx, fy) {
                            CursorIcon::Grab
                        } else {
                            CursorIcon::Crosshair
                        }
                    })
                    .unwrap_or(CursorIcon::Crosshair),
            };
            ui.ctx().set_cursor_icon(cursor);
        }
        return;
    }

    // 双击文字/气泡原位再编辑；双击其它非文字标注图元时不意外缩放画布，仅双击空白画布切换适应窗口。
    if response.double_clicked() {
        if !view.ocr.open && !view.qr.open {
            let target = pointer.interact_pos().and_then(|position| {
                let (x, y) = view_transform.to_frame(position);
                view.editor.hit(x, y)
            });
            if let Some(index) = target {
                view.editor.cancel_text();
                if view.editor.begin_text_target(index) {
                    view.dirty = true;
                }
                return;
            }
        }
        if view.editor.text.is_none() {
            view.toggle_fit(rect);
        }
        return;
    }

    // 文字输入激活时，画布点击先提交文字。
    if view.editor.text.is_some() {
        if response.clicked() {
            view.editor.commit_text();
            view.dirty = true;
        }
        return;
    }

    // OCR 面板打开时，画布支持单击选块与拖框跨行取字。
    if view.ocr.open {
        if response.drag_started_by(egui::PointerButton::Primary) {
            if let Some(origin) = press_origin {
                let (fx, fy) = view_transform.to_frame(origin);
                view.ocr.begin_marquee(fx, fy);
                view.dirty = true;
            }
        }
        if response.dragged_by(egui::PointerButton::Primary) {
            if let Some(position) = current_pos {
                let (fx, fy) = view_transform.to_frame(position);
                view.ocr.update_marquee(fx, fy);
                view.dirty = true;
            }
        }
        if response.drag_stopped_by(egui::PointerButton::Primary) {
            let _ = view.ocr.finish_marquee();
            view.dirty = true;
        }
        if response.clicked() {
            if let Some(position) = pointer.interact_pos() {
                if super::ocr::hit_at(view_transform, &mut view.ocr, position) {
                    view.dirty = true;
                }
            }
        }
        if hovered {
            ui.ctx().set_cursor_icon(CursorIcon::Crosshair);
        }
        return;
    }

    // QR 面板打开时，画布点击仅用于命中二维码框，严禁穿透触发标注绘制。
    if view.qr.open {
        if response.clicked() {
            if let Some(position) = pointer.interact_pos() {
                let (fx, fy) = view_transform.to_frame(position);
                if view.qr.hit_at(fx, fy) {
                    view.dirty = true;
                }
            }
        }
        if hovered {
            ui.ctx().set_cursor_icon(CursorIcon::Default);
        }
        return;
    }

    // 预览吸管取色：点击直接采样并复制色值，不创建标注。
    if view.editor.tool == ToolId::Eyedropper {
        if hovered {
            ui.ctx().set_cursor_icon(CursorIcon::Crosshair);
        }
        if response.clicked() {
            if let (Some(position), Some(frame)) = (pointer.interact_pos(), view.source_frame.as_ref())
            {
                let (fx, fy) = view_transform.to_frame(position);
                if fx >= 0.0
                    && fy >= 0.0
                    && fx < f64::from(frame.width)
                    && fy < f64::from(frame.height)
                {
                    let px = crate::capture::selection::composer::sample_pixel(
                        frame,
                        fx.floor() as i32,
                        fy.floor() as i32,
                    );
                    let text = crate::capture::selection::composer::format_color(
                        px,
                        view.eyedropper_format,
                    );
                    commands.push(PreviewCommand::CopyText {
                        text,
                        note_key: "preview.note.color_copied",
                    });
                }
            }
        }
        return;
    }

    // 像素标尺悬停实时边缘测距：更新 `ruler_hover`；无拖拽点击直接复制当前自动测距读数。
    if view.editor.tool == ToolId::Ruler && hovered {
        if let (Some(pos), Some(frame)) = (pointer.hover_pos(), view.source_frame.as_ref()) {
            let (fx, fy) = view_transform.to_frame(pos);
            if fx >= 0.0
                && fy >= 0.0
                && fx < f64::from(frame.width)
                && fy < f64::from(frame.height)
            {
                view.ruler_hover = crate::annotate::measure_contrast_edges(
                    &frame.rgba,
                    frame.width,
                    frame.height,
                    fx.floor() as i32,
                    fy.floor() as i32,
                );
            } else {
                view.ruler_hover = None;
            }
        }
    } else {
        view.ruler_hover = None;
    }

    // 悬停在选中图元缩放手柄上时切换缩放光标。
    if hovered {
        if let Some(pos) = pointer.hover_pos() {
            let (fx, fy) = view_transform.to_frame(pos);
            if let Some(handle) = view.editor.hit_handle(fx, fy, handle_tol) {
                let icon = match handle {
                    ResizeHandle::Nw | ResizeHandle::Se => CursorIcon::ResizeNwSe,
                    ResizeHandle::Ne | ResizeHandle::Sw => CursorIcon::ResizeNeSw,
                    ResizeHandle::N | ResizeHandle::S => CursorIcon::ResizeVertical,
                    ResizeHandle::E | ResizeHandle::W => CursorIcon::ResizeHorizontal,
                    ResizeHandle::Start
                    | ResizeHandle::End
                    | ResizeHandle::Tail
                    | ResizeHandle::CurveControl => CursorIcon::Grab,
                };
                ui.ctx().set_cursor_icon(icon);
            } else if view.editor.tool == ToolId::Ruler {
                ui.ctx().set_cursor_icon(CursorIcon::Crosshair);
            }
        }
    }

    // R2: 叠图命中、拖动移动与四角缩放交互（置于标注编辑前，选中叠图或使用 Select 工具点中叠图时优先响应）。
    if !view.overlays.is_empty() && view.editor.tool != ToolId::Eyedropper {
        if hovered {
            if let Some(pos) = pointer.hover_pos() {
                let (fx, fy) = view_transform.to_frame(pos);
                if let Some(sel_idx) = view.selected_overlay {
                    if let Some(ov) = view.overlays.get(sel_idx) {
                        if let Some(handle) = ov.hit_handle(fx, fy, handle_tol) {
                            let icon = match handle {
                                OverlayHandle::Nw | OverlayHandle::Se => CursorIcon::ResizeNwSe,
                                OverlayHandle::Ne | OverlayHandle::Sw => CursorIcon::ResizeNeSw,
                            };
                            ui.ctx().set_cursor_icon(icon);
                        }
                    }
                }
            }
        }
        if response.drag_started_by(egui::PointerButton::Primary) {
            if let Some(origin) = press_origin {
                let (fx, fy) = view_transform.to_frame(origin);
                if let Some(sel_idx) = view.selected_overlay {
                    if let Some(ov) = view.overlays.get(sel_idx) {
                        if let Some(handle) = ov.hit_handle(fx, fy, handle_tol) {
                            let orig = (ov.x, ov.y, ov.width, ov.height);
                            view.overlay_drag = Some(OverlayDragMode::Resize {
                                index: sel_idx,
                                handle,
                                before: view.overlays.clone(),
                                orig,
                                resized: false,
                            });
                            view.dirty = true;
                            return;
                        }
                    }
                }
                let hit_overlay = view
                    .overlays
                    .iter()
                    .enumerate()
                    .rev()
                    .find(|(_, ov)| ov.contains(fx, fy))
                    .map(|(idx, _)| idx);
                if let Some(ov_idx) = hit_overlay {
                    let allow_grab = view.selected_overlay == Some(ov_idx)
                        || view.editor.tool == ToolId::Select;
                    if allow_grab && view.editor.hit(fx, fy).is_none() {
                        view.editor.clear_selection();
                        view.selected_overlay = Some(ov_idx);
                        let orig_pos = (view.overlays[ov_idx].x, view.overlays[ov_idx].y);
                        view.overlay_drag = Some(OverlayDragMode::Move {
                            index: ov_idx,
                            grab: (fx, fy),
                            before: view.overlays.clone(),
                            orig_pos,
                            moved: false,
                        });
                        view.dirty = true;
                        return;
                    }
                }
            }
        }
        if view.overlay_drag.is_some() {
            if response.dragged_by(egui::PointerButton::Primary) {
                if let Some(position) = current_pos {
                    let (fx, fy) = view_transform.to_frame(position);
                    let fw = f64::from(view.size.0);
                    let fh = f64::from(view.size.1);
                    match view.overlay_drag.as_mut() {
                        Some(OverlayDragMode::Move {
                            index,
                            grab,
                            orig_pos,
                            moved,
                            ..
                        }) => {
                            if let Some(ov) = view.overlays.get_mut(*index) {
                                let nx = (orig_pos.0 + (fx - grab.0))
                                    .clamp(-ov.width + 8.0, (fw - 8.0).max(0.0));
                                let ny = (orig_pos.1 + (fy - grab.1))
                                    .clamp(-ov.height + 8.0, (fh - 8.0).max(0.0));
                                if (nx - ov.x).abs() > 1e-4 || (ny - ov.y).abs() > 1e-4 {
                                    *moved = true;
                                }
                                ov.x = nx;
                                ov.y = ny;
                                view.dirty = true;
                            }
                        }
                        Some(OverlayDragMode::Resize {
                            index,
                            handle,
                            orig,
                            resized,
                            ..
                        }) => {
                            if let Some(ov) = view.overlays.get_mut(*index) {
                                let (ox, oy, ow, oh) = *orig;
                                let aspect = (ow / oh.max(1.0)).max(0.05);
                                let anchor = match *handle {
                                    OverlayHandle::Nw => (ox + ow, oy + oh),
                                    OverlayHandle::Ne => (ox, oy + oh),
                                    OverlayHandle::Se => (ox, oy),
                                    OverlayHandle::Sw => (ox + ow, oy),
                                };
                                let mut nw = (fx - anchor.0).abs().max(16.0);
                                let mut nh = (fy - anchor.1).abs().max(16.0);
                                if !shift {
                                    // 默认等比缩放，按住 Shift 允许自由拉伸
                                    if nw / aspect > nh {
                                        nh = (nw / aspect).max(16.0);
                                    } else {
                                        nw = (nh * aspect).max(16.0);
                                    }
                                }
                                let nx = if matches!(handle, OverlayHandle::Nw | OverlayHandle::Sw) {
                                    anchor.0 - nw
                                } else {
                                    anchor.0
                                };
                                let ny = if matches!(handle, OverlayHandle::Nw | OverlayHandle::Ne) {
                                    anchor.1 - nh
                                } else {
                                    anchor.1
                                };
                                ov.x = nx;
                                ov.y = ny;
                                ov.width = nw;
                                ov.height = nh;
                                *resized = true;
                                view.dirty = true;
                            }
                        }
                        None => {}
                    }
                }
            }
            if response.drag_stopped_by(egui::PointerButton::Primary) {
                if let Some(drag) = view.overlay_drag.take() {
                    let (changed, before) = match drag {
                        OverlayDragMode::Move { before, moved, .. } => (moved, before),
                        OverlayDragMode::Resize {
                            before, resized, ..
                        } => (resized, before),
                    };
                    if changed {
                        let after = view.overlays.clone();
                        view.editor.commit_style_draft();
                        view.sync_editor_history();
                        view.push_history_entry(PreviewHistoryEntry::Overlays { before, after });
                    }
                    view.dirty = true;
                }
            }
            return;
        }
        if response.clicked() {
            if let Some(position) = pointer.interact_pos() {
                let (fx, fy) = view_transform.to_frame(position);
                if view.editor.hit(fx, fy).is_none() {
                    let hit_overlay = view
                        .overlays
                        .iter()
                        .enumerate()
                        .rev()
                        .find(|(_, ov)| ov.contains(fx, fy))
                        .map(|(idx, _)| idx);
                    if let Some(ov_idx) = hit_overlay {
                        if view.editor.tool == ToolId::Select
                            || view.selected_overlay == Some(ov_idx)
                        {
                            view.editor.clear_selection();
                            view.selected_overlay = Some(ov_idx);
                            view.dirty = true;
                            return;
                        }
                    } else if view.selected_overlay.take().is_some() {
                        view.dirty = true;
                    }
                } else if view.selected_overlay.take().is_some() {
                    view.dirty = true;
                }
            }
        }
    }

    let alt = ui.input(|input| input.modifiers.alt);

    // 标注拖拽与手柄缩放（支持 Shift+点击加减选、Select 拉框多选、Alt+拖拽克隆副本）。
    if response.drag_started_by(egui::PointerButton::Primary) {
        if let Some(origin) = press_origin {
            let (x, y) = view_transform.to_frame(origin);
            view.selected_overlay = None;
            if view
                .editor
                .pointer_down_with_modifiers(x, y, view_transform.scale, alt, shift)
                == PointerFlow::Drafting
            {
                view.dirty = true;
            }
        }
    }
    if response.dragged_by(egui::PointerButton::Primary) {
        if let Some(position) = current_pos {
            let (x, y) = view_transform.to_frame(position);
            view.editor.pointer_move_with_shift(x, y, shift);
        }
    }
    if response.drag_stopped_by(egui::PointerButton::Primary) {
        let _ = view.editor.pointer_up();
        view.dirty = true;
    }
    if response.clicked() {
        if let Some(position) = pointer.interact_pos() {
            let (x, y) = view_transform.to_frame(position);
            if view.editor.tool == ToolId::Ruler
                && view.editor.hit(x, y).is_none()
                && view.ruler_hover.is_some()
            {
                if let Some(edges) = view.ruler_hover {
                    let scale = view.source_frame.as_ref().map_or(1.0, |f| f.scale);
                    let w_str = crate::annotate::format_ruler_label(
                        f64::from(edges.horizontal_px()),
                        0.0,
                        scale,
                    );
                    let h_str = crate::annotate::format_ruler_label(
                        0.0,
                        f64::from(edges.vertical_px()),
                        scale,
                    );
                    commands.push(PreviewCommand::CopyText {
                        text: format!("{w_str} × {h_str}"),
                        note_key: "preview.note.ruler_copied",
                    });
                }
            } else {
                match view
                    .editor
                    .pointer_down_with_modifiers(x, y, view_transform.scale, alt, shift)
                {
                    PointerFlow::Drafting => {
                        view.editor.pointer_up();
                        view.dirty = true;
                    }
                    PointerFlow::Text | PointerFlow::Placed => view.dirty = true,
                    PointerFlow::Ignored => {
                        // 点击空白处且当前是文字工具：开始输入（pointer_down 已处理）。
                    }
                }
            }
        }
    }
    if response.secondary_clicked() {
        if let Some(position) = pointer.interact_pos() {
            let (x, y) = view_transform.to_frame(position);
            if view.editor.delete_at(x, y) {
                view.dirty = true;
            }
        }
    }
    // 缩放档位按钮快捷键（Ctrl +/-）。
    if ui.input_mut(|input| input.consume_key(Modifiers::COMMAND, Key::Plus))
        || ui.input_mut(|input| input.consume_key(Modifiers::COMMAND, Key::Equals))
    {
        view.zoom_step(rect, true, pointer.hover_pos());
    }
    if ui.input_mut(|input| input.consume_key(Modifiers::COMMAND, Key::Minus)) {
        view.zoom_step(rect, false, pointer.hover_pos());
    }
    let _ = commands;
}

fn text_editor(ui: &mut Ui, view: &mut PreviewView, view_transform: FrameView, canvas: Rect) {
    let Some((x, y, width, height)) = view.editor.text_editor_rect() else {
        return;
    };
    let scale = view_transform.scale.max(0.2);
    let size = Vec2::new(
        (width as f32 * scale).clamp(160.0, canvas.width()),
        (height as f32 * scale).clamp(28.0, 200.0),
    );
    let mut rect = Rect::from_min_size(view_transform.to_screen(x, y), size);
    rect = rect.translate(Vec2::new(0.0, 0.0));
    rect = clamp_rect(rect, canvas, size);
    let id = ui.make_persistent_id("preview-text-editor");
    let focus_requested = view.editor.take_text_focus_request();
    let was_focused = view.editor.text_focus;
    // R8: 跨帧 IME 组合保护——组合期间以及提交同帧绝不抢占 Enter/Esc 或误把
    // 候选框交互导致的短暂失焦当成确认关闭文本框。
    let composing = view.ime_active_frame;
    // 输入法组合期间不抢 Enter/Esc：候选确认键必须先交给 IME。
    let focused_before = ui.memory(|memory| memory.has_focus(id));
    let mut commit = false;
    let mut cancel = false;
    if focused_before {
        if composing {
            // R8: IME 组合态/提交同帧内消费 Enter/Esc，防止 TextEdit 插入多余换行
            // 或因 Esc 自行 surrender_focus 导致下一帧误判失焦关闭文本框。
            let _ = ui.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Enter));
            let _ = ui.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Escape));
        } else {
            // Enter 提交、Shift+Enter 换行；consume_key 会忽略额外 Shift，
            // 所以先用当前修饰键区分，避免把 Shift+Enter 当成提交。
            let shift = ui.input(|input| input.modifiers.shift);
            if !shift && ui.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Enter)) {
                commit = true;
            }
            if ui.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Escape)) {
                cancel = true;
            }
        }
    }
    let palette = Palette::from_ui(ui);
    let Some(draft) = view.editor.text.as_mut() else {
        return;
    };
    let text_tint = super::annotation::color(&draft.color);
    let response = ui
        .scope_builder(egui::UiBuilder::new().max_rect(rect), |ui| {
            EguiFrame::new()
                .fill(palette.elevated.gamma_multiply(0.95))
                .stroke(Stroke::new(1.5, palette.accent))
                .corner_radius(CornerRadius::same(8))
                .shadow(palette.floating_shadow())
                .inner_margin(egui::Margin::symmetric(8, 5))
                .show(ui, |ui| {
                    ui.add(
                        egui::TextEdit::multiline(&mut draft.text)
                            .id(id)
                            .frame(EguiFrame::NONE)
                            .text_color(text_tint)
                            .font(egui::FontId::proportional(
                                (draft.size as f32 * scale).clamp(12.0, 64.0),
                            ))
                            .desired_width((rect.width() - 16.0).max(120.0))
                            .hint_text(i18n::t("preview.text_placeholder")),
                    )
                })
                .inner
        })
        .inner;
    if focus_requested || (was_focused && !response.has_focus() && composing) {
        response.request_focus();
    }
    let buttons_top = (rect.bottom() + 6.0).min((canvas.bottom() - 36.0).max(canvas.top() + 4.0));
    let buttons = Rect::from_min_size(
        Pos2::new(rect.left(), buttons_top),
        Vec2::new(rect.width().max(180.0).min(canvas.width() - 16.0), 32.0),
    );
    ui.scope_builder(egui::UiBuilder::new().max_rect(buttons), |ui| {
        design::floating_island(ui)
            .corner_radius(CornerRadius::same(9))
            .inner_margin(egui::Margin::symmetric(6, 4))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    if ui
                        .add(
                            design::primary(ui, i18n::t("preview.crop.confirm"))
                                .min_size(Vec2::new(56.0, 24.0)),
                        )
                        .clicked()
                    {
                        commit = true;
                    }
                    if ui
                        .add(
                            egui::Button::new(
                                RichText::new(i18n::t("preview.crop.cancel"))
                                    .size(12.5)
                                    .color(palette.ink),
                            )
                            .corner_radius(7)
                            .min_size(Vec2::new(52.0, 24.0)),
                        )
                        .clicked()
                    {
                        cancel = true;
                    }
                });
            });
    });
    let focused_now = response.has_focus();
    view.editor.text_focus = focused_now || focus_requested || (was_focused && composing);
    if commit {
        view.editor.commit_text();
        view.ime_composing = false;
        view.ime_active_frame = false;
        view.dirty = true;
    } else if cancel {
        view.editor.cancel_text();
        view.ime_composing = false;
        view.ime_active_frame = false;
        view.dirty = true;
    } else if was_focused && !focused_now && !composing {
        // 与旧版失焦提交一致：点击画布/其他控件离开输入框时保留已输入文字。
        view.editor.commit_text();
        view.ime_composing = false;
        view.ime_active_frame = false;
        view.dirty = true;
    }
}

fn clamp_rect(rect: Rect, bounds: Rect, size: Vec2) -> Rect {
    let mut min = rect.min;
    min.x = min
        .x
        .clamp(bounds.left(), (bounds.right() - size.x).max(bounds.left()));
    min.y = min
        .y
        .clamp(bounds.top(), (bounds.bottom() - size.y).max(bounds.top()));
    Rect::from_min_size(min, size)
}

/// `outer` 去掉 `inner` 后的四块矩形（裁剪遮罩）。
fn subtract(outer: Rect, inner: Rect) -> [Rect; 4] {
    let inner = inner.intersect(outer);
    [
        Rect::from_min_max(outer.min, Pos2::new(outer.right(), inner.top())),
        Rect::from_min_max(
            Pos2::new(outer.left(), inner.bottom()),
            Pos2::new(outer.right(), outer.bottom()),
        ),
        Rect::from_min_max(
            Pos2::new(outer.left(), inner.top()),
            Pos2::new(inner.left(), inner.bottom()),
        ),
        Rect::from_min_max(
            Pos2::new(inner.right(), inner.top()),
            Pos2::new(outer.right(), inner.bottom()),
        ),
    ]
}

fn paint_preview_eyedropper(
    painter: &egui::Painter,
    ui: &Ui,
    view: &PreviewView,
    view_transform: FrameView,
    canvas_rect: Rect,
    palette: Palette,
) {
    let Some(frame) = view.source_frame.as_ref() else {
        return;
    };
    let Some(pos) = ui.input(|input| input.pointer.hover_pos()) else {
        return;
    };
    if !canvas_rect.contains(pos) {
        return;
    }
    let (fx, fy) = view_transform.to_frame(pos);
    if fx < 0.0 || fy < 0.0 || fx >= f64::from(frame.width) || fy >= f64::from(frame.height) {
        return;
    }
    let cx = fx.floor() as i32;
    let cy = fy.floor() as i32;
    let center_px = crate::capture::selection::composer::sample_pixel(frame, cx, cy);
    let color_text =
        crate::capture::selection::composer::format_color(center_px, view.eyedropper_format);

    const HALF: i32 = 3; // 7x7 像素放大网格
    const CELL: f32 = 12.0;
    let grid_side = (HALF * 2 + 1) as f32 * CELL;
    let color_galley = painter.layout_no_wrap(
        color_text,
        egui::FontId::monospace(11.0),
        palette.ink,
    );
    let min_text_row_w = 26.0 + color_galley.size().x + 10.0;
    let box_size = Vec2::new(
        (grid_side + 12.0).max(min_text_row_w).max(136.0),
        grid_side + 36.0,
    );
    let desired = Pos2::new(pos.x + 18.0, pos.y + 18.0);
    let card = clamp_rect(
        Rect::from_min_size(desired, box_size),
        canvas_rect.shrink(8.0),
        box_size,
    );
    painter.rect(
        card,
        CornerRadius::same(10),
        palette.card,
        Stroke::new(1.0, palette.line_strong),
        StrokeKind::Inside,
    );
    let grid_origin = Pos2::new(card.center().x - grid_side * 0.5, card.top() + 6.0);
    for dy in -HALF..=HALF {
        for dx in -HALF..=HALF {
            let px = crate::capture::selection::composer::sample_pixel(frame, cx + dx, cy + dy);
            let cell_rect = Rect::from_min_size(
                Pos2::new(
                    grid_origin.x + (dx + HALF) as f32 * CELL,
                    grid_origin.y + (dy + HALF) as f32 * CELL,
                ),
                Vec2::splat(CELL),
            );
            painter.rect_filled(cell_rect, 0.0, Color32::from_rgb(px[0], px[1], px[2]));
        }
    }
    let grid_rect = Rect::from_min_size(grid_origin, Vec2::splat(grid_side));
    painter.rect_stroke(
        grid_rect,
        0.0,
        Stroke::new(1.0, palette.line_strong),
        StrokeKind::Inside,
    );
    let center_cell = Rect::from_min_size(
        Pos2::new(
            grid_origin.x + HALF as f32 * CELL,
            grid_origin.y + HALF as f32 * CELL,
        ),
        Vec2::splat(CELL),
    );
    painter.rect_stroke(
        center_cell,
        0.0,
        Stroke::new(1.5, Color32::WHITE),
        StrokeKind::Inside,
    );
    let swatch_center = Pos2::new(card.left() + 14.0, grid_rect.bottom() + 15.0);
    painter.circle_filled(
        swatch_center,
        6.0,
        Color32::from_rgb(center_px[0], center_px[1], center_px[2]),
    );
    painter.circle_stroke(swatch_center, 6.0, Stroke::new(1.0, palette.line_strong));
    painter.galley(
        Pos2::new(
            swatch_center.x + 12.0,
            swatch_center.y - color_galley.size().y * 0.5,
        ),
        color_galley,
        palette.ink,
    );
}

fn paint_preview_ruler_hover(
    painter: &egui::Painter,
    view: &PreviewView,
    view_transform: FrameView,
    palette: Palette,
) {
    let Some(edges) = view.ruler_hover else {
        return;
    };
    let scale = view.source_frame.as_ref().map_or(1.0, |f| f.scale);
    let accent = palette.accent;
    let stroke = Stroke::new(1.5, accent);

    // 闭区间 [left_x, right_x] 对应像素外缘 [left_x, right_x + 1]（垂直同理），与 horizontal_px/vertical_px 严格一致。
    let hl = view_transform.to_screen(f64::from(edges.left_x), f64::from(edges.origin_y) + 0.5);
    let hr = view_transform.to_screen(f64::from(edges.right_x + 1), f64::from(edges.origin_y) + 0.5);
    let vt = view_transform.to_screen(f64::from(edges.origin_x) + 0.5, f64::from(edges.top_y));
    let vb = view_transform.to_screen(f64::from(edges.origin_x) + 0.5, f64::from(edges.bottom_y + 1));

    if edges.horizontal_px() >= 2 {
        painter.line_segment([hl, hr], stroke);
        painter.line_segment([hl + Vec2::new(0.0, -5.0), hl + Vec2::new(0.0, 5.0)], stroke);
        painter.line_segment([hr + Vec2::new(0.0, -5.0), hr + Vec2::new(0.0, 5.0)], stroke);
        let label = crate::annotate::format_ruler_label(
            f64::from(edges.horizontal_px()),
            0.0,
            scale,
        );
        let galley = painter.layout_no_wrap(label, egui::FontId::monospace(11.0), palette.on_accent);
        let mid = Pos2::new((hl.x + hr.x) * 0.5, hl.y - 14.0);
        let pill = Rect::from_center_size(mid, galley.size() + Vec2::new(10.0, 4.0));
        painter.rect_filled(pill, CornerRadius::same(5), accent);
        painter.galley(pill.min + Vec2::new(5.0, 2.0), galley, palette.on_accent);
    }
    if edges.vertical_px() >= 2 {
        painter.line_segment([vt, vb], stroke);
        painter.line_segment([vt + Vec2::new(-5.0, 0.0), vt + Vec2::new(5.0, 0.0)], stroke);
        painter.line_segment([vb + Vec2::new(-5.0, 0.0), vb + Vec2::new(5.0, 0.0)], stroke);
        let label =
            crate::annotate::format_ruler_label(0.0, f64::from(edges.vertical_px()), scale);
        let galley = painter.layout_no_wrap(label, egui::FontId::monospace(11.0), palette.on_accent);
        let mid = Pos2::new(vt.x + galley.size().x * 0.5 + 12.0, (vt.y + vb.y) * 0.5);
        let pill = Rect::from_center_size(mid, galley.size() + Vec2::new(10.0, 4.0));
        painter.rect_filled(pill, CornerRadius::same(5), accent);
        painter.galley(pill.min + Vec2::new(5.0, 2.0), galley, palette.on_accent);
    }
}
