//! 标注实时绘制与工具条（R4）。
//!
//! 画布用 egui `Painter` 即时呈现图元，坐标从帧物理像素映射到屏幕；导出仍
//! 走 `crate::annotate::rasterize`，所以画布只负责“所见”，一致性由同一份
//! 图元列表保证。马赛克/模糊/聚光灯/放大镜/擦除在画布上是近似呈现（导出
//! 才做真实像素运算），贴纸在画布上用字形占位。

use egui::{
    Align2, Color32, FontId, Painter, Pos2, Rect, Response, RichText, Sense, Stroke, StrokeKind,
    Ui, Vec2,
};

use crate::annotate::Annotation;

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

/// 选中框：虚线包围盒（帧坐标经 `FrameView` 映射）。
fn paint_selection_box(painter: &Painter, view: FrameView, op: &Annotation, color: Color32) {
    let Some((x, y, width, height)) = bounds_of(op) else {
        return;
    };
    let rect = view.rect(x, y, width, height).expand(3.0);
    let stroke = Stroke::new(1.0, color);
    let corners = [
        (rect.left_top(), rect.right_top()),
        (rect.right_top(), rect.right_bottom()),
        (rect.right_bottom(), rect.left_bottom()),
        (rect.left_bottom(), rect.left_top()),
    ];
    for (from, to) in corners {
        painter.extend(egui::Shape::dashed_line(&[from, to], stroke, 6.0, 4.0));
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
            painter.line_segment([from, to], Stroke::new(width, color));
            let vector = to - from;
            let length = vector.length().max(0.001);
            let direction = vector / length;
            let normal = Vec2::new(-direction.y, direction.x);
            let head = (width * 4.0).max(10.0);
            let base = to - direction * head;
            painter.line_segment([to, base + normal * head * 0.55], Stroke::new(width, color));
            painter.line_segment([to, base - normal * head * 0.55], Stroke::new(width, color));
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
            painter.circle_filled(center, radius, tint);
            painter.text(
                center,
                Align2::CENTER_CENTER,
                value.to_string(),
                FontId::proportional((radius * 1.1).max(8.0)),
                Color32::WHITE,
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

/// 绘制标注工具条（竖排），返回是否有状态变化。
pub fn annotation_toolbar_ui(ui: &mut Ui, editor: &mut AnnotationEditor) -> bool {
    let mut changed = false;
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing = Vec2::new(2.0, 2.0);
        let mut separated = false;
        for tool in super::registry::all_tools() {
            if !editor.enabled.contains(&tool) {
                continue;
            }
            if !tool.primary() && !separated {
                ui.separator();
                separated = true;
            }
            let selected = editor.tool == tool;
            let response = crate::ui::design::nav(ui, tool.id(), &tool.label(), selected, 37.0)
                .on_hover_text(tool.title());
            if response.clicked() {
                editor.select_tool(tool);
                changed = true;
            }
        }
    });
    changed
}

/// 当前工具的样式选项；放在画布上方的常驻区域。
pub fn style_panel_ui(ui: &mut Ui, editor: &mut AnnotationEditor) -> bool {
    let mut changed = false;
    let tool = editor.tool;
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = Vec2::new(
            if ui.available_width() < 600.0 {
                4.0
            } else {
                6.0
            },
            4.0,
        );
        // 合并工具的模式切换。
        let modes: Vec<ToolMode> = tool.modes().iter().map(|entry| entry.mode).collect();
        for mode in modes {
            let response =
                crate::ui::design::choice(ui, &mode_title(mode), editor.mode == mode, None);
            if response.clicked() {
                editor.set_mode(mode);
                changed = true;
            }
        }

        if tool_uses_color(tool) {
            ui.separator();
            for preset in registry::STYLE_COLORS {
                let tint = color(preset);
                let selected = editor.style.color.eq_ignore_ascii_case(preset);
                let (rect, response) = ui.allocate_exact_size(Vec2::splat(18.0), Sense::click());
                let painter = ui.painter();
                painter.circle_filled(rect.center(), 7.5, tint);
                if selected {
                    painter.circle_stroke(
                        rect.center(),
                        9.5,
                        Stroke::new(1.5, ui.visuals().text_color()),
                    );
                }
                response.widget_info(|| {
                    egui::WidgetInfo::labeled(
                        egui::accesskit::Role::Button,
                        true,
                        format!("{} {preset}", crate::i18n::t("preview.style.color")),
                    )
                });
                if response.clicked() {
                    editor.style.color = preset.to_owned();
                    editor.mark_dirty();
                    changed = true;
                }
                response.on_hover_text(crate::i18n::t("preview.style.color"));
            }
        }

        if tool_uses_width(tool) {
            ui.separator();
            for width in registry::STYLE_WIDTHS {
                let selected = editor.style.width_value() == Some(width);
                let label = match width {
                    2.0 => crate::i18n::t("preview.style.width_thin"),
                    3.0 => crate::i18n::t("preview.style.width_normal"),
                    _ => crate::i18n::t("preview.style.width_thick"),
                };
                if crate::ui::design::line_weight(ui, &label, selected, width as f32).clicked() {
                    editor.style.width = Some(width);
                    editor.mark_dirty();
                    changed = true;
                }
            }
        }

        if tool_uses_text_size(tool) {
            ui.separator();
            for size in registry::STYLE_TEXT_SIZES {
                let selected = (editor.style.text_size_value() - size).abs() < f64::EPSILON;
                let label = match size {
                    14.0 => crate::i18n::t("preview.style.text_small"),
                    22.0 => crate::i18n::t("preview.style.text_medium"),
                    _ => crate::i18n::t("preview.style.text_large"),
                };
                if ui.selectable_label(selected, label).clicked() {
                    editor.style.text_size = Some(size);
                    editor.mark_dirty();
                    changed = true;
                }
            }
        }

        match tool {
            ToolId::Number => {
                ui.separator();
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
                ui.separator();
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
                ui.separator();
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
                ui.separator();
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
                    for preset in registry::STYLE_COLORS {
                        let tint = color(preset);
                        let selected = editor
                            .erase_fill
                            .as_deref()
                            .is_some_and(|fill| fill.eq_ignore_ascii_case(preset));
                        let (rect, response) =
                            ui.allocate_exact_size(Vec2::splat(18.0), Sense::click());
                        let painter = ui.painter();
                        painter.circle_filled(rect.center(), 7.5, tint);
                        if selected {
                            painter.circle_stroke(
                                rect.center(),
                                9.5,
                                Stroke::new(1.5, ui.visuals().text_color()),
                            );
                        }
                        response.widget_info(|| {
                            egui::WidgetInfo::labeled(
                                egui::accesskit::Role::Button,
                                true,
                                format!("{} {preset}", crate::i18n::t("preview.style.erase_fill")),
                            )
                        });
                        if response.clicked() {
                            editor.erase_fill = Some(preset.to_owned());
                            editor.mark_dirty();
                            changed = true;
                        }
                        response.on_hover_text(crate::i18n::t("preview.style.erase_fill"));
                    }
                }
            }
            ToolId::Sticker => {
                ui.separator();
                for (index, id) in registry::STICKERS.iter().enumerate() {
                    let selected = editor.sticker == index;
                    if ui
                        .selectable_label(selected, registry::sticker_glyph(id))
                        .on_hover_text(registry::sticker_label(id))
                        .clicked()
                    {
                        editor.sticker = index;
                        editor.mark_dirty();
                        changed = true;
                    }
                }
                ui.separator();
                for size in STICKER_SIZES {
                    let selected = (editor.sticker_size - size).abs() < f64::EPSILON;
                    let label = crate::i18n::tp(
                        "preview.style.option_title",
                        &[
                            ("label", &crate::i18n::t("preview.style.sticker_size")),
                            ("value", &format!("{size:.0}px")),
                        ],
                    );
                    if ui.selectable_label(selected, label).clicked() {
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
    let color = if error {
        ui.visuals().error_fg_color
    } else {
        ui.visuals().weak_text_color()
    };
    ui.add(egui::Label::new(RichText::new(text).color(color)).wrap())
}
