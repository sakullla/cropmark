//! 公共 HSV + Alpha 拾色器组件（R3/R4/ADR-3）。
//!
//! 供预览标注工具栏、预览美化检视器与设置 → 美化页三处共用：
//! - 2D 饱和度/明度（SV）渐变面板 + 色相（Hue）彩虹滑条；
//! - 可选不透明度（Alpha）滑条与棋盘格透明预览；
//! - `#rrggbb` / `#rrggbbaa` 双向实时输入与规范化；
//! - 乘法 Alpha 混合辅助函数 `multiply_alpha`，避免覆盖已有半透明颜色的 Alpha 通道。

use egui::{
    Align2, Color32, CornerRadius, Id, Pos2, Rect, Response, RichText, Sense, Stroke, StrokeKind,
    Ui, Vec2,
};

use super::design;
use super::theme::Palette;

/// HSV+Alpha 拾色器实时交互更新结果。
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ColorPickerUpdate {
    /// 当用户拖动滑块或输入合法色值时返回规范化后的 `#rrggbb` 或 `#rrggbbaa`。
    pub color: Option<String>,
    /// 指针是否仍按住在拖动拾色面板/滑条。
    pub dragging: bool,
    /// 本次交互是否已提交（松手、点击确认、或关闭弹层）。
    pub committed: bool,
}

/// 解析 `#rgb` / `#rrggbb` / `#rrggbbaa` 为 RGBA8。
pub fn parse_hex_rgba(hex: &str) -> Option<[u8; 4]> {
    crate::annotate::parse_hex_color(hex.trim())
}

/// 规范化输出 `#rrggbb` 或 `#rrggbbaa`：
/// - `allow_alpha == false` 或 `rgba[3] == 255` 时输出 6 位 `#rrggbb`；
/// - `allow_alpha == true && rgba[3] < 255` 时输出 8 位 `#rrggbbaa`。
pub fn format_hex(rgba: [u8; 4], allow_alpha: bool) -> String {
    if !allow_alpha || rgba[3] == 255 {
        format!("#{:02x}{:02x}{:02x}", rgba[0], rgba[1], rgba[2])
    } else {
        format!(
            "#{:02x}{:02x}{:02x}{:02x}",
            rgba[0], rgba[1], rgba[2], rgba[3]
        )
    }
}

/// 将 `#hex` 解析为 `egui::Color32`（保留 Alpha，非法色值回退默认品红）。
pub fn hex_to_color32(hex: &str) -> Color32 {
    let [r, g, b, a] = parse_hex_rgba(hex).unwrap_or([0xe1, 0x1d, 0x48, 0xff]);
    Color32::from_rgba_unmultiplied(r, g, b, a)
}

/// 乘法混合 Alpha（ADR-3）：保留原颜色自身的透明度并与 `factor_alpha` 相乘，
/// 避免半透明颜色在预览绘制时被覆盖成不透明或过亮。
pub fn multiply_alpha(color: Color32, factor_alpha: u8) -> Color32 {
    if factor_alpha == 255 {
        return color;
    }
    if factor_alpha == 0 {
        return Color32::TRANSPARENT;
    }
    color.gamma_multiply(f32::from(factor_alpha) / 255.0)
}

/// sRGB 8-bit → HSV（H/S/V 均归一化至 `[0.0, 1.0]`）。
pub fn rgb_to_hsv(r: u8, g: u8, b: u8) -> (f32, f32, f32) {
    let rf = f32::from(r) / 255.0;
    let gf = f32::from(g) / 255.0;
    let bf = f32::from(b) / 255.0;
    let max = rf.max(gf).max(bf);
    let min = rf.min(gf).min(bf);
    let delta = max - min;
    let h = if delta <= f32::EPSILON {
        0.0
    } else if (max - rf).abs() <= f32::EPSILON {
        (((gf - bf) / delta).rem_euclid(6.0)) / 6.0
    } else if (max - gf).abs() <= f32::EPSILON {
        ((bf - rf) / delta + 2.0) / 6.0
    } else {
        ((rf - gf) / delta + 4.0) / 6.0
    };
    let s = if max <= f32::EPSILON {
        0.0
    } else {
        delta / max
    };
    (h.clamp(0.0, 1.0), s.clamp(0.0, 1.0), max.clamp(0.0, 1.0))
}

