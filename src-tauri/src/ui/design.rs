//! 原生面板共用的图标与交互控件。所有纹理按窗口的 egui 上下文缓存。
use egui::{
    vec2, Color32, Frame, Id, Pos2, Rect, Response, RichText, Sense, Stroke, StrokeKind,
    TextureHandle, Ui, Vec2,
};

pub fn sheet(ui: &Ui) -> Frame {
    Frame::new()
        .fill(ui.visuals().window_fill)
        .stroke(ui.visuals().window_stroke)
        .corner_radius(14)
        .shadow(egui::epaint::Shadow {
            offset: [0, 2],
            blur: 6,
            spread: 0,
            color: Color32::from_black_alpha(if ui.visuals().dark_mode { 18 } else { 6 }),
        })
        .inner_margin(egui::Margin::symmetric(20, 15))
}

pub fn primary(ui: &Ui, text: String) -> egui::Button<'static> {
    let colors = ui.visuals().selection;
    egui::Button::new(
        RichText::new(text)
            .strong()
            .variation("wght", 625.0)
            .color(colors.stroke.color),
    )
    .fill(colors.bg_fill)
    .stroke(Stroke::NONE)
    .min_size(vec2(86.0, 34.0))
}

fn artwork(ui: &Ui, name: &str, pixels: u32) -> TextureHandle {
    let id = Id::unique(("cropmark-art", name, pixels));
    if let Some(handle) = ui.ctx().data(|data| data.get_temp::<TextureHandle>(id)) {
        return handle;
    }
    let image = if let Some(symbol) = super::icons::Icon::from_slug(name) {
        symbol.image(pixels)
    } else {
        let svg = match name {
            "brand" => include_str!("../../assets/icons/brand.svg"),
            "landscape" => include_str!("../../assets/icons/landscape.svg"),
            _ => super::icons::tile_source(name)
                .unwrap_or_else(|| panic!("missing UI symbol {name}")),
        };
        let pix = raster_svg(svg, 3);
        egui::ColorImage::from_rgba_premultiplied(
            [pix.width() as usize, pix.height() as usize],
            pix.data(),
        )
    };
    let handle = ui
        .ctx()
        .load_texture(name, image, egui::TextureOptions::LINEAR);
    ui.ctx()
        .data_mut(|data| data.insert_temp(id, handle.clone()));
    handle
}

pub fn paint(ui: &Ui, name: &str, center: Pos2, size: Vec2, color: Color32) {
    let scale = ui.ctx().pixels_per_point();
    let mut rect = Rect::from_center_size(center, size);
    let pixels = if super::icons::Icon::from_slug(name).is_some() {
        let edge = (size.x * scale).round().clamp(1.0, 128.0);
        let origin = center * scale - Vec2::splat(edge * 0.5);
        rect = Rect::from_min_size(
            egui::pos2(origin.x.round(), origin.y.round()) / scale,
            Vec2::splat(edge / scale),
        );
        edge as u32
    } else {
        0
    };
    ui.painter().image(
        artwork(ui, name, pixels).id(),
        rect,
        Rect::from_min_max(Pos2::ZERO, egui::pos2(1.0, 1.0)),
        color,
    );
}

pub fn brand(ui: &mut Ui) {
    ui.horizontal(|ui| {
        let (r, _) = ui.allocate_exact_size(Vec2::splat(34.0), Sense::hover());
        paint(ui, "brand", r.center(), r.size(), Color32::WHITE);
        ui.label(
            RichText::new("Cropmark")
                .strong()
                .variation("wght", 625.0)
                .size(18.0),
        );
    });
}

