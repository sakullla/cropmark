//! 标注实时绘制与工具条（R4）。
//!
//! 画布用 egui `Painter` 即时呈现图元，坐标从帧物理像素映射到屏幕；导出仍
//! 走 `crate::annotate::rasterize`，所以画布只负责“所见”，一致性由同一份
//! 图元列表保证。马赛克/模糊/聚光灯/放大镜/擦除在画布上是近似呈现（导出
//! 才做真实像素运算），贴纸在画布上用字形占位。

use egui::{
    Align2, Color32, CornerRadius, FontId, Painter, Pos2, Rect, Response, RichText, Sense, Stroke,
    StrokeKind, Ui, Vec2,
};

use crate::annotate::Annotation;
use crate::ui::design::{self, BadgeTone};
use crate::ui::theme::Palette;

use super::editor::{bounds_of, AnnotationEditor, STICKER_SIZES};
use super::registry::{self, ToolId, ToolMode};

/// 帧坐标 → 屏幕坐标。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FrameView {
    pub origin: Pos2,
    pub scale: f32,
}

impl FrameView {
    pub fn to_screen(&self, x: f64, y: f64) -> Pos2 {
        Pos2::new(
            self.origin.x + x as f32 * self.scale,
            self.origin.y + y as f32 * self.scale,
        )
    }

    pub fn to_frame(&self, pos: Pos2) -> (f64, f64) {
        let scale = f64::from(self.scale.max(f32::EPSILON));
        (
            f64::from(pos.x - self.origin.x) / scale,
            f64::from(pos.y - self.origin.y) / scale,
        )
    }

    pub fn rect(&self, x: f64, y: f64, width: f64, height: f64) -> Rect {
        Rect::from_min_max(self.to_screen(x, y), self.to_screen(x + width, y + height))
    }
}

pub fn color(hex: &str) -> Color32 {
    match crate::annotate::parse_hex_color(hex) {
        Some([r, g, b, a]) => Color32::from_rgba_unmultiplied(r, g, b, a),
        None => Color32::from_rgb(0xe1, 0x1d, 0x48),
    }
}

fn faint(color: Color32, alpha: u8) -> Color32 {
    Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), alpha)
}

fn stroke_width(value: Option<f64>, scale: f32) -> f32 {
    let logical = value.unwrap_or(3.0).clamp(1.0, 20.0) as f32;
    (logical * scale).clamp(1.5, 24.0)
}

/// 画一份图元列表（含进行中的草稿与选中框）。
pub fn paint_annotations(
    painter: &Painter,
    view: FrameView,
    ops: &[Annotation],
    draft: Option<&Annotation>,
    selection: Option<(usize, Color32)>,
    scale: f32,
) {
    for op in ops {
        paint_annotation(painter, view, op, scale, false);
    }
    if let Some(draft) = draft {
        paint_annotation(painter, view, draft, scale, true);
    }
    if let Some((index, color)) = selection {
        if let Some(op) = ops.get(index) {
            paint_selection_box(painter, view, op, color);
        }
    }
}

/// 选中框：虚线包围盒 + 四角微圆点手柄（帧坐标经 `FrameView` 映射）。
fn paint_selection_box(painter: &Painter, view: FrameView, op: &Annotation, color: Color32) {
    let Some((x, y, width, height)) = bounds_of(op) else {
        return;
    };
    let rect = view.rect(x, y, width, height).expand(4.0);
    let stroke = Stroke::new(1.25, color);
    let edges = [
        (rect.left_top(), rect.right_top()),
        (rect.right_top(), rect.right_bottom()),
        (rect.right_bottom(), rect.left_bottom()),
        (rect.left_bottom(), rect.left_top()),
    ];
    for (from, to) in edges {
        painter.extend(egui::Shape::dashed_line(&[from, to], stroke, 5.0, 3.5));
    }
    for corner in [
        rect.left_top(),
        rect.right_top(),
        rect.right_bottom(),
        rect.left_bottom(),
    ] {
        painter.circle(corner, 3.0, Color32::WHITE, Stroke::new(1.25, color));
    }
}