/// HSV（`[0.0, 1.0]`）→ sRGB 8-bit。
pub fn hsv_to_rgb(h: f32, s: f32, v: f32) -> [u8; 3] {
    let h = h.rem_euclid(1.0) * 6.0;
    let s = s.clamp(0.0, 1.0);
    let v = v.clamp(0.0, 1.0);
    let c = v * s;
    let x = c * (1.0 - (h % 2.0 - 1.0).abs());
    let m = v - c;
    let (rf, gf, bf) = match h.floor() as i32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    [
        ((rf + m) * 255.0).round().clamp(0.0, 255.0) as u8,
        ((gf + m) * 255.0).round().clamp(0.0, 255.0) as u8,
        ((bf + m) * 255.0).round().clamp(0.0, 255.0) as u8,
    ]
}

/// 在指定矩形内绘制浅灰/白棋盘格底纹，用于清晰呈现含 Alpha 通道的颜色。
pub fn paint_checkerboard(painter: &egui::Painter, rect: Rect, cell: f32) {
    let cell = cell.max(2.0);
    let clipped = painter.with_clip_rect(rect);
    let light = Color32::from_rgb(240, 240, 242);
    let dark = Color32::from_rgb(198, 200, 206);
    clipped.rect_filled(rect, 0.0, light);
    let cols = (rect.width() / cell).ceil().max(0.0) as usize;
    let rows = (rect.height() / cell).ceil().max(0.0) as usize;
    for row in 0..rows {
        let y0 = rect.top() + row as f32 * cell;
        let y1 = (y0 + cell).min(rect.bottom());
        for col in 0..cols {
            if (row + col) % 2 == 1 {
                let x0 = rect.left() + col as f32 * cell;
                let x1 = (x0 + cell).min(rect.right());
                clipped.rect_filled(
                    Rect::from_min_max(Pos2::new(x0, y0), Pos2::new(x1, y1)),
                    0.0,
                    dark,
                );
            }
        }
    }
}

/// 绘制带棋盘格底（半透明时可见）与描边的圆角色块预览。
pub fn paint_color_swatch(
    painter: &egui::Painter,
    rect: Rect,
    color: Color32,
    rounding: CornerRadius,
    border: Stroke,
) {
    if color.a() < 255 {
        paint_checkerboard(painter, rect.shrink(0.5), 4.0);
    }
    painter.rect_filled(rect, rounding, color);
    painter.rect_stroke(rect, rounding, border, StrokeKind::Inside);
}

fn paint_sv_square(ui: &mut Ui, width: f32, hue: f32, sat: &mut f32, val: &mut f32) -> Response {
    let palette = Palette::from_ui(ui);
    let (rect, response) =
        ui.allocate_exact_size(Vec2::new(width, 110.0), Sense::click_and_drag());
    let mut mesh = egui::Mesh::default();
    const STEPS: usize = 8;
    for iy in 0..=STEPS {
        let vy = 1.0 - iy as f32 / STEPS as f32;
        let y = egui::lerp(rect.top()..=rect.bottom(), iy as f32 / STEPS as f32);
        for ix in 0..=STEPS {
            let sx = ix as f32 / STEPS as f32;
            let x = egui::lerp(rect.left()..=rect.right(), sx);
            let [r, g, b] = hsv_to_rgb(hue, sx, vy);
            mesh.colored_vertex(Pos2::new(x, y), Color32::from_rgb(r, g, b));
        }
    }
    let stride = STEPS + 1;
    for iy in 0..STEPS {
        for ix in 0..STEPS {
            let i00 = (iy * stride + ix) as u32;
            let i10 = i00 + 1;
            let i01 = i00 + stride as u32;
            let i11 = i01 + 1;
            mesh.add_triangle(i00, i10, i11);
            mesh.add_triangle(i00, i11, i01);
        }
    }
    ui.painter().add(mesh);
    ui.painter().rect_stroke(
        rect,
        CornerRadius::same(4),
        Stroke::new(1.0, palette.line_strong),
        StrokeKind::Inside,
    );
    if response.clicked() || response.dragged() {
        if let Some(pos) = response.interact_pointer_pos() {
            *sat = ((pos.x - rect.left()) / rect.width().max(1.0)).clamp(0.0, 1.0);
            *val = (1.0 - (pos.y - rect.top()) / rect.height().max(1.0)).clamp(0.0, 1.0);
        }
    }
    let handle = Pos2::new(
        rect.left() + *sat * rect.width(),
        rect.top() + (1.0 - *val) * rect.height(),
    );
    ui.painter()
        .circle_stroke(handle, 5.5, Stroke::new(2.0, Color32::WHITE));
    ui.painter().circle_stroke(
        handle,
        6.8,
        Stroke::new(1.0, Color32::from_black_alpha(150)),
    );
    response.on_hover_cursor(egui::CursorIcon::Crosshair)
}