pub fn nav(ui: &mut Ui, icon: &str, label: &str, selected: bool, height: f32) -> Response {
    let (r, response) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::selected(
            egui::accesskit::Role::Button,
            ui.is_enabled(),
            selected,
            label,
        )
    });
    let v = ui.visuals();
    let accent = v.hyperlink_color;
    let active = selected || response.hovered();
    let fill = if selected {
        v.widgets.active.weak_bg_fill
    } else if response.hovered() {
        v.widgets.hovered.weak_bg_fill
    } else {
        Color32::TRANSPARENT
    };
    let stroke = if response.has_focus() {
        Stroke::new(1.0, accent)
    } else {
        Stroke::NONE
    };
    ui.painter().rect(r, 8, fill, stroke, StrokeKind::Inside);
    let text = if selected { accent } else { v.text_color() };
    if r.width() < 70.0 && !icon.is_empty() {
        paint(ui, icon, r.center(), Vec2::splat(19.0), text);
        return response.on_hover_cursor(egui::CursorIcon::PointingHand);
    }
    let start = if icon.is_empty() { 14.0 } else { 40.0 };
    if !icon.is_empty() {
        paint(
            ui,
            icon,
            r.left_center() + vec2(21.0, 0.0),
            Vec2::splat(18.0),
            if active { text } else { v.weak_text_color() },
        );
    }
    let mut layout = egui::text::LayoutJob::simple_singleline(
        label.to_owned(),
        egui::FontId::proportional(14.0),
        text,
    );
    layout.wrap = egui::text::TextWrapping::truncate_at_width((r.width() - start - 4.0).max(1.0));
    let galley = ui.painter().layout_job(layout);
    if galley.elided {
        response.clone().on_hover_text(label);
    }
    ui.painter().galley(
        r.left_center() + vec2(start, -galley.size().y * 0.5),
        galley,
        text,
    );
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

pub fn toggle(value: &mut bool) -> impl egui::Widget + '_ {
    move |ui: &mut Ui| {
        let (r, mut response) = ui.allocate_exact_size(vec2(34.0, 20.0), Sense::click());
        if response.clicked() {
            *value = !*value;
            response.mark_changed();
        }
        response.widget_info(|| {
            egui::WidgetInfo::selected(egui::accesskit::Role::CheckBox, ui.is_enabled(), *value, "")
        });
        let t = ui.ctx().animate_bool(response.id, *value);
        let v = ui.visuals();
        let off = if v.dark_mode {
            Color32::from_gray(92)
        } else {
            Color32::from_rgb(207, 208, 214)
        };
        let fill = off.lerp_to_gamma(v.hyperlink_color, t);
        ui.painter().rect_filled(r, 10, fill);
        let knob = r.left_center() + vec2(10.0 + 14.0 * t, 0.0);
        ui.painter()
            .circle_filled(knob + vec2(0.0, 0.8), 8.7, Color32::from_black_alpha(28));
        ui.painter().circle_filled(knob, 8.0, Color32::WHITE);
        if response.has_focus() || response.hovered() {
            ui.painter().rect_stroke(
                r.expand(2.0),
                14,
                Stroke::new(1.0, v.hyperlink_color),
                StrokeKind::Outside,
            );
        }
        response.on_hover_cursor(egui::CursorIcon::PointingHand)
    }
}

pub fn raster_svg(svg: &str, scale: u32) -> resvg::tiny_skia::Pixmap {
    let tree =
        resvg::usvg::Tree::from_str(svg, &Default::default(), &resvg::usvg::Resolvers::default())
            .expect("bundled svg");
    let size = tree.size().to_int_size();
    let mut pix =
        resvg::tiny_skia::Pixmap::new(size.width() * scale, size.height() * scale).unwrap();
    resvg::render(
        &tree,
        resvg::tiny_skia::Transform::from_scale(scale as f32, scale as f32),
        &mut pix.as_mut(),
    );
    pix
}