/// 单个图元的屏幕呈现。`preview` 为进行中草稿（略透明）。
pub fn paint_annotation(
    painter: &Painter,
    view: FrameView,
    op: &Annotation,
    scale: f32,
    preview: bool,
) {
    let alpha = if preview { 190 } else { 255 };
    match op {
        Annotation::Arrow {
            from,
            to,
            color: hex,
            stroke_width: width,
        } => {
            let from = view.to_screen(from.x, from.y);
            let to = view.to_screen(to.x, to.y);
            let color = faint(color(hex), alpha);
            let width = stroke_width(*width, scale);
            let vector = to - from;
            let length = vector.length();
            if length < 1.5 {
                return;
            }
            let direction = vector / length;
            let normal = Vec2::new(-direction.y, direction.x);
            // 与 `annotate::raster::draw_arrow` 保持同一实心三角箭头比例，实现所见即所得。
            let head = (14.0 * (width / 3.0)).clamp(10.0, 28.0);
            let base = to - direction * head;
            let shaft_end = base + direction * (width * 0.5);
            if length > head * 0.7 {
                painter.line_segment([from, shaft_end], Stroke::new(width, color));
            }
            let spread = head * 0.42;
            painter.add(egui::Shape::convex_polygon(
                vec![
                    to,
                    base + normal * spread,
                    base - normal * spread,
                ],
                color,
                Stroke::NONE,
            ));
        }
        Annotation::Line {
            from,
            to,
            color: hex,
            stroke_width: width,
        } => {
            painter.line_segment(
                [view.to_screen(from.x, from.y), view.to_screen(to.x, to.y)],
                Stroke::new(stroke_width(*width, scale), faint(color(hex), alpha)),
            );
        }
        Annotation::Rect {
            x,
            y,
            width,
            height,
            color: hex,
            stroke_width: sw,
        } => {
            let rect = view.rect(*x, *y, *width, *height);
            painter.rect_stroke(
                rect,
                0.0,
                Stroke::new(stroke_width(*sw, scale), faint(color(hex), alpha)),
                StrokeKind::Middle,
            );
        }
        Annotation::Ellipse {
            x,
            y,
            width,
            height,
            color: hex,
            stroke_width: sw,
        } => {
            let samples = 48;
            let points: Vec<Pos2> = (0..=samples)
                .map(|index| {
                    let angle = std::f64::consts::TAU * f64::from(index) / f64::from(samples);
                    view.to_screen(
                        x + width / 2.0 + width / 2.0 * angle.cos(),
                        y + height / 2.0 + height / 2.0 * angle.sin(),
                    )
                })
                .collect();
            painter.add(egui::Shape::line(
                points,
                Stroke::new(stroke_width(*sw, scale), faint(color(hex), alpha)),
            ));
        }
        Annotation::Mosaic {
            x,
            y,
            width,
            height,
            block,
        } => {
            let rect = view.rect(*x, *y, *width, *height);
            painter.rect_filled(
                rect,
                0.0,
                Color32::from_rgba_unmultiplied(90, 96, 112, if preview { 110 } else { 170 }),
            );
            let step = ((*block).clamp(2, 48) as f32 * scale).max(4.0);
            let stroke = Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, 34));
            let mut x = rect.left();
            while x < rect.right() {
                painter.line_segment(
                    [Pos2::new(x, rect.top()), Pos2::new(x, rect.bottom())],
                    stroke,
                );
                x += step;
            }
            let mut y = rect.top();
            while y < rect.bottom() {
                painter.line_segment(
                    [Pos2::new(rect.left(), y), Pos2::new(rect.right(), y)],
                    stroke,
                );
                y += step;
            }
        }
        Annotation::Blur {
            x,
            y,
            width,
            height,
            ..
        } => {
            let rect = view.rect(*x, *y, *width, *height);
            painter.rect_filled(
                rect,
                2.0,
                Color32::from_rgba_unmultiplied(190, 198, 214, if preview { 80 } else { 120 }),
            );
            painter.rect_stroke(
                rect,
                2.0,
                Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, 60)),
                StrokeKind::Inside,
            );
        }
        Annotation::Spotlight {
            x,
            y,
            width,
            height,
            dim,
        } => {
            let focus = view.rect(*x, *y, *width, *height);
            let clip = painter.clip_rect();
            let dim = Color32::from_rgba_unmultiplied(
                2,
                6,
                23,
                (dim.clamp(0.0, 1.0) * 255.0 * if preview { 0.6 } else { 1.0 }) as u8,
            );
            painter.rect_filled(
                Rect::from_min_max(
                    egui::pos2(clip.left(), clip.top()),
                    egui::pos2(clip.right(), focus.top()),
                ),
                0.0,
                dim,
            );
            painter.rect_filled(
                Rect::from_min_max(
                    egui::pos2(clip.left(), focus.bottom()),
                    egui::pos2(clip.right(), clip.bottom()),
                ),
                0.0,
                dim,
            );
            painter.rect_filled(
                Rect::from_min_max(
                    egui::pos2(clip.left(), focus.top()),
                    egui::pos2(focus.left(), focus.bottom()),
                ),
                0.0,
                dim,
            );
            painter.rect_filled(
                Rect::from_min_max(
                    egui::pos2(focus.right(), focus.top()),
                    egui::pos2(clip.right(), focus.bottom()),
                ),
                0.0,
                dim,
            );
            painter.rect_stroke(
                focus,
                0.0,
                Stroke::new(1.5, Color32::from_rgba_unmultiplied(255, 255, 255, 130)),
                StrokeKind::Inside,
            );
        }
        Annotation::Magnifier {
            x,
            y,
            width,
            height,
            zoom,
            color: hex,
        } => {
            let rect = view.rect(*x, *y, *width, *height);
            painter.rect_filled(
                rect,
                4.0,
                Color32::from_rgba_unmultiplied(12, 20, 36, if preview { 90 } else { 150 }),
            );
            painter.rect_stroke(
                rect,
                4.0,
                Stroke::new(2.0, faint(color(hex), alpha)),
                StrokeKind::Inside,
            );
            painter.text(
                rect.left_top() + Vec2::splat(4.0),
                Align2::LEFT_TOP,
                format!("×{zoom:.1}"),
                FontId::proportional(12.0),
                Color32::from_gray(235),
            );
        }
        Annotation::Bubble {
            x,
            y,
            width,
            height,
            text,
            size,
            color: hex,
        } => {
            let rect = view.rect(*x, *y, *width, *height);
            let tint = color(hex);
            painter.rect_filled(rect, 8.0, faint(tint, 40));
            painter.rect_stroke(
                rect,
                8.0,
                Stroke::new(2.0, faint(tint, alpha)),
                StrokeKind::Inside,
            );
            if !text.trim().is_empty() {
                let galley = painter.layout(
                    text.clone(),
                    FontId::proportional((*size as f32 * scale).clamp(9.0, 96.0)),
                    faint(tint, alpha),
                    (rect.width() - 12.0).max(10.0),
                );
                painter.galley(rect.left_top() + Vec2::new(6.0, 5.0), galley, tint);
            }
        }
        Annotation::Sticker {
            x,
            y,
            width,
            height,
            sticker,
        } => {
            let rect = view.rect(*x, *y, *width, *height);
            let size = (rect.width().min(rect.height()) * 0.9).max(10.0);
            painter.text(
                rect.center(),
                Align2::CENTER_CENTER,
                registry::sticker_glyph(sticker),
                FontId::proportional(size),
                Color32::from_rgb(0xf5, 0x9e, 0x0b),
            );
        }
        Annotation::Erase {
            x,
            y,
            width,
            height,
            color: fill,
        } => {
            let rect = view.rect(*x, *y, *width, *height);
            let tint = fill
                .as_deref()
                .map(color)
                .unwrap_or(Color32::from_rgb(120, 128, 140));
            painter.rect_filled(rect, 0.0, faint(tint, if preview { 110 } else { 160 }));
            painter.rect_stroke(
                rect,
                0.0,
                Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, 90)),
                StrokeKind::Inside,
            );
        }
        Annotation::Text {
            x,
            y,
            text,
            size,
            color: hex,
        } => {
            let tint = faint(color(hex), alpha);
            let font = FontId::proportional((*size as f32 * scale).clamp(8.0, 128.0));
            let mut position = view.to_screen(*x, *y);
            for line in text.split('\n') {
                let galley = painter.layout_no_wrap(line.to_owned(), font.clone(), tint);
                let height = galley.size().y;
                painter.galley(position, galley, tint);
                position.y += height;
            }
        }
        Annotation::Number {
            x,
            y,
            value,
            size,
            color: hex,
        } => {
            let center = view.to_screen(*x, *y);
            let radius = (*size as f32 * scale * 0.5).clamp(7.0, 64.0);
            let tint = faint(color(hex), alpha);
            let fg = if color(hex) == Color32::WHITE {
                Color32::from_rgb(0x11, 0x18, 0x27)
            } else {
                Color32::WHITE
            };
            painter.circle_filled(
                center + Vec2::new(0.0, 1.5),
                radius + 0.5,
                Color32::from_black_alpha(if preview { 36 } else { 64 }),
            );
            painter.circle_filled(center, radius, tint);
            painter.circle_stroke(
                center,
                radius,
                Stroke::new(1.5, faint(fg, if preview { 140 } else { 220 })),
            );
            painter.text(
                center,
                Align2::CENTER_CENTER,
                value.to_string(),
                FontId::proportional((radius * 1.1).max(8.0)),
                fg,
            );
        }
        Annotation::Highlighter {
            points,
            color: hex,
            stroke_width: width,
        } => {
            let points: Vec<Pos2> = points
                .iter()
                .map(|point| view.to_screen(point.x, point.y))
                .collect();
            if points.len() >= 2 {
                let tint = faint(
                    color(hex),
                    (crate::annotate::HIGHLIGHTER_ALPHA * 255.0) as u8,
                );
                painter.add(egui::Shape::line(
                    points,
                    Stroke::new(stroke_width(*width, scale) * 2.4, tint),
                ));
            }
        }
        Annotation::Pen {
            points,
            color: hex,
            stroke_width: width,
        } => {
            let points: Vec<Pos2> = points
                .iter()
                .map(|point| view.to_screen(point.x, point.y))
                .collect();
            if points.len() >= 2 {
                painter.add(egui::Shape::line(
                    points,
                    Stroke::new(stroke_width(*width, scale), faint(color(hex), alpha)),
                ));
            }
        }
    }
}