fn paint_hue_bar(ui: &mut Ui, width: f32, hue: &mut f32) -> Response {
    let palette = Palette::from_ui(ui);
    let (rect, response) =
        ui.allocate_exact_size(Vec2::new(width, 14.0), Sense::click_and_drag());
    let mut mesh = egui::Mesh::default();
    const STOPS: usize = 6;
    for i in 0..=STOPS {
        let t = i as f32 / STOPS as f32;
        let x = egui::lerp(rect.left()..=rect.right(), t);
        let [r, g, b] = hsv_to_rgb(t, 1.0, 1.0);
        let c = Color32::from_rgb(r, g, b);
        mesh.colored_vertex(Pos2::new(x, rect.top()), c);
        mesh.colored_vertex(Pos2::new(x, rect.bottom()), c);
    }
    for i in 0..STOPS {
        let base = (i * 2) as u32;
        mesh.add_triangle(base, base + 2, base + 3);
        mesh.add_triangle(base, base + 3, base + 1);
    }
    ui.painter().add(mesh);
    ui.painter().rect_stroke(
        rect,
        CornerRadius::same(4),
        Stroke::new(1.0, palette.line_strong),
        StrokeKind::Inside,
    );
    if response.clicked() || response.dragged() {
        if let Some(pos) = response.interact_pointer_pos() {
            *hue = ((pos.x - rect.left()) / rect.width().max(1.0)).clamp(0.0, 1.0);
        }
    }
    let hx = rect.left() + *hue * rect.width();
    let thumb = Rect::from_center_size(Pos2::new(hx, rect.center().y), Vec2::new(8.0, 16.0));
    ui.painter().rect(
        thumb,
        CornerRadius::same(3),
        Color32::WHITE,
        Stroke::new(1.0, Color32::from_black_alpha(150)),
        StrokeKind::Inside,
    );
    response.on_hover_cursor(egui::CursorIcon::ResizeHorizontal)
}

fn paint_alpha_bar(ui: &mut Ui, width: f32, rgb: [u8; 3], alpha: &mut f32) -> Response {
    let palette = Palette::from_ui(ui);
    let (rect, response) =
        ui.allocate_exact_size(Vec2::new(width, 14.0), Sense::click_and_drag());
    paint_checkerboard(ui.painter(), rect, 4.5);
    let mut mesh = egui::Mesh::default();
    let left_c = Color32::from_rgba_unmultiplied(rgb[0], rgb[1], rgb[2], 0);
    let right_c = Color32::from_rgba_unmultiplied(rgb[0], rgb[1], rgb[2], 255);
    mesh.colored_vertex(Pos2::new(rect.left(), rect.top()), left_c);
    mesh.colored_vertex(Pos2::new(rect.left(), rect.bottom()), left_c);
    mesh.colored_vertex(Pos2::new(rect.right(), rect.top()), right_c);
    mesh.colored_vertex(Pos2::new(rect.right(), rect.bottom()), right_c);
    mesh.add_triangle(0, 2, 3);
    mesh.add_triangle(0, 3, 1);
    ui.painter().add(mesh);
    ui.painter().rect_stroke(
        rect,
        CornerRadius::same(4),
        Stroke::new(1.0, palette.line_strong),
        StrokeKind::Inside,
    );
    if response.clicked() || response.dragged() {
        if let Some(pos) = response.interact_pointer_pos() {
            *alpha = ((pos.x - rect.left()) / rect.width().max(1.0)).clamp(0.0, 1.0);
        }
    }
    let ax = rect.left() + *alpha * rect.width();
    let thumb = Rect::from_center_size(Pos2::new(ax, rect.center().y), Vec2::new(8.0, 16.0));
    ui.painter().rect(
        thumb,
        CornerRadius::same(3),
        Color32::WHITE,
        Stroke::new(1.0, Color32::from_black_alpha(150)),
        StrokeKind::Inside,
    );
    response.on_hover_cursor(egui::CursorIcon::ResizeHorizontal)
}