/// 美化快捷预设；id/渐变端点与 `crate::beautify` 的预设一致。
pub const BEAUTIFY_PRESETS: [(&str, &str, [u8; 3], [u8; 3]); 6] = [
    (
        "paper",
        "settings.export.preset.paper",
        [0xF4, 0xF1, 0xEA],
        [0xF4, 0xF1, 0xEA],
    ),
    (
        "slate",
        "settings.export.preset.slate",
        [0x33, 0x41, 0x55],
        [0x33, 0x41, 0x55],
    ),
    (
        "ink",
        "settings.export.preset.ink",
        [0x0B, 0x12, 0x20],
        [0x0B, 0x12, 0x20],
    ),
    (
        "dawn",
        "settings.export.preset.dawn",
        [0xFD, 0xE6, 0x8A],
        [0xFB, 0x71, 0x85],
    ),
    (
        "ocean",
        "settings.export.preset.ocean",
        [0x38, 0xBD, 0xF8],
        [0x1E, 0x3A, 0x8A],
    ),
    (
        "dusk",
        "settings.export.preset.dusk",
        [0x31, 0x2E, 0x81],
        [0xF4, 0x72, 0xB6],
    ),
];

pub fn choice(ui: &mut Ui, label: &str, selected: bool, swatch: Option<Color32>) -> Response {
    let v = ui.visuals();
    let accent = v.hyperlink_color;
    let color = if selected { accent } else { v.text_color() };
    let galley =
        ui.painter()
            .layout_no_wrap(label.to_owned(), egui::FontId::proportional(13.0), color);
    let left = if swatch.is_some() { 28.0 } else { 10.0 };
    let (r, response) =
        ui.allocate_exact_size(vec2(galley.size().x + left + 10.0, 31.0), Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::selected(
            egui::accesskit::Role::RadioButton,
            ui.is_enabled(),
            selected,
            label,
        )
    });
    let v = ui.visuals();
    let fill = if selected {
        v.widgets.active.weak_bg_fill
    } else if response.hovered() {
        v.widgets.hovered.weak_bg_fill
    } else {
        v.extreme_bg_color
    };
    let stroke = if selected || response.has_focus() {
        Stroke::new(1.0, accent)
    } else {
        Stroke::NONE
    };
    ui.painter().rect(r, 7, fill, stroke, StrokeKind::Inside);
    if let Some(color) = swatch {
        ui.painter().circle(
            r.left_center() + vec2(15.0, 0.0),
            6.5,
            color,
            v.window_stroke,
        );
    }
    ui.painter().galley(
        r.left_center() + vec2(left, -0.5 * galley.size().y),
        galley,
        color,
    );
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

pub fn wash(ui: &Ui, rect: Rect, colors: [Color32; 4]) {
    let mut mesh = egui::Mesh::default();
    for (point, color) in [
        rect.left_top(),
        rect.right_top(),
        rect.right_bottom(),
        rect.left_bottom(),
    ]
    .into_iter()
    .zip(colors)
    {
        mesh.colored_vertex(point, color);
    }
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(0, 2, 3);
    ui.painter().add(mesh);
}

pub fn sidebar_wash(ui: &Ui) {
    let colors = if ui.visuals().dark_mode {
        [0x24282f, 0x252630, 0x24242b, 0x262831]
    } else {
        [0xe6f1f6, 0xedeff7, 0xedeef3, 0xe4e8f3]
    };
    wash(
        ui,
        ui.clip_rect(),
        colors.map(|c| Color32::from_rgb((c >> 16) as u8, (c >> 8) as u8, c as u8)),
    );
}

