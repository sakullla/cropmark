//! R6/R10 录制边框、就绪态调框、3-2-1 画面倒计时与完整录制标注层。
//!
//! 边框覆盖层窗口向外紧贴捕获区外缘（在 Windows/macOS 上受
//! `window_effects::set_content_protected(true)` 保护，绝不进入成片）：
//! - `Ready` 态：支持框内拖移与四边/四角手柄实时调整录制区，同步核心会话与控制条；
//! - `Countdown` 态：在录制框中央绘制醒目 3-2-1 倒计时与取消提示；
//! - `Recording`/`Paused` 态：复刻 `ui::annotation::ui::paint_annotations` 全量绘制
//!   15 种标注变体（含选区阶段带入图元），进入标注模式后提供矩形/箭头/画笔/荧光笔、
//!   7 色板、线宽、空栈禁用撤销与一键清屏。

use egui::{
    Align2, Color32, CornerRadius, CursorIcon, FontId, Margin, Pos2, Rect, RichText, Sense, Stroke,
    StrokeKind, Ui, Vec2,
};

use crate::annotate::{Annotation, Point};
use crate::record::hud::HudRegion;
use crate::record::{RecordRegion, RecordingPhase};

use super::super::annotation::{self as annotation_ui, FrameView};
use super::super::design;
use super::super::theme::{Accent, Palette};
use super::{countdown_seconds, RecordCommand};

/// 边框厚度（逻辑像素），与核心 `native_chrome::BORDER_LOGICAL` 对齐。
pub const BORDER_THICKNESS: f32 = 3.0;

/// 录制期标注色板（与选区/预览标注色板保持一致）。
pub const BORDER_COLORS: [&str; 7] = [
    "#e5484d", "#f59e0b", "#22c55e", "#3b82f6", "#a855f7", "#18181b", "#ffffff",
];

/// 录制期标注线宽档位（逻辑像素）。
pub const BORDER_STROKE_WIDTHS: [f64; 3] = [2.0, 3.0, 5.0];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BorderTool {
    #[default]
    Rect,
    Arrow,
    Pen,
    Highlighter,
}

/// 就绪态拖移/调整录制框的操作手柄。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadyHandle {
    Move,
    North,
    South,
    East,
    West,
    NorthWest,
    NorthEast,
    SouthWest,
    SouthEast,
}

impl ReadyHandle {
    fn cursor(self, dragging: bool) -> CursorIcon {
        match self {
            Self::Move if dragging => CursorIcon::Grabbing,
            Self::Move => CursorIcon::Grab,
            Self::North | Self::South => CursorIcon::ResizeVertical,
            Self::East | Self::West => CursorIcon::ResizeHorizontal,
            Self::NorthWest | Self::SouthEast => CursorIcon::ResizeNwSe,
            Self::NorthEast | Self::SouthWest => CursorIcon::ResizeNeSw,
        }
    }
}

struct ReadyDrag {
    handle: ReadyHandle,
    start_global: Pos2,
    start_region: RecordRegion,
    last_emitted: RecordRegion,
    last_local: Pos2,
}

enum Draft {
    TwoPoint { start: Pos2, current: Pos2 },
    Freehand { points: Vec<Pos2> },
}

pub struct BorderView {
    region: Option<HudRegion>,
    monitor_size: Option<(u32, u32)>,
    overlay_origin: (f64, f64),
    pointer_screen: Option<Pos2>,
    capture_insets: (f32, f32, f32, f32),
    capture_protected: bool,
    phase: Option<RecordingPhase>,
    countdown_ms: Option<u64>,
    interactive: bool,
    tool: BorderTool,
    color: String,
    stroke_width: f64,
    annotations: Vec<Annotation>,
    draft: Option<Draft>,
    ready_drag: Option<ReadyDrag>,
    dirty: bool,
}

impl Default for BorderView {
    fn default() -> Self {
        Self {
            region: None,
            monitor_size: None,
            overlay_origin: (0.0, 0.0),
            pointer_screen: None,
            capture_insets: (0.0, 0.0, 0.0, 0.0),
            capture_protected: crate::platform::window_effects::content_protection_supported(),
            phase: None,
            countdown_ms: None,
            interactive: false,
            tool: BorderTool::Rect,
            color: BORDER_COLORS[0].to_owned(),
            stroke_width: BORDER_STROKE_WIDTHS[1],
            annotations: Vec::new(),
            draft: None,
            ready_drag: None,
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
            self.ready_drag = None;
            self.pointer_screen = None;
            self.countdown_ms = None;
        }
        self.dirty = true;
    }