/// 拾色器主体面板（不含外部浮层容器），可嵌入自定义弹层或检视器。
pub fn color_picker_body(
    ui: &mut Ui,
    id: Id,
    current_hex: &str,
    draft_hex: &mut String,
    allow_alpha: bool,
    was_dragging: bool,
    confirm_button: Option<&str>,
) -> (ColorPickerUpdate, bool) {
    let mut update = ColorPickerUpdate::default();
    let mut confirmed_close = false;
    let palette = Palette::from_ui(ui);
    let width = 196.0;

    let rgba = parse_hex_rgba(current_hex).unwrap_or([0xe1, 0x1d, 0x48, 0xff]);
    let (derived_h, mut sat, mut val) = rgb_to_hsv(rgba[0], rgba[1], rgba[2]);
    let mut alpha = if allow_alpha {
        f32::from(rgba[3]) / 255.0
    } else {
        1.0
    };

    let hue_id = id.with("hsv-hue");
    let mut hue = if sat <= 0.001 || val <= 0.001 {
        ui.ctx()
            .data(|data| data.get_temp::<f32>(hue_id))
            .unwrap_or(derived_h)
    } else {
        derived_h
    };

    let prev = (hue, sat, val, alpha);
    let sv_resp = paint_sv_square(ui, width, hue, &mut sat, &mut val);
    let hue_resp = paint_hue_bar(ui, width, &mut hue);
    ui.ctx().data_mut(|data| data.insert_temp(hue_id, hue));

    let cur_rgb = hsv_to_rgb(hue, sat, val);
    let alpha_resp = if allow_alpha {
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(crate::i18n::t("color_picker.alpha"))
                    .size(11.0)
                    .color(palette.muted),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(
                    RichText::new(format!("{}%", (alpha * 100.0).round() as u32))
                        .size(11.0)
                        .color(palette.muted),
                );
            });
        });
        Some(paint_alpha_bar(ui, width, cur_rgb, &mut alpha))
    } else {
        None
    };

    let pointer_down = ui.input(|input| input.pointer.primary_down());
    let alpha_dragged = alpha_resp.as_ref().is_some_and(Response::dragged);
    let alpha_stopped = alpha_resp.as_ref().is_some_and(Response::drag_stopped);
    let alpha_clicked = alpha_resp.as_ref().is_some_and(Response::clicked);

    let picker_dragging = sv_resp.dragged() || hue_resp.dragged() || alpha_dragged;
    let picker_stopped = sv_resp.drag_stopped() || hue_resp.drag_stopped() || alpha_stopped;
    let picker_clicked = sv_resp.clicked() || hue_resp.clicked() || alpha_clicked;
    let picker_interacted = picker_clicked || picker_dragging;

    if picker_interacted
        && ((hue - prev.0).abs() > 1e-4
            || (sat - prev.1).abs() > 1e-4
            || (val - prev.2).abs() > 1e-4
            || (alpha - prev.3).abs() > 1e-4)
    {
        let [r, g, b] = hsv_to_rgb(hue, sat, val);
        let a = if allow_alpha {
            (alpha * 255.0).round().clamp(0.0, 255.0) as u8
        } else {
            255
        };
        let hex = format_hex([r, g, b, a], allow_alpha);
        *draft_hex = hex.clone();
        update.color = Some(hex);
    }

    if picker_dragging || (was_dragging && pointer_down) {
        update.dragging = true;
    } else if picker_stopped || (was_dragging && !pointer_down) || picker_clicked {
        update.committed = true;
    }

    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        let (swatch_rect, _) = ui.allocate_exact_size(Vec2::splat(22.0), Sense::hover());
        let live = hex_to_color32(draft_hex.trim());
        paint_color_swatch(
            ui.painter(),
            swatch_rect,
            live,
            CornerRadius::same(5),
            Stroke::new(1.0, palette.line_strong),
        );
        let hint = if allow_alpha {
            "#rrggbbaa"
        } else {
            "#rrggbb"
        };
        let input = ui.add(
            egui::TextEdit::singleline(draft_hex)
                .desired_width(if confirm_button.is_some() { 92.0 } else { 112.0 })
                .hint_text(hint)
                .font(egui::TextStyle::Monospace),
        );
        if input.changed() {
            if let Some(parsed) = parse_hex_rgba(draft_hex) {
                let normalized = format_hex(parsed, allow_alpha);
                update.color = Some(normalized);
                update.dragging = false;
                update.committed = true;
            }
        }
        if let Some(btn_label) = confirm_button {
            if ui.button(btn_label).clicked() {
                if let Some(parsed) = parse_hex_rgba(draft_hex) {
                    update.color = Some(format_hex(parsed, allow_alpha));
                }
                update.dragging = false;
                update.committed = true;
                confirmed_close = true;
            }
        }
    });

    (update, confirmed_close)
}