pub fn preference(ui: &mut Ui, icon: &str, label: &str, selected: bool, height: f32) -> Response {
    let (r, response) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::selected(
            egui::accesskit::Role::Button,
            ui.is_enabled(),
            selected,
            label,
        )
    });
    let v = ui.visuals();
    let fill = if selected {
        if v.dark_mode {
            Color32::from_white_alpha(34)
        } else {
            Color32::from_white_alpha(235)
        }
    } else if response.hovered() {
        Color32::from_white_alpha(if v.dark_mode { 15 } else { 118 })
    } else {
        Color32::TRANSPARENT
    };
    if selected {
        ui.painter().add(
            egui::epaint::RectShape::filled(
                r.translate(vec2(0.0, 1.0)),
                10,
                Color32::from_black_alpha(15),
            )
            .with_blur_width(5.0),
        );
    }
    let focus = if response.has_focus() {
        Stroke::new(1.0, v.hyperlink_color)
    } else {
        Stroke::NONE
    };
    ui.painter().rect(r, 10, fill, focus, StrokeKind::Inside);
    paint(
        ui,
        &format!("tile-{icon}"),
        r.left_center() + vec2(22.0, 0.0),
        Vec2::splat(23.0),
        Color32::WHITE,
    );
    ui.painter().text(
        r.left_center() + vec2(45.0, 0.0),
        egui::Align2::LEFT_CENTER,
        label,
        egui::FontId::proportional(14.0),
        v.text_color(),
    );
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

pub fn icon_button(ui: &mut Ui, icon: &str, label: &str) -> Response {
    icon_button_with_tip(ui, icon, label, label)
}

pub fn icon_button_with_tip(ui: &mut Ui, icon: &str, label: &str, tip: &str) -> Response {
    let (r, response) = ui.allocate_exact_size(Vec2::splat(30.0), Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::accesskit::Role::Button, ui.is_enabled(), label)
    });
    let v = ui.visuals();
    let active = response.hovered() || response.has_focus();
    if active || icon == "close" {
        let fill = if active {
            v.widgets.active.weak_bg_fill
        } else {
            v.panel_fill
        };
        ui.painter().rect_filled(
            if icon == "close" { r.shrink(3.0) } else { r },
            if icon == "close" { 12 } else { 8 },
            fill,
        );
    }
    paint(
        ui,
        icon,
        r.center(),
        Vec2::splat(if icon == "close" { 15.0 } else { 18.0 }),
        if active {
            v.hyperlink_color
        } else if icon == "close" {
            v.weak_text_color()
        } else {
            v.text_color()
        },
    );
    response
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text(tip)
}

pub fn search(ui: &mut Ui, id: Id, query: &mut String, hint: String, name: String) -> Response {
    let focus = ui.memory(|m| m.has_focus(id));
    let frame = Frame::new()
        .corner_radius(9)
        .fill(if ui.visuals().dark_mode {
            Color32::from_white_alpha(13)
        } else {
            Color32::from_black_alpha(10)
        })
        .stroke(if focus {
            Stroke::new(1.0, ui.visuals().hyperlink_color)
        } else {
            Stroke::new(1.0, Color32::TRANSPARENT)
        })
        .inner_margin(egui::Margin::symmetric(10, 5));
    let mut search = frame
        .show(ui, |ui| {
            ui.spacing_mut().interact_size.y = 20.0;
            ui.horizontal(|ui| {
                let (r, _) = ui.allocate_exact_size(Vec2::splat(16.0), Sense::hover());
                paint(
                    ui,
                    "search",
                    r.center(),
                    r.size(),
                    ui.visuals().weak_text_color(),
                );
                ui.add(
                    egui::TextEdit::singleline(query)
                        .id(id)
                        .frame(Frame::NONE)
                        .margin(0)
                        .hint_text(hint)
                        .desired_width(ui.available_width())
                        .font(egui::FontId::proportional(13.0)),
                )
            })
            .inner
        })
        .inner;
    if focus && ui.input(|i| i.key_pressed(egui::Key::Escape)) && !query.is_empty() {
        query.clear();
        search.mark_changed();
    }
    ui.ctx()
        .accesskit_node_builder(search.id, |node| node.set_label(name));
    search
}

