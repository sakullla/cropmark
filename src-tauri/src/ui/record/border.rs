//! R10 录制边框与录制中再标注层。
//!
//! 边框画在录制区域上（窗口本身透明，鼠标默认穿透）；进入标注模式后由
//! 运行时打开命中测试，本视图接收拖动并把标注发回核心会话。坐标按
//! `HudRegion.scale` 转成录制帧物理像素，与 `annotation_inset` 的核对口径
//! 一致。

use egui::{Align2, Color32, CursorIcon, FontId, Pos2, Rect, Sense, Stroke, StrokeKind, Ui, Vec2};

use crate::annotate::{Annotation, Point};
use crate::record::hud::HudRegion;
use crate::record::RecordingPhase;

use super::RecordCommand;

/// 边框厚度（逻辑像素），与核心 `BORDER_LOGICAL` 对齐。
pub const BORDER_THICKNESS: f32 = 4.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BorderTool {
    #[default]
    Rect,
    Arrow,
}

pub struct BorderView {
    region: Option<HudRegion>,
    phase: Option<RecordingPhase>,
    interactive: bool,
    tool: BorderTool,
    annotations: Vec<Annotation>,
    draft: Option<Draft>,
    dirty: bool,
}

struct Draft {
    start: Pos2,
    current: Pos2,
}

impl Default for BorderView {
    fn default() -> Self {
        Self {
            region: None,
            phase: None,
            interactive: false,
            tool: BorderTool::Rect,
            annotations: Vec::new(),
            draft: None,
            dirty: true,
        }
    }
}

impl BorderView {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_context(&mut self, region: Option<HudRegion>) {
        self.region = region;
        if region.is_none() {
            self.annotations.clear();
            self.draft = None;
        }
        self.dirty = true;
    }

    pub fn set_phase(&mut self, phase: Option<RecordingPhase>) {
        self.phase = phase;
        self.dirty = true;
    }

    pub fn set_interactive(&mut self, interactive: bool) {
        if self.interactive != interactive {
            self.interactive = interactive;
            self.draft = None;
            self.dirty = true;
            // 退出标注模式不再清空：这些标注同时属于录制结果，清空后再回传
            // 会覆盖掉选区阶段已有的标注。会话结束时由 `set_context(None)`
            // 统一复位。
        }
    }

    /// 从录制会话同步当前标注（含选区壳带来的标注）。
    ///
    /// 只在非标注模式同步，避免用户正在绘制时被后台状态覆盖。
    pub fn seed_annotations(&mut self, annotations: Vec<Annotation>) {
        if self.interactive {
            return;
        }
        if self.annotations != annotations {
            self.annotations = annotations;
            self.dirty = true;
        }
    }

    pub fn interactive(&self) -> bool {
        self.interactive
    }

    pub fn annotations(&self) -> &[Annotation] {
        &self.annotations
    }

    pub fn region(&self) -> Option<&HudRegion> {
        self.region.as_ref()
    }

    pub fn take_dirty(&mut self) -> bool {
        std::mem::take(&mut self.dirty)
    }

    /// 顶部工具行高度，让标注内容避让；非标注模式为 0。
    fn toolbar_height(&self) -> f32 {
        if self.interactive {
            crate::record::native_chrome::TOOLBAR_HEIGHT_LOGICAL as f32
        } else {
            0.0
        }
    }
}

/// 区域四边的边框矩形（顺序：上、右、下、左）。窗口没有透明背景时也只画环。
pub fn border_rects(size: Vec2, thickness: f32) -> [Rect; 4] {
    let thickness = thickness.max(1.0).min(size.x.min(size.y) / 2.0);
    [
        Rect::from_min_max(Pos2::ZERO, Pos2::new(size.x, thickness)),
        Rect::from_min_max(
            Pos2::new(size.x - thickness, 0.0),
            Pos2::new(size.x, size.y),
        ),
        Rect::from_min_max(
            Pos2::new(0.0, size.y - thickness),
            Pos2::new(size.x, size.y),
        ),
        Rect::from_min_max(Pos2::ZERO, Pos2::new(thickness, size.y)),
    ]
}