fn island_tool_button(
    ui: &mut Ui,
    icon: &str,
    label: &str,
    tip: &str,
    selected: bool,
    compact: bool,
) -> Response {
    let size = if compact {
        Vec2::new(30.0, 28.0)
    } else {
        Vec2::new(34.0, 32.0)
    };
    let icon_size = if compact { 16.0 } else { 18.0 };
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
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
        .animate_bool(response.id.with("tool-hover"), response.hovered());
    let fill = if selected {
        palette.accent_soft
    } else if hover_t > 0.0 {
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
        .rect(rect, CornerRadius::same(9), fill, stroke, StrokeKind::Inside);
    let tint = if !ui.is_enabled() {
        palette.muted.gamma_multiply(0.55)
    } else if selected {
        palette.accent
    } else if response.hovered() {
        palette.ink
    } else {
        palette.muted
    };
    design::paint(ui, icon, rect.center(), Vec2::splat(icon_size), tint);
    response
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text(tip)
}

fn color_swatch(
    ui: &mut Ui,
    preset: &str,
    selected: bool,
    aria_prefix: &str,
) -> Response {
    let tint = color(preset);
    let palette = Palette::from_ui(ui);
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(22.0), Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::selected(
            egui::accesskit::Role::RadioButton,
            ui.is_enabled(),
            selected,
            format!("{aria_prefix} {preset}"),
        )
    });
    let painter = ui.painter();
    let display_tint = if ui.is_enabled() {
        tint
    } else {
        tint.gamma_multiply(0.45)
    };
    painter.circle_filled(rect.center(), 7.5, display_tint);
    let very_light = u16::from(tint.r()) + u16::from(tint.g()) + u16::from(tint.b()) >= 690;
    let border_stroke = if very_light && !palette.is_dark {
        Stroke::new(1.15, palette.line_strong)
    } else {
        Stroke::new(0.75, palette.line_strong.gamma_multiply(0.6))
    };
    painter.circle_stroke(rect.center(), 7.5, border_stroke);
    if selected || response.hovered() || response.has_focus() {
        let ring = if response.has_focus() {
            palette.accent
        } else if selected {
            palette.ink
        } else {
            palette.muted
        };
        painter.circle_stroke(rect.center(), 10.0, Stroke::new(1.5, ring));
    }
    response
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text(aria_prefix.to_owned())
}

