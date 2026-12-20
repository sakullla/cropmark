//! 原生预览/标注编辑器（R4/R6/R11）。
//!
//! 会话状态与像素在 `crate::capture::session`，标注模型在
//! `ui::annotation`，OCR/二维码面板在 `ui::ocr`/`ui::qr`。本模块负责画布、
//! 裁剪/旋转/缩放/平移、工具条、图片区域交互与把用户动作转成
//! [`PreviewCommand`]；保存/复制/贴图/变换与识别由运行时执行。
//!
//! 画布上的标注是 egui 即时绘制，导出仍调用 `crate::annotate::rasterize`，
//! 因此复制/保存与所见同源。

use std::time::{Duration, Instant};

use egui::{
    Align2, Color32, CursorIcon, Id, Key, Modifiers, Pos2, Rect, RichText, Sense, Stroke,
    StrokeKind, Ui, Vec2,
};

use crate::annotate::{Annotation, FrameTransform};
use crate::capture::buffer::Frame;
use crate::hotkeys::CaptureMode;
use crate::i18n;
use crate::settings::{
    AnnotationDefaults, ExportQuality, ExportSettings, RegionTools, StoredSettings,
};

use super::annotation::{
    annotation_toolbar_ui, paint_annotations, style_panel_ui, AnnotationEditor, AnnotationStyle,
    FrameView, PointerFlow, ToolId,
};
use super::ocr::{OcrOutcome, OcrPanel, OcrState};
use super::qr::{QrOutcome, QrPanel, QrState};

#[cfg(test)]
mod tests;

/// 缩放档位（1 图像像素 = N 屏幕点）。
pub const ZOOM_STEPS: [f32; 11] = [0.1, 0.25, 0.5, 0.75, 1.0, 1.5, 2.0, 3.0, 4.0, 6.0, 8.0];
/// 与 Rust `session::MIN_CROP_EDGE` 一致的最小裁剪边长（物理像素）。
pub const MIN_CROP_EDGE: u32 = 8;
const STATUS_HIDE: Duration = Duration::from_millis(3_600);
const OCR_PANEL_WIDTH: f32 = 320.0;
const RAIL_WIDTH: f32 = 60.0;

use crate::ui::design::{self, BEAUTIFY_PRESETS};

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

#[derive(Debug, Clone, Copy, PartialEq)]
struct CropState {
    start: (f64, f64),
    current: (f64, f64),
}

impl CropState {
    fn rect(&self) -> (f64, f64, f64, f64) {
        let x = self.start.0.min(self.current.0);
        let y = self.start.1.min(self.current.1);
        (
            x,
            y,
            (self.current.0 - self.start.0).abs(),
            (self.current.1 - self.start.1).abs(),
        )
    }
}

/// 视图发给运行时的副作用。运行时负责会话、剪贴板、导出与贴图。
#[derive(Debug, Clone, PartialEq)]
pub enum PreviewCommand {
    Close,
    Copy,
    Save,
    Pin,
    UpdatePin,
    CaptureAgain,
    RotateLeft,
    RotateRight,
    Crop {
        x: u32,
        y: u32,
        width: u32,
        height: u32,
    },
    UndoTransform,
    RedoTransform,
    RecognizeOcr,
    RecognizeQr,
    CopyOcrAll,
    CopyOcrSelected,
    CopyOcrFragment(String),
    CopyQr(String),
    SetQuality(ExportQuality),
    SetBeautify(bool),
    SetBeautifyPreset(String),
    /// 载入失败后的重试：重新读取当前会话。
    Reload,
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

/// 预览窗口的展示状态。
pub struct PreviewView {
    pub editor: AnnotationEditor,
    pub ocr: OcrPanel,
    pub qr: QrPanel,
    pub export: ExportSettings,
    pub tools: RegionTools,
    pub writeback: Option<String>,
    pub mode: CaptureMode,
    pub long_capture: bool,
    pub busy: bool,
    pub transform_can_undo: bool,
    pub transform_can_redo: bool,
    pub zoom: ZoomMode,
    pub pan: Vec2,
    pub note: Option<Notice>,
    pub quality_open: bool,
    pub focused: Option<Id>,
    /// 最近一次画布矩形：状态栏缩放百分比与外部脚本共用。
    pub canvas_rect: Rect,
    size: (u32, u32),
    copy_state: u32,
    loaded_generation: u64,
    crop: Option<CropState>,
    texture: Option<egui::TextureHandle>,
    pending_frame: Option<Frame>,
    loaded: bool,
    load_error: Option<String>,
    defaults: AnnotationDefaults,
    style_touched: bool,
    transform_history: Vec<TransformRecord>,
    transform_position: usize,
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
            export: settings.export.clone(),
            tools: settings.region_tools,
            writeback: None,
            mode: CaptureMode::Region,
            long_capture: false,
            busy: false,
            transform_can_undo: false,
            transform_can_redo: false,
            zoom: ZoomMode::Fit,
            pan: Vec2::ZERO,
            note: None,
            quality_open: false,
            focused: None,
            canvas_rect: Rect::NOTHING,
            size: (0, 0),
            copy_state: 0,
            loaded_generation: 0,
            crop: None,
            texture: None,
            pending_frame: None,
            loaded: false,
            load_error: None,
            defaults,
            style_touched: false,
            transform_history: Vec::new(),
            transform_position: 0,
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
        self.export = settings.export.clone();
        self.tools = settings.region_tools;
        let enabled = tool_mask(&settings.region_tools);
        if self.editor.enabled != enabled {
            self.editor.enabled = enabled;
            if !self.editor.enabled.contains(&self.editor.tool) {
                self.editor.select_tool(ToolId::Arrow);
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
    }

    /// 载入（或重载）一次预览会话。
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
        self.pending_frame = Some(frame);
        self.editor.set_annotations(annotations);
        self.writeback = writeback;
        self.mode = mode;
        self.long_capture = long_capture;
        self.copy_state = copy_state;
        self.zoom = ZoomMode::Fit;
        self.pan = Vec2::ZERO;
        self.crop = None;
        self.busy = false;
        self.transform_can_undo = false;
        self.transform_can_redo = false;
        self.transform_history.clear();
        self.transform_position = 0;
        self.ocr.reset();
        self.qr.reset();
        self.loaded = true;
        self.load_error = None;
        self.note = None;
        self.dirty = true;
        // 打开即取字/二维码由运行时在此之后调用 `show_ocr`/`show_qr`。
    }