pub fn border_color(phase: Option<RecordingPhase>, interactive: bool) -> Color32 {
    match phase {
        Some(RecordingPhase::Paused) => Color32::from_rgb(240, 178, 64),
        Some(RecordingPhase::Failed) => Color32::from_rgb(220, 70, 70),
        Some(RecordingPhase::Ready) | Some(RecordingPhase::Countdown) => {
            Color32::from_rgb(64, 150, 230)
        }
        _ if interactive => Color32::from_rgb(255, 120, 80),
        _ => Color32::from_rgb(235, 70, 70),
    }
}

/// 画录制边框与标注。返回需要运行时的动作。
pub fn border_ui(ui: &mut Ui, view: &mut BorderView) -> Option<Vec<RecordCommand>> {
    let _region = view.region.as_ref()?;
    let mut commands = Vec::new();
    let mut annotations_changed = false;
    let rect = ui.max_rect();
    let color = border_color(view.phase, view.interactive);
    for border in border_rects(rect.size(), BORDER_THICKNESS) {
        ui.painter()
            .rect_filled(border.translate(rect.min.to_vec2()), 0.0, color);
    }

    if view.interactive {
        ui.scope_builder(
            egui::UiBuilder::new().max_rect(Rect::from_min_size(
                Pos2::new(rect.center().x - 130.0, rect.min.y + BORDER_THICKNESS + 4.0),
                Vec2::new(260.0, view.toolbar_height() - 6.0),
            )),
            |ui| {
                egui::Frame::popup(ui.style()).show(ui, |ui| {
                    ui.horizontal(|ui| {
                        let rect_selected = view.tool == BorderTool::Rect;
                        let arrow_selected = view.tool == BorderTool::Arrow;
                        if ui
                            .selectable_label(rect_selected, crate::i18n::t("selection.tool.rect"))
                            .clicked()
                        {
                            view.tool = BorderTool::Rect;
                            view.dirty = true;
                        }
                        if ui
                            .selectable_label(
                                arrow_selected,
                                crate::i18n::t("selection.tool.arrow"),
                            )
                            .clicked()
                        {
                            view.tool = BorderTool::Arrow;
                            view.dirty = true;
                        }
                        if ui.button(crate::i18n::t("selection.tool.undo")).clicked() {
                            view.annotations.pop();
                            view.dirty = true;
                            annotations_changed = true;
                        }
                        if ui.button(crate::i18n::t("record.bar.draw_done")).clicked() {
                            let annotations = view.annotations.clone();
                            view.set_interactive(false);
                            commands.push(RecordCommand::SetAnnotations(annotations));
                            commands.push(RecordCommand::Annotate(false));
                        }
                    });
                });
            },
        );
    }

    // 绘制区与 native 捕获矩形对齐：顶部避开工具行，底部避开提示带，
    // 用户在这里画的标注一定会进入成片。
    let annotation_rect = Rect::from_min_max(
        Pos2::new(
            rect.min.x + BORDER_THICKNESS,
            rect.min.y + view.toolbar_height() + BORDER_THICKNESS + 4.0,
        ),
        Pos2::new(
            rect.max.x - BORDER_THICKNESS,
            rect.max.y
                - (crate::record::native_chrome::HINT_HEIGHT_LOGICAL as f32 + BORDER_THICKNESS),
        ),
    );
    let response = ui.allocate_rect(annotation_rect, Sense::drag());
    if view.interactive {
        ui.ctx().set_cursor_icon(CursorIcon::Crosshair);
        if let Some(pointer) = response.interact_pointer_pos() {
            if response.drag_started() {
                view.draft = Some(Draft {
                    start: pointer,
                    current: pointer,
                });
            }
            if let Some(draft) = view.draft.as_mut() {
                draft.current = pointer;
                view.dirty = true;
            }
        }
        if response.drag_stopped() {
            if let Some(draft) = view.draft.take() {
                if let Some(annotation) = draft_annotation(view, &draft, rect.min) {
                    view.annotations.push(annotation);
                    view.dirty = true;
                    annotations_changed = true;
                }
            }
        }
    }

    // 已提交标注 + 正在拖动的草稿。
    for annotation in &view.annotations {
        paint_annotation(ui, rect.min, view.region.as_ref(), annotation, false);
    }
    if let Some(draft) = view.draft.as_ref() {
        if let Some(annotation) = draft_annotation(view, draft, rect.min) {
            paint_annotation(ui, rect.min, view.region.as_ref(), &annotation, true);
        }
    }
    if view.interactive {
        ui.painter().text(
            Pos2::new(rect.center().x, rect.max.y - 22.0),
            Align2::CENTER_CENTER,
            crate::i18n::t("record.overlay.hint"),
            FontId::proportional(12.0),
            Color32::WHITE,
        );
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(100));
    } else {
        // 暂停/继续会改变边框颜色；边框窗口不接收输入，靠轻量轮询同步阶段。
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(250));
    }

    let mut emitted = commands;
    if annotations_changed {
        emitted.push(RecordCommand::SetAnnotations(view.annotations.clone()));
    }
    if emitted.is_empty() {
        None
    } else {
        Some(emitted)
    }
}