fn capsule_divider(ui: &mut Ui) {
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

/// 绘制底部悬浮标注工具岛内的水平工具组（主工具直达 + 次级工具收进「更多」弹层），
/// 返回是否有工具切换。
/// `canvas_rect` 用于将「更多工具」弹层约束在画布范围内；`island_top` 为工具岛外框顶边。
pub fn annotation_toolbar_ui(
    ui: &mut Ui,
    editor: &mut AnnotationEditor,
    canvas_rect: Rect,
    island_top: Option<f32>,
    compact: bool,
) -> bool {
    let mut changed = false;
    let primary: Vec<ToolId> = registry::primary_tools()
        .filter(|tool| editor.enabled.contains(tool))
        .collect();
    let secondary: Vec<ToolId> = registry::more_tools()
        .filter(|tool| editor.enabled.contains(tool))
        .collect();

    let mut more_rect: Option<Rect> = None;
    let mut render_tools = |ui: &mut Ui| {
        ui.spacing_mut().item_spacing = if compact {
            Vec2::new(2.0, 3.0)
        } else {
            Vec2::new(3.0, 3.0)
        };
        for tool in &primary {
            let selected = editor.tool == *tool;
            let response = island_tool_button(
                ui,
                tool.id(),
                &tool.label(),
                &tool.title(),
                selected,
                compact,
            );
            if response.clicked() {
                editor.select_tool(*tool);
                changed = true;
            }
        }
        if !secondary.is_empty() {
            let active_secondary = secondary.iter().copied().find(|tool| editor.tool == *tool);
            if let Some(tool) = active_secondary {
                let response = island_tool_button(
                    ui,
                    tool.id(),
                    &tool.label(),
                    &tool.title(),
                    true,
                    compact,
                );
                if response.clicked() {
                    editor.more_open = !editor.more_open;
                    editor.mark_dirty();
                }
            }
            let more_label = crate::i18n::t("preview.tool.more");
            let more_tip = crate::i18n::t("preview.tool.more_title");
            let more = island_tool_button(
                ui,
                "more",
                &more_label,
                &more_tip,
                editor.more_open || active_secondary.is_some(),
                compact,
            );
            more_rect = Some(more.rect);
            if more.clicked() {
                editor.more_open = !editor.more_open;
                editor.mark_dirty();
            }
        } else {
            editor.more_open = false;
        }
    };
    let tools_rect = if compact {
        ui.horizontal_wrapped(|ui| render_tools(ui)).response.rect
    } else {
        ui.horizontal(|ui| render_tools(ui)).response.rect
    };

    if editor.more_open && !secondary.is_empty() {
        if let Some(anchor) = more_rect {
            let bounds = if canvas_rect.width() > 32.0 && canvas_rect.height() > 32.0 {
                canvas_rect.shrink(8.0)
            } else {
                ui.ctx().content_rect().shrink(8.0)
            };
            let estimated_top = tools_rect.top() - if compact { 6.0 } else { 7.0 };
            let popover_bottom = island_top
                .map(|top| top.min(estimated_top))
                .unwrap_or(estimated_top)
                - 8.0;
            let max_w = (bounds.width() - 18.0).clamp(112.0, 240.0);
            egui::Area::new(egui::Id::unique("preview-more-tools-popover"))
                .pivot(Align2::CENTER_BOTTOM)
                .fixed_pos(Pos2::new(anchor.center().x, popover_bottom))
                .constrain_to(bounds)
                .order(egui::Order::Foreground)
                .show(ui.ctx(), |ui| {
                    design::floating_island(ui)
                        .inner_margin(egui::Margin::symmetric(8, 8))
                        .show(ui, |ui| {
                            ui.set_max_width(max_w);
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing = Vec2::new(4.0, 4.0);
                                for tool in &secondary {
                                    let selected = editor.tool == *tool;
                                    let response = island_tool_button(
                                        ui,
                                        tool.id(),
                                        &tool.label(),
                                        &tool.title(),
                                        selected,
                                        compact,
                                    );
                                    if response.clicked() {
                                        editor.select_tool(*tool);
                                        editor.more_open = false;
                                        changed = true;
                                    }
                                }
                            });
                        });
                });
        }
    }

    changed
}