/// A square tool inside a shared palette. Use a check mark in addition to color for multi-select.
pub fn tile(ui: &mut Ui, icon: &str, label: &str, selected: bool, navigation: bool) -> Response {
    let h = if navigation { 58.0 } else { 70.0 };
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), h), Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::selected(
            if navigation {
                egui::accesskit::Role::Button
            } else {
                egui::accesskit::Role::CheckBox
            },
            ui.is_enabled(),
            selected,
            label,
        )
    });
    let v = ui.visuals();
    let accent = v.hyperlink_color;
    let color = if selected && !navigation {
        accent
    } else {
        v.text_color()
    };
    let fill = if navigation && selected {
        v.window_fill
    } else if response.hovered() {
        v.widgets.hovered.weak_bg_fill
    } else {
        Color32::TRANSPARENT
    };
    let stroke = if response.has_focus() {
        Stroke::new(1.0, accent)
    } else {
        Stroke::NONE
    };
    ui.painter()
        .rect(rect, 10, fill, stroke, StrokeKind::Inside);
    let center = rect.center() - vec2(0.0, 10.0);
    if !navigation {
        let area = Rect::from_center_size(center, Vec2::splat(36.0));
        ui.painter().rect_filled(
            area,
            10,
            if selected {
                v.widgets.active.weak_bg_fill
            } else {
                v.extreme_bg_color
            },
        );
        if selected {
            let tick = area.right_bottom() - vec2(2.0, 2.0);
            ui.painter()
                .circle(tick, 7.0, accent, Stroke::new(1.6, v.window_fill));
            paint(
                ui,
                "check",
                tick,
                Vec2::splat(11.0),
                v.selection.stroke.color,
            );
        }
    }
    paint(
        ui,
        icon,
        center,
        Vec2::splat(if navigation { 25.0 } else { 20.0 }),
        if navigation {
            Color32::WHITE
        } else if selected {
            color
        } else {
            v.weak_text_color()
        },
    );
    let mut layout = egui::text::LayoutJob::simple_singleline(
        label.to_owned(),
        egui::FontId::proportional(12.0),
        color,
    );
    layout.wrap = egui::text::TextWrapping::truncate_at_width(rect.width().max(1.0));
    let text = ui.painter().layout_job(layout);
    if text.elided {
        response.clone().on_hover_text(label);
    }
    ui.painter().galley(
        rect.center() + vec2(-text.size().x / 2.0, if navigation { 6.0 } else { 14.0 }),
        text,
        color,
    );
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Unified actions for the document toolbar and empty-state links.
pub fn action(ui: &mut Ui, icon: &str, label: &str, primary: bool) -> Response {
    let v = ui.visuals();
    let fg = if primary {
        v.selection.stroke.color
    } else {
        v.text_color()
    };
    let galley =
        ui.painter()
            .layout_no_wrap(label.to_owned(), egui::FontId::proportional(13.5), fg);
    let width = galley.size().x + if primary { 55.0 } else { 42.0 };
    let (rect, response) = ui.allocate_exact_size(vec2(width, 32.0), Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::accesskit::Role::Button, ui.is_enabled(), label)
    });
    let v = ui.visuals();
    let active = response.hovered() || response.has_focus();
    let fill = if primary {
        if active {
            v.hyperlink_color.gamma_multiply(0.87)
        } else {
            v.hyperlink_color
        }
    } else if active {
        v.panel_fill
    } else {
        Color32::TRANSPARENT
    };
    ui.painter().rect_filled(rect, 9, fill);
    let start = rect.left_center() + vec2(if primary { 15.0 } else { 9.0 }, 0.0);
    let (symbol_x, text_x) = if icon == "down" {
        (galley.size().x + 14.0, 0.0)
    } else {
        (8.5, 23.0)
    };
    paint(ui, icon, start + vec2(symbol_x, 0.0), Vec2::splat(17.0), fg);
    ui.painter()
        .galley(start + vec2(text_x, -galley.size().y / 2.0), galley, fg);
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Keep the complete shortcut accessible even when the individual keys are drawn separately.
pub fn keycaps(ui: &mut Ui, label: &str, editable: bool) -> Response {
    let color = ui.visuals().text_color();
    let keys: Vec<_> = label
        .split('+')
        .map(|key| {
            ui.painter()
                .layout_no_wrap(key.to_owned(), egui::FontId::proportional(13.0), color)
        })
        .collect();
    let width = |key: &egui::Galley| (key.size().x + 14.0).max(27.0);
    let total = keys.iter().map(|key| width(key) + 4.0).sum::<f32>() - 4.0;
    if total > ui.available_width() {
        return if editable {
            ui.button(label)
        } else {
            ui.label(label)
        };
    }
    let (rect, response) = ui.allocate_exact_size(
        vec2(total, 32.0),
        if editable {
            Sense::click()
        } else {
            Sense::hover()
        },
    );
    response.widget_info(|| {
        egui::WidgetInfo::labeled(
            if editable {
                egui::accesskit::Role::Button
            } else {
                egui::accesskit::Role::Label
            },
            ui.is_enabled(),
            label,
        )
    });
    let v = ui.visuals();
    let highlight = editable && (response.hovered() || response.has_focus());
    let border = if highlight {
        Stroke::new(1.0, v.hyperlink_color)
    } else {
        v.window_stroke
    };
    let fill = if highlight {
        v.widgets.active.weak_bg_fill
    } else if v.dark_mode {
        Color32::from_gray(66)
    } else {
        Color32::from_rgb(250, 251, 253)
    };
    let mut x = rect.left();
    for key in keys {
        let cap = Rect::from_min_size(egui::pos2(x, rect.top() + 2.0), vec2(width(&key), 26.0));
        ui.painter()
            .rect_filled(cap.translate(vec2(0.0, 1.5)), 6, v.window_stroke.color);
        ui.painter().rect(cap, 6, fill, border, StrokeKind::Inside);
        ui.painter()
            .galley(cap.center() - key.size() * 0.5, key, color);
        x = cap.right() + 4.0;
    }
    if editable {
        response.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        response
    }
}