/// 浮动岛样式的 HSV(+Alpha) 拾色器弹层（用于预览工具栏与美化检视器）。
#[allow(clippy::too_many_arguments)]
pub fn color_picker_popover(
    ui: &mut Ui,
    id: Id,
    anchor: Rect,
    pivot: Align2,
    pos: Pos2,
    title: &str,
    current_hex: &str,
    draft_hex: &mut String,
    allow_alpha: bool,
    open: &mut bool,
    was_dragging: bool,
) -> ColorPickerUpdate {
    if !*open {
        return ColorPickerUpdate {
            color: None,
            dragging: false,
            committed: was_dragging,
        };
    }
    let _ = anchor;
    let mut update = ColorPickerUpdate::default();
    let palette = Palette::from_ui(ui);

    egui::Area::new(id.with("popover"))
        .pivot(pivot)
        .fixed_pos(pos)
        .constrain_to(ui.ctx().content_rect().shrink(8.0))
        .order(egui::Order::Foreground)
        .show(ui.ctx(), |ui| {
            design::floating_island(ui)
                .corner_radius(CornerRadius::same(11))
                .inner_margin(egui::Margin::same(10))
                .show(ui, |ui| {
                    ui.set_width(200.0);
                    ui.spacing_mut().item_spacing.y = 8.0;
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(title)
                                .strong()
                                .size(12.5)
                                .color(palette.ink),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if design::icon_button(ui, "close", &crate::i18n::t("preview.close"))
                                .clicked()
                            {
                                *open = false;
                                update.committed = true;
                            }
                        });
                    });
                    let confirm_text = crate::i18n::t("preview.crop.confirm");
                    let (body_update, closed) = color_picker_body(
                        ui,
                        id,
                        current_hex,
                        draft_hex,
                        allow_alpha,
                        was_dragging,
                        Some(&confirm_text),
                    );
                    update = body_update;
                    if closed {
                        *open = false;
                    }
                });
        });

    if !*open {
        update.dragging = false;
        update.committed = true;
    }
    update
}

fn color_swatch_button_width(allow_alpha: bool) -> f32 {
    if allow_alpha { 112.0 } else { 96.0 }
}