    pub fn set_load_error(&mut self, message: impl Into<String>) {
        self.loaded = false;
        self.load_error = Some(message.into());
        self.pending_frame = None;
        self.texture = None;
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
        self.pending_frame = Some(frame);
        self.dirty = true;
    }

    /// 应用一次旋转/裁剪结果：图元与取字结果按同一仿射变换重映射。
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
        self.editor.set_annotations(outcome.annotations);
        self.transform_can_undo = outcome.can_undo;
        self.transform_can_redo = outcome.can_redo;
        if let Some(transform) = remap {
            self.ocr.remap(transform);
        }
        self.qr.invalidate();
        self.crop = None;
        self.zoom = ZoomMode::Fit;
        self.pan = Vec2::ZERO;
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

    pub fn apply_qr(&mut self, result: Result<crate::qr::QrPayload, String>) {
        match result {
            Ok(payload) => self.qr.set_payload(payload),
            Err(message) => self.qr.fail(message),
        }
        self.busy = false;
        self.dirty = true;
    }

    pub fn show_ocr(&mut self) {
        // 与旧版激活取字一致：先提交文字、退出绘制与选中，画布只服务文本选择。
        self.editor.commit_text();
        self.editor.cancel_draft();
        self.editor.clear_selection();
        self.ocr.show();
        self.qr.close();
        self.dirty = true;
    }

    pub fn show_qr(&mut self) {
        self.editor.commit_text();
        self.editor.cancel_draft();
        self.editor.clear_selection();
        self.qr.show();
        self.ocr.close();
        self.dirty = true;
    }