pub fn line_weight(ui: &mut Ui, label: &str, selected: bool, width: f32) -> Response {
    let (r, response) = ui.allocate_exact_size(vec2(30.0, 31.0), Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::selected(
            egui::accesskit::Role::RadioButton,
            ui.is_enabled(),
            selected,
            label,
        )
    });
    let v = ui.visuals();
    let fill = if selected {
        v.widgets.active.weak_bg_fill
    } else if response.hovered() {
        v.widgets.hovered.weak_bg_fill
    } else {
        v.extreme_bg_color
    };
    let border = if response.has_focus() {
        Stroke::new(1.0, v.hyperlink_color)
    } else {
        Stroke::NONE
    };
    ui.painter().rect(r, 7, fill, border, StrokeKind::Inside);
    ui.painter().rect_filled(
        Rect::from_center_size(r.center(), vec2(16.0, width)),
        3,
        if selected {
            v.hyperlink_color
        } else {
            v.text_color()
        },
    );
    response
        .on_hover_text(label)
        .on_hover_cursor(egui::CursorIcon::PointingHand)
}

pub fn accent_choice(ui: &mut Ui, label: &str, selected: bool, color: Color32) -> Response {
    let (r, response) = ui.allocate_exact_size(Vec2::splat(32.0), Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::selected(
            egui::accesskit::Role::RadioButton,
            ui.is_enabled(),
            selected,
            label,
        )
    });
    let v = ui.visuals();
    ui.painter().circle_filled(r.center(), 11.0, color);
    if selected || response.hovered() || response.has_focus() {
        ui.painter().circle_stroke(
            r.center(),
            14.0,
            Stroke::new(
                1.5,
                if response.has_focus() {
                    v.text_color()
                } else {
                    color
                },
            ),
        );
    }
    if selected {
        paint(
            ui,
            "check",
            r.center(),
            Vec2::splat(16.0),
            if v.dark_mode {
                Color32::BLACK
            } else {
                Color32::WHITE
            },
        );
    }
    response
        .on_hover_text(label)
        .on_hover_cursor(egui::CursorIcon::PointingHand)
}