fn draft_annotation(view: &BorderView, draft: &Draft, origin: Pos2) -> Option<Annotation> {
    let scale = view
        .region
        .as_ref()
        .map(|region| region.scale)
        .unwrap_or(1.0);
    let start = draft.start - origin;
    let end = draft.current - origin;
    if (end - start).length() < 2.0 {
        return None;
    }
    let to_physical = |position: Pos2| {
        let local = position - origin;
        Point {
            x: f64::from(local.x) * scale,
            y: f64::from(local.y) * scale,
        }
    };
    let color = "#e5484d".to_owned();
    match view.tool {
        BorderTool::Rect => {
            let x = start.x.min(end.x) as f64 * scale;
            let y = start.y.min(end.y) as f64 * scale;
            let width = (start.x - end.x).abs() as f64 * scale;
            let height = (start.y - end.y).abs() as f64 * scale;
            Some(Annotation::Rect {
                x,
                y,
                width,
                height,
                color,
                stroke_width: None,
            })
        }
        BorderTool::Arrow => Some(Annotation::Arrow {
            from: to_physical(draft.start),
            to: to_physical(draft.current),
            color,
            stroke_width: None,
        }),
    }
}

fn paint_annotation(
    ui: &Ui,
    origin: Pos2,
    region: Option<&HudRegion>,
    annotation: &Annotation,
    draft: bool,
) {
    let scale = region.map(|region| region.scale).unwrap_or(1.0);
    let stroke = Stroke::new(
        if draft { 1.5 } else { 2.0 },
        if draft {
            Color32::from_rgba_unmultiplied(229, 72, 77, 170)
        } else {
            Color32::from_rgb(229, 72, 77)
        },
    );
    let map = |point: &Point| {
        Pos2::new(
            origin.x + (point.x / scale) as f32,
            origin.y + (point.y / scale) as f32,
        )
    };
    match annotation {
        Annotation::Rect {
            x,
            y,
            width,
            height,
            ..
        } => {
            let rect = Rect::from_min_size(
                Pos2::new(
                    origin.x + (*x / scale) as f32,
                    origin.y + (*y / scale) as f32,
                ),
                Vec2::new((*width / scale) as f32, (*height / scale) as f32),
            );
            ui.painter()
                .rect_stroke(rect, 0.0, stroke, StrokeKind::Middle);
        }
        Annotation::Arrow { from, to, .. } => {
            let from = map(from);
            let to = map(to);
            ui.painter().line_segment([from, to], stroke);
            let direction = (to - from).normalized();
            let normal = Vec2::new(-direction.y, direction.x);
            let back = to - direction * 10.0;
            ui.painter().line_segment([to, back + normal * 4.0], stroke);
            ui.painter().line_segment([to, back - normal * 4.0], stroke);
        }
        _ => {}
    }
}