    /// 手动切回标注工具时退出取字/二维码识别（旧版 onToolChange 语义）。
    pub fn dismiss_recognition(&mut self) {
        if self.ocr.open || self.qr.open {
            self.ocr.close();
            self.qr.close();
            self.dirty = true;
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

    fn upload_pending(&mut self, ctx: &egui::Context) {
        let Some(frame) = self.pending_frame.take() else {
            return;
        };
        let expected = frame.width as usize * frame.height as usize * 4;
        if frame.width == 0 || frame.height == 0 || frame.rgba.len() != expected {
            self.load_error = Some(i18n::t("preview.note.image_failed"));
            self.loaded = false;
            return;
        }
        let image = egui::ColorImage::from_rgba_unmultiplied(
            [frame.width as usize, frame.height as usize],
            &frame.rgba,
        );
        self.texture = Some(ctx.load_texture("preview-image", image, egui::TextureOptions::LINEAR));
        self.loaded = true;
        self.load_error = None;
        self.dirty = true;
    }

    fn image_size(&self) -> Vec2 {
        Vec2::new(self.size.0 as f32, self.size.1 as f32)
    }

    fn scale_for(&self, rect: Rect) -> f32 {
        let size = self.image_size();
        if size.x <= 0.0 || size.y <= 0.0 || rect.width() <= 0.0 || rect.height() <= 0.0 {
            return 1.0;
        }
        match self.zoom {
            ZoomMode::Manual(scale) => scale.clamp(ZOOM_STEPS[0], ZOOM_STEPS[ZOOM_STEPS.len() - 1]),
            ZoomMode::Fit => {
                let output = if self.export.apply_beautify {
                    let layout =
                        crate::beautify::layout(self.size.0, self.size.1, &self.export.beautify);
                    Vec2::new(layout.output_width as f32, layout.output_height as f32)
                } else {
                    size
                };
                let margin = (rect.width().min(rect.height()) * 0.04).min(18.0);
                (rect.shrink(margin).size() / output).min_elem().min(1.0)
            }
        }
    }

    fn frame_view(&self, rect: Rect) -> FrameView {
        let scale = self.scale_for(rect);
        let display = self.image_size() * scale;
        let pan = self.clamped_pan(rect, display);
        let origin = rect.center() - display / 2.0 + pan;
        FrameView { origin, scale }
    }

    fn clamped_pan(&self, rect: Rect, display: Vec2) -> Vec2 {
        clamped_pan_with(self.pan, rect, display)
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
        let size = self.image_size();
        let scale = scale.clamp(ZOOM_STEPS[0], ZOOM_STEPS[ZOOM_STEPS.len() - 1]);
        let anchor = anchor.unwrap_or_else(|| rect.center());
        let before = self.frame_view(rect);
        let (fx, fy) = before.to_frame(anchor);
        self.zoom = ZoomMode::Manual(scale);
        let pan =
            anchor - rect.center() + size * scale / 2.0 - Vec2::new(fx as f32, fy as f32) * scale;
        self.pan = clamped_pan_with(pan, rect, size * scale);
        self.dirty = true;
    }

    fn toggle_fit(&mut self, rect: Rect) {
        if self.is_fit() {
            self.set_scale(rect, 1.0, None);
        } else {
            self.zoom = ZoomMode::Fit;
            self.pan = Vec2::ZERO;
        }
        self.dirty = true;
    }

    fn fit(&mut self) {
        self.zoom = ZoomMode::Fit;
        self.pan = Vec2::ZERO;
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
        self.crop = Some(CropState {
            start: (f64::from(self.size.0) * 0.1, f64::from(self.size.1) * 0.1),
            current: (f64::from(self.size.0) * 0.9, f64::from(self.size.1) * 0.9),
        });
        self.editor.cancel_text();
        self.dirty = true;
    }

    fn exit_crop(&mut self) {
        if self.crop.take().is_some() {
            self.dirty = true;
        }
    }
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
        FrameTransform::Crop { dx, dy } => FrameTransform::Crop { dx: -dx, dy: -dy },
    }
}

fn clamped_pan_with(pan: Vec2, rect: Rect, display: Vec2) -> Vec2 {
    let max_x = ((display.x - rect.width()) / 2.0).max(0.0);
    let max_y = ((display.y - rect.height()) / 2.0).max(0.0);
    Vec2::new(pan.x.clamp(-max_x, max_x), pan.y.clamp(-max_y, max_y))
}

fn tool_mask(tools: &RegionTools) -> Vec<ToolId> {
    let mut enabled = Vec::new();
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
    ] {
        if on {
            enabled.push(tool);
        }
    }
    enabled
}

/// 画整个预览窗口。返回需要运行时执行的动作。
pub fn preview_ui(root: &mut Ui, view: &mut PreviewView) -> PreviewOutcome {
    view.upload_pending(root.ctx());
    let mut commands: Vec<PreviewCommand> = Vec::new();
    let mut close = false;

    keyboard(root, view, &mut commands, &mut close);

    egui::Panel::top("preview-top")
        .frame(
            egui::Frame::new()
                .fill(root.visuals().window_fill)
                .inner_margin(egui::Margin::symmetric(16, 10)),
        )
        .show(root, |ui| {
            top_bar(ui, view, &mut commands, &mut close);
        });

    egui::Panel::bottom("preview-status")
        .frame(
            egui::Frame::new()
                .fill(root.visuals().window_fill)
                .inner_margin(egui::Margin::symmetric(16, 4)),
        )
        .show(root, |ui| {
            status_bar(ui, view, &mut commands);
        });

    egui::Panel::left("preview-rail")
        .exact_size(RAIL_WIDTH)
        .resizable(false)
        .frame(
            egui::Frame::new()
                .fill(root.visuals().window_fill)
                .inner_margin(egui::Margin::symmetric(10, 12)),
        )
        .show(root, |ui| {
            rail(ui, view, &mut commands);
        });

    if view.ocr.open || view.qr.open {
        egui::Panel::right("preview-panel")
            .exact_size(OCR_PANEL_WIDTH)
            .resizable(false)
            .frame(
                egui::Frame::new()
                    .fill(root.visuals().window_fill)
                    .inner_margin(egui::Margin::same(16)),
            )
            .show(root, |ui| {
                if view.ocr.open {
                    match super::ocr::ocr_panel_ui(ui, &mut view.ocr) {
                        OcrOutcome::None => {}
                        OcrOutcome::Close => {
                            view.ocr.close();
                            view.dirty = true;
                        }
                        OcrOutcome::CopyAll => commands.push(PreviewCommand::CopyOcrAll),
                        OcrOutcome::CopySelected => commands.push(PreviewCommand::CopyOcrSelected),
                        OcrOutcome::CopyFragment(fragment) => {
                            commands.push(PreviewCommand::CopyOcrFragment(fragment))
                        }
                        OcrOutcome::Select(index) => {
                            view.ocr.selected = Some(index);
                            view.dirty = true;
                        }
                        OcrOutcome::Retry => {
                            // 运行时的 start_preview_ocr 自己会在真正派生线程前
                            // 设 busy；这里提前设会让它被守卫直接拒绝。
                            if !view.busy {
                                view.ocr.start();
                                commands.push(PreviewCommand::RecognizeOcr);
                            }
                        }
                    }
                }
                if view.qr.open {
                    match super::qr::qr_panel_ui(ui, &mut view.qr) {
                        QrOutcome::None => {}
                        QrOutcome::Close => {
                            view.qr.close();
                            view.dirty = true;
                        }
                        QrOutcome::Copy(text) => commands.push(PreviewCommand::CopyQr(text)),
                        QrOutcome::Retry => {
                            if !view.busy {
                                view.qr.start();
                                commands.push(PreviewCommand::RecognizeQr);
                            }
                        }
                    }
                }
            });
    }

    egui::CentralPanel::default()
        .frame(
            egui::Frame::new()
                .fill(root.visuals().panel_fill)
                .inner_margin(egui::Margin::symmetric(12, 10)),
        )
        .show(root, |ui| {
            design::sheet(ui)
                .corner_radius(12)
                .inner_margin(egui::Margin::symmetric(10, 7))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    context_bar(ui, view, &mut commands);
                });
            canvas(ui, view, &mut commands);
        });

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
    let typing = view.editor.text.is_some() || root.ctx().egui_wants_keyboard_input();
    let command = Modifiers::COMMAND;

    // Esc 与裁剪 Enter 先处理；裁剪模式随后整体让位，避免 Ctrl+S/Z/Delete
    // 等快捷键在选区调整期间生效（旧版 cropping 分支只认 Enter/Esc）。
    if root.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Escape)) {
        if view.editor.text.is_some() {
            view.editor.cancel_text();
        } else if view.crop.is_some() {
            view.exit_crop();
        } else if view.ocr.open {
            view.ocr.close();
        } else if view.qr.open {
            view.qr.close();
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
    let copy_pressed =
        !typing && !view.busy && root.input_mut(|input| input.consume_key(command, Key::C));
    if copy_pressed {
        commands.push(PreviewCommand::Copy);
    }
    if !view.busy && root.input_mut(|input| input.consume_key(command, Key::S)) {
        commands.push(PreviewCommand::Save);
    }
    let redo_pressed = !typing
        && !view.busy
        && (root.input_mut(|input| input.consume_key(command | Modifiers::SHIFT, Key::Z))
            || root.input_mut(|input| input.consume_key(command, Key::Y)));
    if redo_pressed && !view.editor.redo() && view.transform_can_redo {
        commands.push(PreviewCommand::RedoTransform);
    }
    let undo_pressed =
        !typing && !view.busy && root.input_mut(|input| input.consume_key(command, Key::Z));
    if undo_pressed && !view.editor.undo() && view.transform_can_undo {
        commands.push(PreviewCommand::UndoTransform);
    }
    let delete_pressed = !typing
        && !view.busy
        && (root.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Delete))
            || root.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Backspace)));
    if delete_pressed && view.editor.delete_selected() {
        view.dirty = true;
    }
    if typing || view.busy {
        return;
    }
    let recording = view.mode == CaptureMode::Recording;
    if !recording && root.input_mut(|input| input.consume_key(Modifiers::NONE, Key::V)) {
        if view.crop.is_some() {
            view.exit_crop();
        } else {
            view.enter_crop();
        }
    }
    if root.input_mut(|input| input.consume_key(Modifiers::NONE, Key::I)) {
        commands.push(PreviewCommand::Pin);
    }
    if root.input_mut(|input| input.consume_key(Modifiers::NONE, Key::O)) {
        if view.ocr.open {
            view.ocr.close();
            view.dirty = true;
        } else {
            view.show_ocr();
            view.ocr.start();
            commands.push(PreviewCommand::RecognizeOcr);
        }
    }
    if root.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Q)) {
        if view.qr.open {
            view.qr.close();
            view.dirty = true;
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
    // 单键工具切换（A/R/E/H/M/T/N/S/G/C/K/X + L/P/B 模式）。
    for key in [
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

fn top_bar(
    ui: &mut Ui,
    view: &mut PreviewView,
    commands: &mut Vec<PreviewCommand>,
    close: &mut bool,
) {
    ui.horizontal(|ui| {
        let wide = ui.available_width() > 765.0;
        if wide {
            design::brand(ui);
        } else {
            let (r, _) = ui.allocate_exact_size(Vec2::splat(32.0), Sense::hover());
            design::paint(ui, "brand", r.center(), r.size(), Color32::WHITE);
        }
        if wide && view.size.0 > 0 {
            ui.add_space(4.0);
            ui.label(
                RichText::new(i18n::tp(
                    "preview.zoom.dimensions",
                    &[
                        ("width", &view.size.0.to_string()),
                        ("height", &view.size.1.to_string()),
                    ],
                ))
                .size(12.5)
                .weak(),
            );
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 5.0;
            if design::icon_button(ui, "close", &i18n::t("preview.close")).clicked() {
                *close = true;
            }
            ui.add_space(4.0);
            if ui
                .add_enabled(!view.busy, |ui: &mut Ui| {
                    design::action(ui, "copy", &i18n::t("preview.action.copy"), true)
                })
                .on_hover_text(i18n::t("preview.action.copy_title"))
                .clicked()
            {
                commands.push(PreviewCommand::Copy);
            }
            if ui
                .add_enabled(!view.busy, |ui: &mut Ui| {
                    design::action(ui, "save", &i18n::t("preview.action.save"), false)
                })
                .on_hover_text(i18n::t("preview.action.save_title"))
                .clicked()
            {
                commands.push(PreviewCommand::Save);
            }
            if ui
                .add_enabled(!view.busy, |ui: &mut Ui| {
                    design::action(ui, "pin", &i18n::t("preview.action.pin"), false)
                })
                .on_hover_text(i18n::t("preview.action.pin_title"))
                .clicked()
            {
                commands.push(PreviewCommand::Pin);
            }
            ui.separator();
            if design::action(
                ui,
                "down",
                &quality_label(view.export.quality),
                view.quality_open,
            )
            .on_hover_text(i18n::t("preview.quality.group"))
            .clicked()
            {
                view.quality_open = !view.quality_open;
                view.dirty = true;
            }
            if wide {
                ui.label(
                    RichText::new(i18n::t("preview.quality.label"))
                        .size(13.0)
                        .weak(),
                );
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
    if view.quality_open {
        ui.horizontal_wrapped(|ui| {
            ui.label(i18n::t("preview.quality.label"));
            for quality in [
                ExportQuality::High,
                ExportQuality::Medium,
                ExportQuality::Low,
            ] {
                if ui
                    .selectable_label(view.export.quality == quality, quality_title(quality))
                    .clicked()
                {
                    view.export.quality = quality;
                    view.quality_open = false;
                    view.dirty = true;
                    commands.push(PreviewCommand::SetQuality(quality));
                }
            }
        });
    }
}

fn quality_label(quality: ExportQuality) -> String {
    i18n::t(match quality {
        ExportQuality::High => "preview.quality.high",
        ExportQuality::Medium => "preview.quality.medium",
        ExportQuality::Low => "preview.quality.low",
    })
}

/// 质量菜单用带说明的标题：与顶栏当前档位按钮的短标签区分（读屏与 kittest
/// 都能稳定定位具体档位）。
fn quality_title(quality: ExportQuality) -> String {
    i18n::t(match quality {
        ExportQuality::High => "preview.quality.high_title",
        ExportQuality::Medium => "preview.quality.medium_title",
        ExportQuality::Low => "preview.quality.low_title",
    })
}

fn note_ui(ui: &mut Ui, view: &mut PreviewView) {
    let default_note = if view.load_error.is_some() {
        i18n::t("preview.note.image_failed")
    } else if view.ocr.state == OcrState::Running {
        i18n::t("preview.note.ocr_running")
    } else if view.qr.state == QrState::Running {
        i18n::t("preview.note.qr_running")
    } else if view.busy {
        i18n::t("preview.note.transforming")
    } else {
        view.editor.hint()
    };
    let default_note = if default_note.trim().is_empty() {
        i18n::t("preview.note.selection_hint")
    } else {
        default_note
    };
    let (text, error) = match view.note.as_ref() {
        Some(notice) => (notice.text.clone(), notice.error),
        None => (default_note, false),
    };
    if let Some(until) = view.note.as_ref().and_then(|notice| notice.until) {
        let now = Instant::now();
        if now >= until {
            view.note = None;
            view.dirty = true;
        } else {
            ui.ctx().request_repaint_after(until - now);
        }
    }
    super::annotation::note_label(ui, &text, error);
}

fn rail(ui: &mut Ui, view: &mut PreviewView, commands: &mut Vec<PreviewCommand>) {
    egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .show(ui, |ui| rail_body(ui, view, commands));
}

fn rail_body(ui: &mut Ui, view: &mut PreviewView, commands: &mut Vec<PreviewCommand>) {
    if annotation_toolbar_ui(ui, &mut view.editor) {
        view.dismiss_recognition();
        view.dirty = true;
    }
    ui.separator();
    let ocr_enabled = view.tools.ocr;
    let qr_enabled = view.tools.qr;
    // 识别进行中不允许再次进入 Running：运行时守卫会丢弃重复任务，面板会
    // 永远停在识别中。
    if ocr_enabled
        && ui
            .add_enabled(!view.busy, |ui: &mut Ui| {
                crate::ui::design::nav(
                    ui,
                    "ocr",
                    &i18n::t("preview.action.ocr"),
                    view.ocr.open,
                    32.0,
                )
            })
            .on_hover_text(i18n::t("preview.action.ocr_title"))
            .clicked()
    {
        if view.ocr.open {
            view.ocr.close();
            view.dirty = true;
        } else {
            view.show_ocr();
            view.ocr.start();
            commands.push(PreviewCommand::RecognizeOcr);
        }
    }
    if qr_enabled
        && ui
            .add_enabled(!view.busy, |ui: &mut Ui| {
                crate::ui::design::nav(ui, "qr", &i18n::t("preview.action.qr"), view.qr.open, 32.0)
            })
            .on_hover_text(i18n::t("preview.action.qr_title"))
            .clicked()
    {
        if view.qr.open {
            view.qr.close();
            view.dirty = true;
        } else {
            view.show_qr();
            view.qr.start();
            commands.push(PreviewCommand::RecognizeQr);
        }
    }
    // 录制内容不支持旋转/裁剪（旧版 recordingContent 语义）。
    let recording = view.mode == CaptureMode::Recording;
    let crop_response = ui
        .add_enabled(!view.busy && !recording, |ui: &mut Ui| {
            crate::ui::design::nav(
                ui,
                "crop",
                &i18n::t("preview.action.crop"),
                view.crop.is_some(),
                32.0,
            )
        })
        .on_hover_text(if recording {
            i18n::t("preview.action.recording_disabled")
        } else {
            i18n::t("preview.action.crop_title")
        });
    if crop_response.clicked() {
        if view.crop.is_some() {
            view.exit_crop();
        } else {
            view.enter_crop();
        }
    }
    if ui
        .add_enabled(!view.busy && !recording, |ui: &mut Ui| {
            crate::ui::design::nav(
                ui,
                "left",
                &i18n::t("preview.action.rotate_left"),
                false,
                32.0,
            )
        })
        .on_hover_text(if recording {
            i18n::t("preview.action.recording_disabled")
        } else {
            i18n::t("preview.action.rotate_left_title")
        })
        .clicked()
    {
        commands.push(PreviewCommand::RotateLeft);
    }
    if ui
        .add_enabled(!view.busy && !recording, |ui: &mut Ui| {
            crate::ui::design::nav(
                ui,
                "right",
                &i18n::t("preview.action.rotate_right"),
                false,
                32.0,
            )
        })
        .on_hover_text(if recording {
            i18n::t("preview.action.recording_disabled")
        } else {
            i18n::t("preview.action.rotate_right_title")
        })
        .clicked()
    {
        commands.push(PreviewCommand::RotateRight);
    }
}

fn context_bar(ui: &mut Ui, view: &mut PreviewView, commands: &mut Vec<PreviewCommand>) {
    ui.spacing_mut().button_padding = egui::vec2(7.0, 4.0);
    ui.spacing_mut().item_spacing.x = 4.0;
    ui.horizontal_wrapped(|ui| {
        // 变换/识别进行中不接受样式或标注历史编辑，避免中途状态被结果覆盖。
        let style_changed = ui
            .add_enabled_ui(!view.busy, |ui| style_panel_ui(ui, &mut view.editor))
            .inner;
        if style_changed {
            view.style_touched = true;
            view.dirty = true;
        }
        let enabled = view.export.apply_beautify;
        if ui
            .add(|ui: &mut Ui| {
                let label = i18n::t("preview.beautify.toggle");
                if ui.available_size_before_wrap().x < 205.0 && !enabled {
                    design::icon_button(ui, "magic", &label)
                } else {
                    design::action(ui, "magic", &label, enabled)
                }
            })
            .on_hover_text(i18n::t("preview.beautify.toggle_title"))
            .clicked()
        {
            view.export.apply_beautify = !enabled;
            view.dirty = true;
            commands.push(PreviewCommand::SetBeautify(!enabled));
        }
        if view.export.apply_beautify {
            for (id, label_key, rgb, _) in BEAUTIFY_PRESETS {
                let selected = view.export.beautify.preset == id;
                let (rect, response) = ui.allocate_exact_size(Vec2::splat(16.0), Sense::click());
                ui.painter().circle_filled(
                    rect.center(),
                    6.5,
                    Color32::from_rgb(rgb[0], rgb[1], rgb[2]),
                );
                if selected {
                    ui.painter().circle_stroke(
                        rect.center(),
                        7.5,
                        Stroke::new(1.5, ui.visuals().text_color()),
                    );
                }
                let label = i18n::t(label_key);
                response.widget_info(|| {
                    egui::WidgetInfo::labeled(egui::accesskit::Role::Button, true, label.clone())
                });
                let response = response.on_hover_text(label);
                if response.clicked() {
                    view.export.beautify.preset = id.to_owned();
                    view.dirty = true;
                    commands.push(PreviewCommand::SetBeautifyPreset(id.to_owned()));
                }
            }
        }
        // Keep the three edit actions together when styles take up the whole row.
        if ui.available_size_before_wrap().x < 3.0 * 30.0 + 2.0 * ui.spacing().item_spacing.x {
            ui.end_row();
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let delete_enabled = !view.busy && view.editor.selected_index().is_some();
            if ui
                .add_enabled(delete_enabled, |ui: &mut Ui| {
                    design::icon_button(ui, "trash", &i18n::t("preview.tool.delete"))
                })
                .on_hover_text(i18n::t("preview.tool.delete_title"))
                .clicked()
                && view.editor.delete_selected()
            {
                view.dirty = true;
            }
            if ui
                .add_enabled(!view.busy, |ui: &mut Ui| {
                    design::icon_button(ui, "redo", &i18n::t("preview.tool.redo"))
                })
                .clicked()
            {
                if !view.editor.redo() && view.transform_can_redo {
                    commands.push(PreviewCommand::RedoTransform);
                }
                view.dirty = true;
            }
            if ui
                .add_enabled(!view.busy, |ui: &mut Ui| {
                    design::icon_button(ui, "undo", &i18n::t("preview.tool.undo"))
                })
                .clicked()
            {
                if !view.editor.undo() && view.transform_can_undo {
                    commands.push(PreviewCommand::UndoTransform);
                }
                view.dirty = true;
            }
        });
    });
}

fn status_bar(ui: &mut Ui, view: &mut PreviewView, _commands: &mut Vec<PreviewCommand>) {
    ui.horizontal(|ui| {
        let room = (ui.available_width() - 208.0).max(60.0);
        ui.allocate_ui_with_layout(
            Vec2::new(room, 30.0),
            egui::Layout::left_to_right(egui::Align::Center),
            |ui| {
                ui.style_mut().override_font_id = Some(egui::FontId::proportional(12.5));
                note_ui(ui, view);
            },
        );
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 3.0;
            let rect = if view.canvas_rect.width() > 0.0 {
                view.canvas_rect
            } else {
                ui.ctx().content_rect()
            };
            if design::icon_button(ui, "plus", &i18n::t("preview.zoom.in")).clicked() {
                view.zoom_step(rect, true, None);
            }
            let percent = view.zoom_percent(rect);
            let label = if view.is_fit() {
                format!("{}  {percent:.0}%", i18n::t("preview.zoom.fit"))
            } else {
                format!("{percent:.0}%")
            };
            let toggle = ui
                .add(egui::Button::new(RichText::new(label).size(12.5)).frame(false))
                .on_hover_text(i18n::t("preview.zoom.toggle_title"));
            toggle.widget_info(|| {
                egui::WidgetInfo::labeled(
                    egui::accesskit::Role::Button,
                    true,
                    i18n::t("preview.zoom.toggle_title"),
                )
            });
            if toggle.clicked() {
                view.toggle_fit(rect);
            }
            if design::icon_button(ui, "minus", &i18n::t("preview.zoom.out")).clicked() {
                view.zoom_step(rect, false, None);
            }
        });
    });
}

fn beautify_colors(preset: &str) -> ([u8; 3], [u8; 3]) {
    BEAUTIFY_PRESETS
        .iter()
        .find(|(id, _, _, _)| *id == preset)
        .map(|(_, _, start, end)| (*start, *end))
        .unwrap_or(([0xF4, 0xF1, 0xEA], [0xF4, 0xF1, 0xEA]))
}

fn image_corner_radius_for(radius: u32, scale: f32) -> u8 {
    (radius as f32 * scale).round().clamp(0.0, 255.0) as u8
}

/// 预设渐变背景：与导出同一组起止色，沿左上→右下方向插值。
fn paint_gradient_rect(painter: &egui::Painter, rect: Rect, start: [u8; 3], end: [u8; 3]) {
    if start == end {
        painter.rect_filled(rect, 0.0, Color32::from_rgb(start[0], start[1], start[2]));
        return;
    }
    let first = Color32::from_rgb(start[0], start[1], start[2]);
    let last = Color32::from_rgb(end[0], end[1], end[2]);
    let mid = Color32::from_rgb(
        ((u16::from(start[0]) + u16::from(end[0])) / 2) as u8,
        ((u16::from(start[1]) + u16::from(end[1])) / 2) as u8,
        ((u16::from(start[2]) + u16::from(end[2])) / 2) as u8,
    );
    let mut mesh = egui::Mesh::default();
    let base = mesh.vertices.len() as u32;
    mesh.colored_vertex(rect.left_top(), first);
    mesh.colored_vertex(rect.right_top(), mid);
    mesh.colored_vertex(rect.right_bottom(), last);
    mesh.colored_vertex(rect.left_bottom(), mid);
    mesh.add_triangle(base, base + 1, base + 2);
    mesh.add_triangle(base, base + 2, base + 3);
    painter.add(egui::Shape::mesh(mesh));
}

/// 画布：图像、标注、裁剪层、OCR/二维码高亮与指针交互。
fn canvas(ui: &mut Ui, view: &mut PreviewView, commands: &mut Vec<PreviewCommand>) {
    let rect = ui.available_rect_before_wrap();
    view.canvas_rect = rect;
    if rect.width() < 32.0 || rect.height() < 32.0 {
        return;
    }
    let response = ui.allocate_rect(rect, Sense::click_and_drag());
    let painter = ui.painter().with_clip_rect(rect);
    if view.load_error.is_none() && view.loaded && !view.export.apply_beautify {
        let transform = view.frame_view(rect);
        let bounds = Rect::from_min_size(transform.origin, view.image_size() * transform.scale);
        ui.painter().with_clip_rect(rect).add(
            egui::epaint::RectShape::filled(
                bounds.translate(Vec2::new(0.0, 4.0)),
                2,
                Color32::from_black_alpha(40),
            )
            .with_blur_width(16.0),
        );
    }

    if view.load_error.is_some() || !view.loaded {
        painter.text(
            rect.center(),
            Align2::CENTER_CENTER,
            view.load_error
                .clone()
                .unwrap_or_else(|| i18n::t("preview.note.loading")),
            egui::FontId::proportional(14.0),
            ui.visuals().weak_text_color(),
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

    let view_transform = view.frame_view(rect);
    let display = view.image_size() * view_transform.scale;
    let image_rect = Rect::from_min_size(view_transform.origin, display);
    // 美化预览与 `beautify::layout` 同几何：留白 + 圆角 + 阴影边距。
    let mut image_corner_radius = 0u8;
    if view.export.apply_beautify {
        let options = &view.export.beautify;
        let layout = crate::beautify::layout(view.size.0, view.size.1, options);
        let scale = view_transform.scale;
        let (start, end) = beautify_colors(&options.preset);
        let inset = (layout.padding + layout.shadow_margin) as f32 * scale;
        paint_gradient_rect(&painter, image_rect.expand(inset), start, end);
        if layout.shadow_margin > 0 {
            let dy = (layout.shadow_margin / 5).max(1) as f32 * scale;
            let radius = image_corner_radius_for(layout.radius, scale);
            painter.add(
                egui::epaint::RectShape::filled(
                    image_rect.translate(Vec2::new(0.0, dy)),
                    egui::CornerRadius::same(radius),
                    Color32::from_black_alpha(90),
                )
                .with_blur_width(layout.shadow_margin as f32 * scale),
            );
        }
        image_corner_radius = image_corner_radius_for(layout.radius, scale);
    }
    if let Some(texture) = &view.texture {
        if image_corner_radius > 0 {
            painter.add(
                egui::epaint::RectShape::filled(
                    image_rect,
                    egui::CornerRadius::same(image_corner_radius),
                    Color32::WHITE,
                )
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

    // 裁剪层。
    if let Some(crop) = view.crop {
        let (x, y, width, height) = crop.rect();
        let crop_rect = view_transform.rect(x, y, width, height);
        let dim = Color32::from_rgba_unmultiplied(2, 6, 23, 140);
        for area in subtract(rect, crop_rect) {
            painter.rect_filled(area, 0.0, dim);
        }
        painter.rect_stroke(
            crop_rect,
            0.0,
            Stroke::new(1.5, ui.visuals().selection.bg_fill),
            StrokeKind::Inside,
        );
        let label = format!("{:.0} × {:.0}", width, height);
        painter.text(
            crop_rect.left_top() + Vec2::new(4.0, -18.0),
            Align2::LEFT_BOTTOM,
            label,
            egui::FontId::proportional(12.0),
            Color32::WHITE,
        );
    }

    // 标注与草稿。
    let draft = view.editor.draft_annotation();
    paint_annotations(
        &painter,
        view_transform,
        &view.editor.annotations(),
        draft.as_ref(),
        view.editor
            .selected_index()
            .map(|index| (index, ui.visuals().selection.bg_fill)),
        view_transform.scale,
    );
    if view.ocr.open {
        super::ocr::paint_highlights(
            &painter,
            view_transform,
            &view.ocr,
            ui.visuals().selection.bg_fill,
        );
    }
    if view.qr.open {
        super::qr::paint_highlights(
            &painter,
            view_transform,
            &view.qr,
            ui.visuals().selection.bg_fill,
        );
    }

    interaction(ui, view, &response, rect, view_transform, commands);

    // 文字编辑：放在画布上层，提交/取消按钮保证鼠标可完成。
    text_editor(ui, view, view_transform, rect);

    // 裁剪确认条。
    if view.crop.is_some() {
        let bar = Rect::from_min_size(
            Pos2::new(rect.center().x - 150.0, rect.bottom() - 44.0),
            Vec2::new(300.0, 34.0),
        );
        egui::Area::new(egui::Id::unique("preview-crop-bar"))
            .fixed_pos(bar.min)
            .order(egui::Order::Foreground)
            .show(ui.ctx(), |ui| {
                egui::Frame::popup(ui.style()).show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(i18n::t("preview.crop.hint"));
                        if ui.button(i18n::t("preview.crop.confirm")).clicked() {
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
            });
    }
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

    // 滚轮缩放（光标为锚点）。
    if hovered {
        let scroll = ui.input(|input| input.smooth_scroll_delta.y);
        let zoom_delta = ui.input(|input| input.zoom_delta());
        if scroll != 0.0 || (zoom_delta - 1.0).abs() > 0.001 {
            let factor = if scroll != 0.0 {
                (scroll * 0.0015).exp()
            } else {
                zoom_delta
            };
            let current = view.scale_for(rect);
            let next = (current * factor).clamp(ZOOM_STEPS[0], ZOOM_STEPS[ZOOM_STEPS.len() - 1]);
            let anchor = pointer.hover_pos();
            view.set_scale(rect, next, anchor);
        }
    }

    // 中键/空格拖移。
    let panning = response.dragged_by(egui::PointerButton::Middle)
        || (space && response.dragged_by(egui::PointerButton::Primary));
    if panning {
        let delta = pointer.delta();
        let scale = view.scale_for(rect);
        view.zoom = ZoomMode::Manual(scale);
        view.pan = clamped_pan_with(view.pan + delta, rect, view.image_size() * scale);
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

    // 裁剪拖选。
    if view.crop.is_some() {
        if response.drag_started_by(egui::PointerButton::Primary) {
            if let Some(origin) = press_origin {
                let (x, y) = view_transform.to_frame(origin);
                view.crop = Some(CropState {
                    start: (x, y),
                    current: (x, y),
                });
                view.dirty = true;
            }
        }
        if response.dragged_by(egui::PointerButton::Primary) {
            if let (Some(crop), Some(position)) = (view.crop.as_mut(), current_pos) {
                let (x, y) = view_transform.to_frame(position);
                crop.current = (x, y);
                view.dirty = true;
            }
        }
        if response.drag_stopped_by(egui::PointerButton::Primary) {
            view.dirty = true;
        }
        if hovered {
            ui.ctx().set_cursor_icon(CursorIcon::Crosshair);
        }
        return;
    }

    // 双击文字/气泡原位再编辑；双击其它位置保留适应窗口切换。
    if response.double_clicked() {
        let target = pointer.interact_pos().and_then(|position| {
            let (x, y) = view_transform.to_frame(position);
            view.editor.hit(x, y)
        });
        if let Some(index) = target {
            view.editor.cancel_text();
            if view.editor.begin_text_target(index) {
                view.dirty = true;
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

    // OCR 面板打开时，画布点击用于选择文本块。
    if view.ocr.open {
        if response.clicked() {
            if let Some(position) = pointer.interact_pos() {
                if super::ocr::hit_at(view_transform, &mut view.ocr, position) {
                    view.dirty = true;
                }
            }
        }
        return;
    }

    // 标注拖拽。
    if response.drag_started_by(egui::PointerButton::Primary) {
        if let Some(origin) = press_origin {
            let (x, y) = view_transform.to_frame(origin);
            if view.editor.pointer_down(x, y) == PointerFlow::Drafting {
                view.dirty = true;
            }
        }
    }
    if response.dragged_by(egui::PointerButton::Primary) {
        if let Some(position) = current_pos {
            let (x, y) = view_transform.to_frame(position);
            view.editor.pointer_move(x, y);
        }
    }
    if response.drag_stopped_by(egui::PointerButton::Primary) && view.editor.pointer_up() {
        view.dirty = true;
    }
    if response.clicked() {
        if let Some(position) = pointer.interact_pos() {
            let (x, y) = view_transform.to_frame(position);
            match view.editor.pointer_down(x, y) {
                PointerFlow::Drafting => {
                    view.editor.pointer_up();
                }
                PointerFlow::Text | PointerFlow::Placed => view.dirty = true,
                PointerFlow::Ignored => {
                    // 点击空白处且当前是文字工具：开始输入（pointer_down 已处理）。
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
    // 任一 IME 事件（预编辑/提交/删除周边）都说明这一帧的 Enter 属于输入法，
    // 不能当作确认提交。
    let composing = ui.input(|input| {
        input
            .events
            .iter()
            .any(|event| matches!(event, egui::Event::Ime(_)))
    });
    // 输入法组合期间不抢 Enter/Esc：候选确认键必须先交给 IME。
    let focused_before = ui.memory(|memory| memory.has_focus(id));
    let mut commit = false;
    let mut cancel = false;
    if focused_before && !composing {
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
    let Some(draft) = view.editor.text.as_mut() else {
        return;
    };
    let response = ui.put(
        rect,
        egui::TextEdit::multiline(&mut draft.text)
            .id(id)
            .font(egui::FontId::proportional(
                (draft.size as f32 * scale).clamp(10.0, 64.0),
            ))
            .desired_width(rect.width())
            .hint_text(i18n::t("preview.text_placeholder")),
    );
    if focus_requested {
        response.request_focus();
    }
    let buttons = Rect::from_min_size(
        Pos2::new(rect.left(), rect.bottom() + 2.0),
        Vec2::new(rect.width().min(180.0), 26.0),
    );
    ui.scope_builder(egui::UiBuilder::new().max_rect(buttons), |ui| {
        ui.horizontal(|ui| {
            if ui.button(i18n::t("preview.crop.confirm")).clicked() {
                commit = true;
            }
            if ui.button(i18n::t("preview.crop.cancel")).clicked() {
                cancel = true;
            }
        });
    });
    let focused_now = response.has_focus();
    view.editor.text_focus = focused_now || focus_requested;
    if commit {
        view.editor.commit_text();
        view.dirty = true;
    } else if cancel {
        view.editor.cancel_text();
        view.dirty = true;
    } else if was_focused && !focused_now && !composing {
        // 与旧版失焦提交一致：点击画布/其他控件离开输入框时保留已输入文字。
        view.editor.commit_text();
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