    /// 同步外扩边框布局参数：显示器尺寸、窗口当前逻辑原点、四边外扩内边距与防捕获状态。
    pub fn set_layout(
        &mut self,
        monitor_size: Option<(u32, u32)>,
        overlay_origin: (f64, f64),
        capture_insets: (f32, f32, f32, f32),
        capture_protected: bool,
    ) {
        self.monitor_size = monitor_size;
        self.overlay_origin = overlay_origin;
        self.capture_insets = capture_insets;
        self.capture_protected = capture_protected;
    }

    /// 记录在 `WindowEvent::CursorMoved` 时刻同步采集的屏幕逻辑光标坐标。
    /// 返回值表示坐标是否发生变化。
    pub fn set_pointer_screen(&mut self, pos: Option<Pos2>) -> bool {
        if self.pointer_screen == pos {
            return false;
        }
        self.pointer_screen = pos;
        true
    }

    pub fn is_ready_dragging(&self) -> bool {
        self.ready_drag.is_some()
    }

    pub fn set_phase(&mut self, phase: Option<RecordingPhase>) {
        if self.phase != phase {
            if phase != Some(RecordingPhase::Ready) {
                self.ready_drag = None;
                self.pointer_screen = None;
            }
            if phase != Some(RecordingPhase::Countdown) {
                self.countdown_ms = None;
            }
            self.phase = phase;
            self.dirty = true;
        }
    }