/// 自包含色块按钮 + 点击弹出 HSV(+Alpha) 拾色器（供设置 → 美化页与预览美化面板直接调用）。
/// 返回新选中的规范化 `#hex` 色值。
pub fn color_swatch_button(
    ui: &mut Ui,
    id: Id,
    current_hex: &str,
    title: &str,
    allow_alpha: bool,
) -> Option<String> {
    let palette = Palette::from_ui(ui);
    let open_id = id.with("open");
    let draft_id = id.with("draft");
    let drag_id = id.with("dragging");

    let mut is_open = ui
        .ctx()
        .data(|d| d.get_temp::<bool>(open_id))
        .unwrap_or(false);
    let mut draft = ui
        .ctx()
        .data(|d| d.get_temp::<String>(draft_id))
        .unwrap_or_else(|| current_hex.to_string());
    let was_dragging = ui
        .ctx()
        .data(|d| d.get_temp::<bool>(drag_id))
        .unwrap_or(false);

    let (rect, response) = ui.allocate_exact_size(
        Vec2::new(color_swatch_button_width(allow_alpha), 26.0),
        Sense::click(),
    );
    let bg = if response.hovered() || is_open {
        palette.elevated
    } else {
        palette.card
    };
    ui.painter().rect(
        rect,
        CornerRadius::same(7),
        bg,
        Stroke::new(
            1.0,
            if is_open {
                palette.accent
            } else {
                palette.line_strong
            },
        ),
        StrokeKind::Inside,
    );

    let swatch = Rect::from_min_size(
        Pos2::new(rect.left() + 5.0, rect.center().y - 8.0),
        Vec2::splat(16.0),
    );
    paint_color_swatch(
        ui.painter(),
        swatch,
        hex_to_color32(current_hex),
        CornerRadius::same(4),
        Stroke::new(1.0, palette.line_strong),
    );
    ui.painter().text(
        Pos2::new(swatch.right() + 6.0, rect.center().y),
        Align2::LEFT_CENTER,
        current_hex,
        egui::FontId::monospace(11.5),
        palette.ink,
    );

    if response.clicked() {
        is_open = !is_open;
        if is_open {
            draft = current_hex.to_string();
        }
    }

    let mut changed = None;
    if is_open {
        let update = color_picker_popover(
            ui,
            id,
            rect,
            Align2::LEFT_TOP,
            Pos2::new(rect.left(), rect.bottom() + 6.0),
            title,
            current_hex,
            &mut draft,
            allow_alpha,
            &mut is_open,
            was_dragging,
        );
        if let Some(hex) = update.color {
            changed = Some(hex);
        }
        ui.ctx().data_mut(|d| d.insert_temp(drag_id, update.dragging));
    } else {
        ui.ctx().data_mut(|d| d.insert_temp(drag_id, false));
    }

    ui.ctx().data_mut(|d| {
        d.insert_temp(open_id, is_open);
        d.insert_temp(draft_id, draft);
    });

    changed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hsv_rgb_roundtrip_hex_alpha_formatting_and_multiply_alpha() {
        for sample in [
            [255, 0, 0],
            [0, 255, 0],
            [0, 0, 255],
            [255, 255, 0],
            [0, 255, 255],
            [255, 0, 255],
            [0, 0, 0],
            [255, 255, 255],
            [128, 128, 128],
            [37, 99, 235],
            [225, 29, 72],
        ] {
            let (h, s, v) = rgb_to_hsv(sample[0], sample[1], sample[2]);
            let back = hsv_to_rgb(h, s, v);
            for i in 0..3 {
                assert!(
                    (i16::from(back[i]) - i16::from(sample[i])).abs() <= 1,
                    "sample={sample:?} -> hsv=({h},{s},{v}) -> back={back:?}"
                );
            }
        }

        assert_eq!(parse_hex_rgba("#f0a"), Some([255, 0, 170, 255]));
        assert_eq!(parse_hex_rgba("#2563eb"), Some([0x25, 0x63, 0xeb, 255]));
        assert_eq!(parse_hex_rgba("#2563eb80"), Some([0x25, 0x63, 0xeb, 0x80]));
        assert_eq!(parse_hex_rgba("not-hex"), None);

        assert_eq!(format_hex([0x25, 0x63, 0xeb, 0xff], false), "#2563eb");
        assert_eq!(format_hex([0x25, 0x63, 0xeb, 0x80], false), "#2563eb");
        assert_eq!(format_hex([0x25, 0x63, 0xeb, 0xff], true), "#2563eb");
        assert_eq!(format_hex([0x25, 0x63, 0xeb, 0x80], true), "#2563eb80");

        let opaque = Color32::from_rgb(100, 150, 200);
        let half = multiply_alpha(opaque, 128);
        assert_eq!(half.a(), 128);
        let quarter = multiply_alpha(half, 128);
        assert!((i16::from(quarter.a()) - 64).abs() <= 1, "expected ~64, got {}", quarter.a());
        let [r, g, b, _] = quarter.to_srgba_unmultiplied();
        assert!((i16::from(r) - 100).abs() <= 6);
        assert!((i16::from(g) - 150).abs() <= 6);
        assert!((i16::from(b) - 200).abs() <= 6);
        assert_eq!(multiply_alpha(opaque, 0), Color32::TRANSPARENT);
        assert_eq!(multiply_alpha(half, 255), half);
        assert_eq!(color_swatch_button_width(false), 96.0);
        assert_eq!(color_swatch_button_width(true), 112.0);
    }
}