/// 按需浮现的上下文样式胶囊内容：
/// - 选中画布已有图元时，就地修改该图元的颜色/线宽/字号/参数并推入单步撤销；
/// - 未选中图元时，修改当前标注工具的模式与默认样式。
pub fn style_panel_ui(ui: &mut Ui, editor: &mut AnnotationEditor) -> bool {
    if let Some(selected) = editor.selected_annotation().cloned() {
        return selected_style_panel_ui(ui, editor, &selected);
    }
    tool_style_panel_ui(ui, editor)
}

fn selected_style_panel_ui(
    ui: &mut Ui,
    editor: &mut AnnotationEditor,
    selected: &Annotation,
) -> bool {
    let mut changed = false;
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = Vec2::new(5.0, 4.0);
        design::status_badge(
            ui,
            &crate::i18n::t("preview.style.selected_hint"),
            BadgeTone::Accent,
        );

        // 颜色就地修改
        if let Some(current_color) = annotation_color(selected) {
            capsule_divider(ui);
            let color_prefix = crate::i18n::t("preview.style.color");
            for preset in registry::STYLE_COLORS {
                let active = current_color.eq_ignore_ascii_case(preset);
                if color_swatch(ui, preset, active, &color_prefix).clicked()
                    && editor.set_selected_color(preset)
                {
                    changed = true;
                }
            }
        }

        // 线宽就地修改
        if let Some(current_width) = annotation_stroke_width(selected) {
            capsule_divider(ui);
            let effective = current_width.unwrap_or(3.0);
            for width in registry::STYLE_WIDTHS {
                let active = (effective - width).abs() < f64::EPSILON;
                let label = width_label(width);
                if design::line_weight(ui, &label, active, width as f32).clicked()
                    && editor.set_selected_stroke_width(width)
                {
                    changed = true;
                }
            }
        }

        // 字号就地修改
        if let Some(current_size) = annotation_text_size(selected) {
            capsule_divider(ui);
            for size in registry::STYLE_TEXT_SIZES {
                let active = (current_size - size).abs() < f64::EPSILON;
                if design::choice(ui, &text_size_label(size), active, None).clicked()
                    && editor.set_selected_text_size(size)
                {
                    changed = true;
                }
            }
        }

        // 专属参数就地修改
        match selected {
            Annotation::Spotlight { dim, .. } => {
                capsule_divider(ui);
                let mut value = *dim;
                let response = ui.add(
                    egui::Slider::new(&mut value, 0.15..=0.9)
                        .text(crate::i18n::t("preview.style.dim")),
                );
                if editor.edit_selected_slider(
                    response.changed(),
                    response.dragged(),
                    response.drag_stopped(),
                    |op| {
                        if let Annotation::Spotlight { dim, .. } = op {
                            let next = value.clamp(0.05, 0.95);
                            if (*dim - next).abs() >= f64::EPSILON {
                                *dim = next;
                                return true;
                            }
                        }
                        false
                    },
                ) {
                    changed = true;
                }
            }
            Annotation::Magnifier { zoom, .. } => {
                capsule_divider(ui);
                let mut value = *zoom;
                let response = ui.add(
                    egui::Slider::new(
                        &mut value,
                        crate::annotate::MIN_MAGNIFIER_ZOOM..=crate::annotate::MAX_MAGNIFIER_ZOOM,
                    )
                    .text(crate::i18n::t("preview.style.zoom")),
                );
                if editor.edit_selected_slider(
                    response.changed(),
                    response.dragged(),
                    response.drag_stopped(),
                    |op| {
                        if let Annotation::Magnifier { zoom, .. } = op {
                            let next = value.clamp(
                                crate::annotate::MIN_MAGNIFIER_ZOOM,
                                crate::annotate::MAX_MAGNIFIER_ZOOM,
                            );
                            if (*zoom - next).abs() >= f64::EPSILON {
                                *zoom = next;
                                return true;
                            }
                        }
                        false
                    },
                ) {
                    changed = true;
                }
            }
            Annotation::Mosaic { block, .. } => {
                capsule_divider(ui);
                let mut value = *block;
                let response = ui.add(
                    egui::Slider::new(&mut value, 4..=36)
                        .text(crate::i18n::t("preview.tool.mosaic")),
                );
                if editor.edit_selected_slider(
                    response.changed(),
                    response.dragged(),
                    response.drag_stopped(),
                    |op| {
                        if let Annotation::Mosaic { block, .. } = op {
                            let next = value.clamp(2, 48);
                            if *block != next {
                                *block = next;
                                return true;
                            }
                        }
                        false
                    },
                ) {
                    changed = true;
                }
            }
            Annotation::Blur { sigma, .. } => {
                capsule_divider(ui);
                let mut value = *sigma;
                let response = ui.add(
                    egui::Slider::new(&mut value, 3.0..=48.0)
                        .text(crate::i18n::t("preview.tool.blur")),
                );
                if editor.edit_selected_slider(
                    response.changed(),
                    response.dragged(),
                    response.drag_stopped(),
                    |op| {
                        if let Annotation::Blur { sigma, .. } = op {
                            let next = value.clamp(
                                crate::annotate::MIN_BLUR_SIGMA,
                                crate::annotate::MAX_BLUR_SIGMA,
                            );
                            if (*sigma - next).abs() >= f64::EPSILON {
                                *sigma = next;
                                return true;
                            }
                        }
                        false
                    },
                ) {
                    changed = true;
                }
            }
            Annotation::Erase { color: fill, .. } => {
                capsule_divider(ui);
                let mut auto = fill.is_none();
                if ui
                    .checkbox(&mut auto, crate::i18n::t("preview.style.erase_auto"))
                    .on_hover_text(crate::i18n::t("preview.style.erase_auto_title"))
                    .changed()
                {
                    let next = if auto {
                        None
                    } else {
                        Some(editor.style.color.clone())
                    };
                    if editor.set_selected_erase_fill(next) {
                        changed = true;
                    }
                }
                if !auto {
                    let fill_prefix = crate::i18n::t("preview.style.erase_fill");
                    for preset in registry::STYLE_COLORS {
                        let active = fill
                            .as_deref()
                            .is_some_and(|current| current.eq_ignore_ascii_case(preset));
                        if color_swatch(ui, preset, active, &fill_prefix).clicked()
                            && editor.set_selected_erase_fill(Some(preset.to_owned()))
                        {
                            changed = true;
                        }
                    }
                }
            }
            Annotation::Sticker { sticker, .. } => {
                capsule_divider(ui);
                for id in registry::STICKERS {
                    let active = sticker == id;
                    if design::choice(ui, registry::sticker_glyph(id), active, None)
                        .on_hover_text(registry::sticker_label(id))
                        .clicked()
                        && editor.set_selected_sticker(id)
                    {
                        changed = true;
                    }
                }
            }
            _ => {}
        }
    });
    changed
}