    pub fn set_countdown_ms(&mut self, countdown_ms: Option<u64>) {
        if self.countdown_ms != countdown_ms {
            self.countdown_ms = countdown_ms;
            self.dirty = true;
        }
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

    pub fn tool(&self) -> BorderTool {
        self.tool
    }

    pub fn color(&self) -> &str {
        &self.color
    }

    pub fn stroke_width(&self) -> f64 {
        self.stroke_width
    }

    pub fn annotations(&self) -> &[Annotation] {
        &self.annotations
    }

    pub fn region(&self) -> Option<&HudRegion> {
        self.region.as_ref()
    }

    pub fn countdown_ms(&self) -> Option<u64> {
        self.countdown_ms
    }

    pub fn take_dirty(&mut self) -> bool {
        std::mem::take(&mut self.dirty)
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

/// 按当前 [`Palette`] 语义色映射录制阶段与标注态边框颜色。
pub fn border_color_for(
    palette: Palette,
    phase: Option<RecordingPhase>,
    interactive: bool,
) -> Color32 {
    match phase {
        Some(RecordingPhase::Paused) => palette.warning,
        Some(RecordingPhase::Failed) => palette.danger,
        Some(RecordingPhase::Ready) | Some(RecordingPhase::Countdown) => palette.accent,
        _ if interactive => palette.accent,
        _ => palette.danger,
    }
}

pub fn border_color(phase: Option<RecordingPhase>, interactive: bool) -> Color32 {
    border_color_for(Palette::new(Accent::Cobalt, true), phase, interactive)
}

/// 判断就绪态指针命中的录制框操作手柄（四角优先，其次四边，最后框内平移）。
pub fn hit_ready_handle(capture_rect: Rect, pos: Pos2) -> Option<ReadyHandle> {
    let corner_r = 12.0;
    let corners = [
        (ReadyHandle::NorthWest, capture_rect.left_top()),
        (ReadyHandle::NorthEast, capture_rect.right_top()),
        (ReadyHandle::SouthWest, capture_rect.left_bottom()),
        (ReadyHandle::SouthEast, capture_rect.right_bottom()),
    ];
    for (handle, pt) in corners {
        if pos.distance(pt) <= corner_r {
            return Some(handle);
        }
    }
    let edge = 10.0;
    let expanded = capture_rect.expand(edge);
    if !expanded.contains(pos) {
        return None;
    }
    if (pos.y - capture_rect.top()).abs() <= edge {
        return Some(ReadyHandle::North);
    }
    if (pos.y - capture_rect.bottom()).abs() <= edge {
        return Some(ReadyHandle::South);
    }
    if (pos.x - capture_rect.left()).abs() <= edge {
        return Some(ReadyHandle::West);
    }
    if (pos.x - capture_rect.right()).abs() <= edge {
        return Some(ReadyHandle::East);
    }
    if capture_rect.contains(pos) {
        Some(ReadyHandle::Move)
    } else {
        None
    }
}

/// 根据就绪态拖拽偏移计算新的物理像素录制区（偶数对齐并钳制到显示器范围）。
pub fn apply_ready_drag(
    start: RecordRegion,
    handle: ReadyHandle,
    delta_px: (i32, i32),
    monitor_size: Option<(u32, u32)>,
    scale: f64,
) -> RecordRegion {
    let scale = if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    };
    let (mon_w, mon_h) = monitor_size
        .map(|(w, h)| (w as i32, h as i32))
        .unwrap_or((i32::MAX / 2, i32::MAX / 2));
    let min_edge = ((32.0 * scale).round() as i32)
        .max(16)
        .min(mon_w)
        .min(mon_h)
        & !1;
    let min_edge = min_edge.max(2);

    let (dx, dy) = delta_px;
    let mut left = start.x as i32;
    let mut top = start.y as i32;
    let mut right = left.saturating_add(start.width as i32);
    let mut bottom = top.saturating_add(start.height as i32);

    match handle {
        ReadyHandle::Move => {
            let w = right - left;
            let h = bottom - top;
            left = left.saturating_add(dx).clamp(0, (mon_w - w).max(0));
            top = top.saturating_add(dy).clamp(0, (mon_h - h).max(0));
            right = left + w;
            bottom = top + h;
        }
        _ => {
            if matches!(
                handle,
                ReadyHandle::West | ReadyHandle::NorthWest | ReadyHandle::SouthWest
            ) {
                left = left.saturating_add(dx).clamp(0, right - min_edge);
            }
            if matches!(
                handle,
                ReadyHandle::East | ReadyHandle::NorthEast | ReadyHandle::SouthEast
            ) {
                right = right.saturating_add(dx).clamp(left + min_edge, mon_w);
            }
            if matches!(
                handle,
                ReadyHandle::North | ReadyHandle::NorthWest | ReadyHandle::NorthEast
            ) {
                top = top.saturating_add(dy).clamp(0, bottom - min_edge);
            }
            if matches!(
                handle,
                ReadyHandle::South | ReadyHandle::SouthWest | ReadyHandle::SouthEast
            ) {
                bottom = bottom.saturating_add(dy).clamp(top + min_edge, mon_h);
            }
        }
    }

    let mut width = (right - left) & !1;
    let mut height = (bottom - top) & !1;
    if width < min_edge {
        width = min_edge;
    }
    if height < min_edge {
        height = min_edge;
    }
    // 拖拽左边/上边时若因偶数取整缩 1px，右/下边保持锚定。
    if matches!(
        handle,
        ReadyHandle::West | ReadyHandle::NorthWest | ReadyHandle::SouthWest
    ) {
        left = (right - width).max(0);
    }
    if matches!(
        handle,
        ReadyHandle::North | ReadyHandle::NorthWest | ReadyHandle::NorthEast
    ) {
        top = (bottom - height).max(0);
    }
    if left + width > mon_w {
        left = (mon_w - width).max(0);
    }
    if top + height > mon_h {
        top = (mon_h - height).max(0);
    }
    RecordRegion::new(left as u32, top as u32, width as u32, height as u32)
}

/// 画录制边框、就绪态调框手柄、3-2-1 画面倒计时与录制期完整标注。
pub fn border_ui(ui: &mut Ui, view: &mut BorderView) -> Option<Vec<RecordCommand>> {
    let region = *view.region.as_ref()?;
    let scale = if region.scale.is_finite() && region.scale > 0.0 {
        region.scale
    } else {
        1.0
    };
    let palette = Palette::from_ui(ui);
    let mut commands = Vec::new();
    let mut annotations_changed = false;
    let rect = ui.max_rect();
    let (pad_l, pad_t, pad_r, pad_b) = view.capture_insets;
    let capture_rect = Rect::from_min_max(
        Pos2::new(
            (rect.min.x + pad_l).min(rect.max.x),
            (rect.min.y + pad_t).min(rect.max.y),
        ),
        Pos2::new(
            (rect.max.x - pad_r).max(rect.min.x + pad_l),
            (rect.max.y - pad_b).max(rect.min.y + pad_t),
        ),
    );

    let color = border_color_for(palette, view.phase, view.interactive);
    let allow_edge_fallback = view.capture_protected
        || matches!(
            view.phase,
            Some(RecordingPhase::Ready) | Some(RecordingPhase::Countdown)
        );
    paint_outward_border(
        ui.painter(),
        rect,
        capture_rect,
        color,
        allow_edge_fallback,
    );

    // 1. 全量绘制已提交标注 + 草稿（复用 preview 同源 paint_annotations_with_options，
    // 传入真实 frame_scale 保证高 DPI 下箭头头部与线宽与导出一致）。
    let frame_view = FrameView {
        origin: capture_rect.min,
        scale: (1.0 / scale) as f32,
    };
    let draft_op = view
        .draft
        .as_ref()
        .and_then(|draft| draft_annotation(view, draft, capture_rect.min, scale));
    {
        let painter = ui.painter().with_clip_rect(capture_rect);
        annotation_ui::paint_annotations_with_options(
            &painter,
            frame_view,
            &view.annotations,
            draft_op.as_ref(),
            None,
            frame_view.scale,
            scale as f32,
            (0, false),
        );
    }

    // 2. 就绪态：支持拖拽四边/四角缩放与框内拖移录制区。
    if view.phase == Some(RecordingPhase::Ready) && !view.interactive {
        paint_ready_handles(ui.painter(), capture_rect, palette, &region);
        let response = ui.allocate_rect(rect, Sense::drag());
        let pointer_local = response
            .interact_pointer_pos()
            .or_else(|| response.hover_pos());
        let pointer_delta = ui.input(|i| i.pointer.delta());
        let pointer_any_down = ui.input(|i| i.pointer.any_down());
        if let Some(local) = pointer_local {
            let active_handle = view
                .ready_drag
                .as_ref()
                .map(|drag| drag.handle)
                .or_else(|| hit_ready_handle(capture_rect, local));
            if let Some(handle) = active_handle {
                ui.ctx()
                    .set_cursor_icon(handle.cursor(view.ready_drag.is_some()));
            }
            let local_to_global = Pos2::new(
                view.overlay_origin.0 as f32 + local.x,
                view.overlay_origin.1 as f32 + local.y,
            );
            if response.drag_started() {
                if let Some(handle) = hit_ready_handle(capture_rect, local) {
                    let start_region =
                        RecordRegion::new(region.x, region.y, region.width, region.height);
                    let start_global = view.pointer_screen.unwrap_or(local_to_global);
                    view.ready_drag = Some(ReadyDrag {
                        handle,
                        start_global,
                        start_region,
                        last_emitted: start_region,
                        last_local: local,
                    });
                    view.dirty = true;
                }
            }
            if let Some(drag) = view.ready_drag.as_mut() {
                // 优先使用宿主在 CursorMoved 时刻采集的屏幕逻辑坐标，避免窗口
                // set_outer_position 后触发的合成重绘把旧局部坐标叠加上新窗口原点
                // 导致正反馈失控；无屏幕坐标时（无头测试 / Wayland）仅在真实指针位移帧更新。
                let next_global = if let Some(screen_pos) = view.pointer_screen {
                    drag.last_local = local;
                    Some(screen_pos)
                } else if pointer_delta != Vec2::ZERO || local != drag.last_local {
                    drag.last_local = local;
                    Some(local_to_global)
                } else {
                    None
                };
                if let Some(global) = next_global {
                    let delta_logical = global - drag.start_global;
                    let delta_px = (
                        (f64::from(delta_logical.x) * scale).round() as i32,
                        (f64::from(delta_logical.y) * scale).round() as i32,
                    );
                    let next = apply_ready_drag(
                        drag.start_region,
                        drag.handle,
                        delta_px,
                        view.monitor_size,
                        scale,
                    );
                    if next != drag.last_emitted {
                        drag.last_emitted = next;
                        commands.push(RecordCommand::UpdateRegion(next));
                        view.dirty = true;
                    }
                }
            }
        }
        if response.drag_stopped() || (view.ready_drag.is_some() && !pointer_any_down) {
            view.ready_drag = None;
            view.dirty = true;
        }
    }

    // 3. 倒计时态：录制框中央绘制醒目 3-2-1 视觉倒计时。
    if view.phase == Some(RecordingPhase::Countdown) {
        paint_countdown_overlay(
            ui.painter(),
            capture_rect,
            palette,
            view.countdown_ms.unwrap_or(crate::record::COUNTDOWN_MS),
        );
    }

    // 4. 录制期标注模式：浮动工具条 + 捕获区手绘/图元绘制交互。
    if view.interactive {
        let toolbar_height = 64.0_f32;
        let max_bar_w = (capture_rect.width() - 12.0).max(1.0);
        let bar_w = max_bar_w.min(460.0);
        let bar_rect = Rect::from_min_size(
            Pos2::new(
                capture_rect.center().x - bar_w * 0.5,
                capture_rect.min.y + 6.0,
            ),
            Vec2::new(bar_w, toolbar_height.min((capture_rect.height() - 12.0).max(28.0))),
        );
        ui.scope_builder(egui::UiBuilder::new().max_rect(bar_rect), |ui| {
            ui.set_clip_rect(capture_rect.intersect(ui.clip_rect()));
            design::floating_island(ui)
                .shadow(egui::Shadow::NONE)
                .corner_radius(CornerRadius::same(14))
                .inner_margin(Margin::symmetric(8, 4))
                .show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 4.0;
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = Vec2::new(4.0, 4.0);
                        for (tool, key) in [
                            (BorderTool::Rect, "selection.tool.rect"),
                            (BorderTool::Arrow, "selection.tool.arrow"),
                            (BorderTool::Pen, "selection.tool.pen"),
                            (BorderTool::Highlighter, "selection.tool.highlighter"),
                        ] {
                            let selected = view.tool == tool;
                            if design::pill_filter(ui, &crate::i18n::t(key), selected, None)
                                .clicked()
                            {
                                view.tool = tool;
                                view.dirty = true;
                            }
                        }

                        let has_ops = !view.annotations.is_empty();
                        if ui
                            .add_enabled(
                                has_ops,
                                egui::Button::new(
                                    RichText::new(crate::i18n::t("selection.tool.undo"))
                                        .small()
                                        .color(if has_ops { palette.ink } else { palette.muted }),
                                )
                                .fill(palette.panel)
                                .stroke(Stroke::new(1.0, palette.line))
                                .corner_radius(CornerRadius::same(12)),
                            )
                            .clicked()
                        {
                            view.annotations.pop();
                            view.dirty = true;
                            annotations_changed = true;
                        }

                        if ui
                            .add_enabled(
                                has_ops,
                                egui::Button::new(
                                    RichText::new(crate::i18n::t("record.overlay.clear"))
                                        .small()
                                        .color(if has_ops {
                                            palette.danger
                                        } else {
                                            palette.muted
                                        }),
                                )
                                .fill(palette.panel)
                                .stroke(Stroke::new(1.0, palette.line))
                                .corner_radius(CornerRadius::same(12)),
                            )
                            .clicked()
                        {
                            view.annotations.clear();
                            view.dirty = true;
                            annotations_changed = true;
                        }

                        if ui
                            .add(
                                egui::Button::new(
                                    RichText::new(crate::i18n::t("record.bar.draw_done"))
                                        .small()
                                        .strong()
                                        .color(palette.on_accent),
                                )
                                .fill(palette.accent)
                                .stroke(Stroke::NONE)
                                .corner_radius(CornerRadius::same(12)),
                            )
                            .clicked()
                        {
                            let annotations = view.annotations.clone();
                            view.set_interactive(false);
                            commands.push(RecordCommand::SetAnnotations(annotations));
                            commands.push(RecordCommand::Annotate(false));
                        }
                    });

                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 5.0;
                        for hex in BORDER_COLORS {
                            let swatch = annotation_ui::color(hex);
                            let selected = view.color.eq_ignore_ascii_case(hex);
                            let (swatch_rect, resp) =
                                ui.allocate_exact_size(Vec2::splat(18.0), Sense::click());
                            if selected {
                                ui.painter().circle_stroke(
                                    swatch_rect.center(),
                                    8.5,
                                    Stroke::new(1.5, palette.accent),
                                );
                            }
                            ui.painter().circle_filled(swatch_rect.center(), 6.0, swatch);
                            ui.painter().circle_stroke(
                                swatch_rect.center(),
                                6.0,
                                Stroke::new(1.0, palette.line_strong),
                            );
                            if resp.clicked() {
                                view.color = hex.to_owned();
                                view.dirty = true;
                            }
                        }
                        ui.separator();
                        for width in BORDER_STROKE_WIDTHS {
                            let selected = (view.stroke_width - width).abs() < 0.25;
                            let label = format!("{}px", width as u32);
                            if design::pill_filter(ui, &label, selected, None).clicked() {
                                view.stroke_width = width;
                                view.dirty = true;
                            }
                        }
                    });
                });
        });

        let hint_height = crate::record::native_chrome::HINT_HEIGHT_LOGICAL as f32;
        let annotation_rect = Rect::from_min_max(
            Pos2::new(capture_rect.min.x, (bar_rect.max.y + 4.0).min(capture_rect.max.y)),
            Pos2::new(
                capture_rect.max.x,
                (capture_rect.max.y - hint_height - 4.0).max(bar_rect.max.y + 4.0),
            ),
        );
        let response = ui.allocate_rect(annotation_rect, Sense::drag());
        ui.ctx().set_cursor_icon(CursorIcon::Crosshair);
        if let Some(pointer) = response.interact_pointer_pos() {
            if response.drag_started() {
                view.draft = Some(match view.tool {
                    BorderTool::Rect | BorderTool::Arrow => Draft::TwoPoint {
                        start: pointer,
                        current: pointer,
                    },
                    BorderTool::Pen | BorderTool::Highlighter => Draft::Freehand {
                        points: vec![pointer],
                    },
                });
            }
            if let Some(draft) = view.draft.as_mut() {
                match draft {
                    Draft::TwoPoint { current, .. } => {
                        *current = pointer;
                    }
                    Draft::Freehand { points } => {
                        if points
                            .last()
                            .is_none_or(|last| last.distance(pointer) >= 2.0)
                        {
                            points.push(pointer);
                        }
                    }
                }
                view.dirty = true;
            }
        }
        if response.drag_stopped() {
            if let Some(draft) = view.draft.take() {
                if let Some(annotation) = draft_annotation(view, &draft, capture_rect.min, scale) {
                    view.annotations.push(annotation);
                    view.dirty = true;
                    annotations_changed = true;
                }
            }
        }

        paint_bottom_pill(
            ui.painter(),
            capture_rect,
            palette,
            crate::i18n::t("record.overlay.hint"),
            hint_height,
        );
    }
    if let Some(interval) = repaint_interval(view) {
        ui.ctx().request_repaint_after(interval);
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

/// 录制边框窗口的重绘周期（R9）：
/// - `Paused` / `Ready` / `Finished` / `Failed` 非交互态返回 `None`，彻底停止 250ms 空转；
/// - `Countdown` 返回 50ms，交互标注态返回 100ms，活跃 `Recording` 返回 250ms。
pub(crate) fn repaint_interval(view: &BorderView) -> Option<std::time::Duration> {
    if view.interactive {
        return Some(std::time::Duration::from_millis(100));
    }
    match view.phase {
        Some(RecordingPhase::Countdown) => Some(std::time::Duration::from_millis(50)),
        Some(RecordingPhase::Recording) => Some(std::time::Duration::from_millis(250)),
        _ => None,
    }
}

/// 沿捕获区外缘绘制 3px 边框：优先填满外扩留白区（零像素侵入捕获区）；
/// 若某边贴齐显示器边缘无外扩留白，在受防录屏保护或未开录阶段（Ready/Countdown）
/// 沿该边内缘补画清晰边框提示。
fn paint_outward_border(
    painter: &egui::Painter,
    overlay_rect: Rect,
    capture_rect: Rect,
    color: Color32,
    allow_edge_fallback: bool,
) {
    let t = BORDER_THICKNESS;
    // 左边
    let left_strip = if capture_rect.min.x > overlay_rect.min.x + 0.5 {
        Some(Rect::from_min_max(
            overlay_rect.left_top(),
            Pos2::new(capture_rect.min.x, overlay_rect.max.y),
        ))
    } else if allow_edge_fallback {
        Some(Rect::from_min_max(
            overlay_rect.left_top(),
            Pos2::new((overlay_rect.min.x + t).min(overlay_rect.max.x), overlay_rect.max.y),
        ))
    } else {
        None
    };
    // 右边
    let right_strip = if overlay_rect.max.x > capture_rect.max.x + 0.5 {
        Some(Rect::from_min_max(
            Pos2::new(capture_rect.max.x, overlay_rect.min.y),
            overlay_rect.right_bottom(),
        ))
    } else if allow_edge_fallback {
        Some(Rect::from_min_max(
            Pos2::new((overlay_rect.max.x - t).max(overlay_rect.min.x), overlay_rect.min.y),
            overlay_rect.right_bottom(),
        ))
    } else {
        None
    };
    // 上边
    let top_strip = if capture_rect.min.y > overlay_rect.min.y + 0.5 {
        Some(Rect::from_min_max(
            overlay_rect.left_top(),
            Pos2::new(overlay_rect.max.x, capture_rect.min.y),
        ))
    } else if allow_edge_fallback {
        Some(Rect::from_min_max(
            overlay_rect.left_top(),
            Pos2::new(overlay_rect.max.x, (overlay_rect.min.y + t).min(overlay_rect.max.y)),
        ))
    } else {
        None
    };
    // 下边
    let bottom_strip = if overlay_rect.max.y > capture_rect.max.y + 0.5 {
        Some(Rect::from_min_max(
            Pos2::new(overlay_rect.min.x, capture_rect.max.y),
            overlay_rect.right_bottom(),
        ))
    } else if allow_edge_fallback {
        Some(Rect::from_min_max(
            Pos2::new(overlay_rect.min.x, (overlay_rect.max.y - t).max(overlay_rect.min.y)),
            overlay_rect.right_bottom(),
        ))
    } else {
        None
    };

    for strip in [left_strip, right_strip, top_strip, bottom_strip]
        .into_iter()
        .flatten()
    {
        painter.rect_filled(strip, 0.0, color);
    }
    if allow_edge_fallback
        || capture_rect.min.x > overlay_rect.min.x + 0.5
        || capture_rect.min.y > overlay_rect.min.y + 0.5
    {
        painter.rect_stroke(
            overlay_rect,
            0.0,
            Stroke::new(1.0, Color32::from_black_alpha(96)),
            StrokeKind::Inside,
        );
    }
}

/// 就绪态绘制四角与四边中点拖拽手柄、尺寸读数与简短操作提示。
fn paint_ready_handles(
    painter: &egui::Painter,
    capture_rect: Rect,
    palette: Palette,
    region: &HudRegion,
) {
    let corners = [
        capture_rect.left_top(),
        capture_rect.right_top(),
        capture_rect.left_bottom(),
        capture_rect.right_bottom(),
    ];
    let mids = [
        Pos2::new(capture_rect.center().x, capture_rect.top()),
        Pos2::new(capture_rect.center().x, capture_rect.bottom()),
        Pos2::new(capture_rect.left(), capture_rect.center().y),
        Pos2::new(capture_rect.right(), capture_rect.center().y),
    ];
    for pt in corners {
        let clamped = Pos2::new(
            pt.x.clamp(capture_rect.left() + 5.0, (capture_rect.right() - 5.0).max(capture_rect.left())),
            pt.y.clamp(capture_rect.top() + 5.0, (capture_rect.bottom() - 5.0).max(capture_rect.top())),
        );
        painter.circle(
            clamped,
            5.0,
            Color32::WHITE,
            Stroke::new(1.75, palette.accent),
        );
    }
    for pt in mids {
        let clamped = Pos2::new(
            pt.x.clamp(capture_rect.left() + 4.0, (capture_rect.right() - 4.0).max(capture_rect.left())),
            pt.y.clamp(capture_rect.top() + 4.0, (capture_rect.bottom() - 4.0).max(capture_rect.top())),
        );
        painter.circle(
            clamped,
            3.5,
            Color32::WHITE,
            Stroke::new(1.5, palette.accent),
        );
    }

    // 尺寸胶囊 + 就绪提示（仅当区域有足够空间时显示）。
    if capture_rect.width() >= 140.0 && capture_rect.height() >= 72.0 {
        let badge = format!("{} × {}", region.width, region.height);
        let galley =
            painter.layout_no_wrap(badge, FontId::monospace(12.0), Color32::WHITE);
        let pill = Rect::from_min_size(
            Pos2::new(capture_rect.left() + 10.0, capture_rect.top() + 10.0),
            galley.size() + Vec2::new(12.0, 6.0),
        );
        painter.rect_filled(pill, CornerRadius::same(8), Color32::from_black_alpha(170));
        painter.galley(pill.min + Vec2::new(6.0, 3.0), galley, Color32::WHITE);

        paint_bottom_pill(
            painter,
            capture_rect,
            palette,
            crate::i18n::t("record.overlay.ready_hint"),
            28.0,
        );
    }
}

/// 倒计时态绘制居中 3-2-1 环形数字与取消提示（受防捕获保护且开录前即隐藏）。
fn paint_countdown_overlay(
    painter: &egui::Painter,
    capture_rect: Rect,
    palette: Palette,
    countdown_ms: u64,
) {
    let seconds = countdown_seconds(countdown_ms);
    let min_side = capture_rect.width().min(capture_rect.height());
    let radius = (min_side * 0.24).clamp(24.0, 52.0);
    let center = capture_rect.center();

    // 深色半透明底圆 + 强调色外环。
    painter.circle_filled(center, radius, Color32::from_black_alpha(186));
    painter.circle_stroke(
        center,
        radius,
        Stroke::new(3.0, palette.accent.gamma_multiply(0.35)),
    );

    // 环形秒进度弧（每 1000ms 顺时针扫过一圈）。
    let frac = ((countdown_ms % 1000) as f32 / 1000.0).clamp(0.0, 1.0);
    let frac = if frac <= 0.01 && countdown_ms > 0 {
        1.0
    } else {
        frac
    };
    let steps = 36usize;
    let arc_points: Vec<Pos2> = (0..=steps)
        .map(|i| {
            let t = i as f32 / steps as f32;
            let angle = -std::f32::consts::FRAC_PI_2 + std::f32::consts::TAU * frac * t;
            Pos2::new(
                center.x + radius * angle.cos(),
                center.y + radius * angle.sin(),
            )
        })
        .collect();
    if arc_points.len() >= 2 {
        painter.add(egui::Shape::line(
            arc_points,
            Stroke::new(3.5, palette.accent),
        ));
    }

    let font_size = (radius * 0.92).clamp(20.0, 48.0);
    painter.text(
        center,
        Align2::CENTER_CENTER,
        seconds.to_string(),
        FontId::proportional(font_size),
        Color32::WHITE,
    );

    if capture_rect.height() >= radius * 2.0 + 46.0 && capture_rect.width() >= 120.0 {
        let cancel_text = crate::i18n::t("record.overlay.countdown_cancel");
        let galley = painter.layout_no_wrap(cancel_text, FontId::proportional(12.0), Color32::WHITE);
        let pill_center = Pos2::new(center.x, (center.y + radius + 18.0).min(capture_rect.bottom() - 16.0));
        let pill = Rect::from_center_size(pill_center, galley.size() + Vec2::new(16.0, 8.0));
        painter.rect_filled(pill, CornerRadius::same(10), Color32::from_black_alpha(168));
        painter.galley(pill.center() - galley.size() * 0.5, galley, Color32::WHITE);
    }
}

fn paint_bottom_pill(
    painter: &egui::Painter,
    capture_rect: Rect,
    palette: Palette,
    text: String,
    band_height: f32,
) {
    let max_hint_w = (capture_rect.width() - 16.0).max(24.0);
    let mut job = egui::text::LayoutJob::simple_singleline(
        text,
        FontId::proportional(12.0),
        palette.ink,
    );
    job.wrap = egui::text::TextWrapping::truncate_at_width((max_hint_w - 20.0).max(16.0));
    let galley = painter.layout_job(job);
    let pill_size = Vec2::new(
        (galley.size().x + 20.0).min(max_hint_w),
        (galley.size().y + 8.0).min((band_height - 4.0).max(20.0)),
    );
    let pill_center = Pos2::new(
        capture_rect.center().x,
        capture_rect.max.y - band_height * 0.5 - 2.0,
    );
    let pill_rect = Rect::from_center_size(pill_center, pill_size);
    painter.rect(
        pill_rect,
        CornerRadius::same(12),
        palette.elevated.gamma_multiply(0.92),
        Stroke::new(1.0, palette.line_strong),
        StrokeKind::Inside,
    );
    let text_clip = pill_rect.shrink2(Vec2::new(6.0, 1.0));
    painter.with_clip_rect(text_clip).galley(
        pill_rect.center() - galley.size() * 0.5,
        galley,
        palette.ink,
    );
}

fn draft_annotation(
    view: &BorderView,
    draft: &Draft,
    origin: Pos2,
    scale: f64,
) -> Option<Annotation> {
    let to_physical = |position: Pos2| {
        let local = position - origin;
        Point {
            x: f64::from(local.x) * scale,
            y: f64::from(local.y) * scale,
        }
    };
    let color = view.color.clone();
    let sw = Some(view.stroke_width);
    match (view.tool, draft) {
        (BorderTool::Rect, Draft::TwoPoint { start, current }) => {
            let a = *start - origin;
            let b = *current - origin;
            if (b - a).length() < 2.0 {
                return None;
            }
            Some(Annotation::Rect {
                x: f64::from(a.x.min(b.x)) * scale,
                y: f64::from(a.y.min(b.y)) * scale,
                width: f64::from((a.x - b.x).abs()) * scale,
                height: f64::from((a.y - b.y).abs()) * scale,
                color,
                stroke_width: sw,
                filled: false,
                dashed: false,
                corner_radius: 0.0,
            })
        }
        (BorderTool::Arrow, Draft::TwoPoint { start, current }) => {
            if (*current - *start).length() < 2.0 {
                return None;
            }
            Some(Annotation::Arrow {
                from: to_physical(*start),
                to: to_physical(*current),
                color,
                stroke_width: sw,
                bidirectional: false,
                curve_offset: None,
            })
        }
        (BorderTool::Pen, Draft::Freehand { points }) => {
            if points.len() < 2 {
                return None;
            }
            Some(Annotation::Pen {
                points: points.iter().copied().map(to_physical).collect(),
                color,
                stroke_width: sw,
            })
        }
        (BorderTool::Highlighter, Draft::Freehand { points }) => {
            if points.len() < 2 {
                return None;
            }
            Some(Annotation::Highlighter {
                points: points.iter().copied().map(to_physical).collect(),
                color,
                stroke_width: Some((view.stroke_width * 4.0).clamp(10.0, 24.0)),
            })
        }
        _ => None,
    }
}