pub fn theme_choice(
    ui: &mut Ui,
    label: &str,
    selected: bool,
    mode: super::theme::ThemeMode,
) -> Response {
    use super::theme::ThemeMode;
    let (r, response) = ui.allocate_exact_size(vec2(74.0, 66.0), Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::selected(
            egui::accesskit::Role::RadioButton,
            ui.is_enabled(),
            selected,
            label,
        )
    });
    let v = ui.visuals();
    let screen = Rect::from_min_size(r.min + vec2(5.0, 3.0), vec2(64.0, 39.0));
    for dark in [false, true] {
        if (mode == ThemeMode::Dark && !dark) || (mode == ThemeMode::Light && dark) {
            continue;
        }
        let mut clip = screen;
        if mode == ThemeMode::System {
            if dark {
                clip.min.x = screen.center().x;
            } else {
                clip.max.x = screen.center().x;
            }
        }
        let painter = ui.painter().with_clip_rect(ui.clip_rect().intersect(clip));
        painter.rect_filled(
            screen,
            5,
            if dark {
                Color32::from_rgb(64, 75, 126)
            } else {
                Color32::from_rgb(163, 202, 244)
            },
        );
        let window = screen.shrink2(vec2(8.0, 6.0));
        painter.rect_filled(
            window,
            3,
            if dark {
                Color32::from_gray(53)
            } else {
                Color32::WHITE
            },
        );
        painter.rect_filled(
            Rect::from_min_size(window.min + vec2(4.0, 4.0), vec2(14.0, 4.0)),
            2,
            v.hyperlink_color,
        );
        for y in [12.0, 18.0] {
            painter.rect_filled(
                Rect::from_min_size(window.min + vec2(4.0, y), vec2(36.0, 2.0)),
                1,
                if dark {
                    Color32::from_gray(105)
                } else {
                    Color32::from_gray(220)
                },
            );
        }
    }
    if selected || response.hovered() || response.has_focus() {
        ui.painter().rect_stroke(
            screen.expand(2.5),
            7,
            Stroke::new(
                2.0,
                if selected || response.has_focus() {
                    v.hyperlink_color
                } else {
                    v.weak_text_color()
                },
            ),
            StrokeKind::Middle,
        );
    }
    ui.painter().text(
        r.center_bottom(),
        egui::Align2::CENTER_BOTTOM,
        label,
        egui::FontId::proportional(12.5),
        if selected {
            v.hyperlink_color
        } else {
            v.text_color()
        },
    );
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

pub fn panel_title(ui: &mut Ui, icon: &str, label: String) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(22.0), Sense::hover());
    paint(
        ui,
        icon,
        rect.center(),
        rect.size(),
        ui.visuals().hyperlink_color,
    );
    ui.label(
        RichText::new(label)
            .size(17.0)
            .strong()
            .variation("wght", 625.0),
    );
}

pub fn result_header(ui: &mut Ui, icon: &str, title: String, close: String) -> bool {
    ui.spacing_mut().item_spacing.y = 10.0;
    ui.horizontal(|ui| {
        panel_title(ui, icon, title);
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            icon_button(ui, "close", &close).clicked()
        })
        .inner
    })
    .inner
}

pub fn results(ui: &mut Ui, render: impl FnOnce(&mut Ui)) {
    Frame::new()
        .fill(ui.visuals().panel_fill)
        .corner_radius(10)
        .inner_margin(10)
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 4.0;
            egui::ScrollArea::vertical()
                .auto_shrink([false, true])
                .max_height(ui.available_height().max(40.0))
                .show(ui, render);
        });
}