fn tool_style_panel_ui(ui: &mut Ui, editor: &mut AnnotationEditor) -> bool {
    let mut changed = false;
    let tool = editor.tool;
    let mut has_prev = false;
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = Vec2::new(
            if ui.available_width() < 560.0 {
                4.0
            } else {
                5.0
            },
            4.0,
        );
        // 合并工具的模式切换。
        let modes: Vec<ToolMode> = tool.modes().iter().map(|entry| entry.mode).collect();
        if !modes.is_empty() {
            for mode in modes {
                let response = design::choice(ui, &mode_title(mode), editor.mode == mode, None);
                if response.clicked() {
                    editor.set_mode(mode);
                    changed = true;
                }
            }
            has_prev = true;
        }

        if tool_uses_color(tool) {
            if has_prev {
                capsule_divider(ui);
            }
            let color_prefix = crate::i18n::t("preview.style.color");
            for preset in registry::STYLE_COLORS {
                let selected = editor.style.color.eq_ignore_ascii_case(preset);
                if color_swatch(ui, preset, selected, &color_prefix).clicked() {
                    editor.style.color = preset.to_owned();
                    editor.mark_dirty();
                    changed = true;
                }
            }
            has_prev = true;
        }

        if tool_uses_width(tool) {
            if has_prev {
                capsule_divider(ui);
            }
            for width in registry::STYLE_WIDTHS {
                let selected = editor.style.width_value() == Some(width);
                if design::line_weight(ui, &width_label(width), selected, width as f32).clicked() {
                    editor.style.width = Some(width);
                    editor.mark_dirty();
                    changed = true;
                }
            }
            has_prev = true;
        }

        if tool_uses_text_size(tool) {
            if has_prev {
                capsule_divider(ui);
            }
            for size in registry::STYLE_TEXT_SIZES {
                let selected = (editor.style.text_size_value() - size).abs() < f64::EPSILON;
                if design::choice(ui, &text_size_label(size), selected, None).clicked() {
                    editor.style.text_size = Some(size);
                    editor.mark_dirty();
                    changed = true;
                }
            }
            has_prev = true;
        }

        match tool {
            ToolId::Number => {
                if has_prev {
                    capsule_divider(ui);
                }
                let mut start = editor.style.number_start;
                if ui
                    .add(egui::DragValue::new(&mut start).range(1..=999).speed(1))
                    .on_hover_text(crate::i18n::t("preview.style.number"))
                    .changed()
                {
                    editor.set_number_start(start);
                    changed = true;
                }
            }
            ToolId::Spotlight => {
                if has_prev {
                    capsule_divider(ui);
                }
                let mut dim = editor.spotlight_dim;
                if ui
                    .add(
                        egui::Slider::new(&mut dim, 0.15..=0.9)
                            .text(crate::i18n::t("preview.style.dim")),
                    )
                    .changed()
                {
                    editor.spotlight_dim = dim;
                    editor.mark_dirty();
                    changed = true;
                }
            }
            ToolId::Magnifier => {
                if has_prev {
                    capsule_divider(ui);
                }
                let mut zoom = editor.magnifier_zoom;
                if ui
                    .add(
                        egui::Slider::new(
                            &mut zoom,
                            crate::annotate::MIN_MAGNIFIER_ZOOM
                                ..=crate::annotate::MAX_MAGNIFIER_ZOOM,
                        )
                        .text(crate::i18n::t("preview.style.zoom")),
                    )
                    .changed()
                {
                    editor.magnifier_zoom = zoom;
                    editor.mark_dirty();
                    changed = true;
                }
            }
            ToolId::Erase => {
                if has_prev {
                    capsule_divider(ui);
                }
                let mut auto = editor.erase_fill.is_none();
                if ui
                    .checkbox(&mut auto, crate::i18n::t("preview.style.erase_auto"))
                    .on_hover_text(crate::i18n::t("preview.style.erase_auto_title"))
                    .changed()
                {
                    editor.erase_fill = if auto {
                        None
                    } else {
                        Some(editor.style.color.clone())
                    };
                    editor.mark_dirty();
                    changed = true;
                }
                if !auto {
                    let fill_prefix = crate::i18n::t("preview.style.erase_fill");
                    for preset in registry::STYLE_COLORS {
                        let selected = editor
                            .erase_fill
                            .as_deref()
                            .is_some_and(|fill| fill.eq_ignore_ascii_case(preset));
                        if color_swatch(ui, preset, selected, &fill_prefix).clicked() {
                            editor.erase_fill = Some(preset.to_owned());
                            editor.mark_dirty();
                            changed = true;
                        }
                    }
                }
            }
            ToolId::Sticker => {
                if has_prev {
                    capsule_divider(ui);
                }
                for (index, id) in registry::STICKERS.iter().enumerate() {
                    let selected = editor.sticker == index;
                    if design::choice(ui, registry::sticker_glyph(id), selected, None)
                        .on_hover_text(registry::sticker_label(id))
                        .clicked()
                    {
                        editor.sticker = index;
                        editor.mark_dirty();
                        changed = true;
                    }
                }
                capsule_divider(ui);
                for size in STICKER_SIZES {
                    let selected = (editor.sticker_size - size).abs() < f64::EPSILON;
                    let label = crate::i18n::tp(
                        "preview.style.option_title",
                        &[
                            ("label", &crate::i18n::t("preview.style.sticker_size")),
                            ("value", &format!("{size:.0}px")),
                        ],
                    );
                    if design::choice(ui, &label, selected, None).clicked() {
                        editor.sticker_size = size;
                        editor.mark_dirty();
                        changed = true;
                    }
                }
            }
            _ => {}
        }
    });
    changed
}

fn annotation_color(op: &Annotation) -> Option<&str> {
    match op {
        Annotation::Arrow { color, .. }
        | Annotation::Line { color, .. }
        | Annotation::Rect { color, .. }
        | Annotation::Ellipse { color, .. }
        | Annotation::Highlighter { color, .. }
        | Annotation::Pen { color, .. }
        | Annotation::Text { color, .. }
        | Annotation::Number { color, .. }
        | Annotation::Bubble { color, .. }
        | Annotation::Magnifier { color, .. } => Some(color.as_str()),
        _ => None,
    }
}

fn annotation_stroke_width(op: &Annotation) -> Option<Option<f64>> {
    match op {
        Annotation::Arrow { stroke_width, .. }
        | Annotation::Line { stroke_width, .. }
        | Annotation::Rect { stroke_width, .. }
        | Annotation::Ellipse { stroke_width, .. }
        | Annotation::Highlighter { stroke_width, .. }
        | Annotation::Pen { stroke_width, .. } => Some(*stroke_width),
        _ => None,
    }
}

fn annotation_text_size(op: &Annotation) -> Option<f64> {
    match op {
        Annotation::Text { size, .. }
        | Annotation::Number { size, .. }
        | Annotation::Bubble { size, .. } => Some(*size),
        _ => None,
    }
}

fn width_label(width: f64) -> String {
    match width {
        2.0 => crate::i18n::t("preview.style.width_thin"),
        3.0 => crate::i18n::t("preview.style.width_normal"),
        _ => crate::i18n::t("preview.style.width_thick"),
    }
}

fn text_size_label(size: f64) -> String {
    match size {
        14.0 => crate::i18n::t("preview.style.text_small"),
        22.0 => crate::i18n::t("preview.style.text_medium"),
        _ => crate::i18n::t("preview.style.text_large"),
    }
}

/// 模式按钮的无障碍名用带快捷键的标题，和工具按钮的短标签区分开。
fn mode_title(mode: ToolMode) -> String {
    crate::i18n::t(match mode {
        ToolMode::Arrow => "preview.tool.arrow_title",
        ToolMode::Line => "preview.tool.line_title",
        ToolMode::Highlighter => "preview.tool.highlighter_title",
        ToolMode::Pen => "preview.tool.pen_title",
        ToolMode::Mosaic => "preview.tool.mosaic_title",
        ToolMode::Blur => "preview.tool.blur_title",
    })
}

fn tool_uses_color(tool: ToolId) -> bool {
    matches!(
        tool,
        ToolId::Arrow
            | ToolId::Rect
            | ToolId::Ellipse
            | ToolId::Highlighter
            | ToolId::Text
            | ToolId::Number
            | ToolId::Bubble
            | ToolId::Magnifier
    )
}

fn tool_uses_width(tool: ToolId) -> bool {
    matches!(
        tool,
        ToolId::Arrow | ToolId::Rect | ToolId::Ellipse | ToolId::Highlighter
    )
}

fn tool_uses_text_size(tool: ToolId) -> bool {
    matches!(tool, ToolId::Text | ToolId::Number | ToolId::Bubble)
}

/// 画面上的提示条/状态文本，返回 `Response` 以便设置焦点或读屏。
pub fn note_label(ui: &mut Ui, text: &str, error: bool) -> Response {
    let palette = Palette::from_ui(ui);
    let color = if error { palette.danger } else { palette.muted };
    ui.add(egui::Label::new(RichText::new(text).color(color)).wrap())
}
