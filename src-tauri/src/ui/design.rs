//! 原生面板共用的图标与交互控件。所有纹理按窗口的 egui 上下文缓存，
//! 配色全部经由 [`super::theme::Palette`] 令牌驱动，不含硬编码中性色或旧状态色。

use egui::{
    vec2, Color32, CornerRadius, Frame, Id, Pos2, Rect, Response, RichText, Sense, Stroke,
    StrokeKind, TextureHandle, Ui, Vec2,
};

use super::theme::{Palette, ThemeMode};

/// 语义徽标色调，映射到 `Palette` 中的语义前景/浅底色对。
#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BadgeTone {
    Neutral,
    Accent,
    Success,
    Warning,
    Danger,
    Favorite,
}

pub fn sheet(ui: &Ui) -> Frame {
    let palette = Palette::from_ui(ui);
    Frame::new()
        .fill(palette.card)
        .stroke(Stroke::new(1.0, palette.line))
        .corner_radius(14)
        .shadow(palette.card_shadow())
        .inner_margin(egui::Margin::symmetric(20, 15))
}

/// 现代悬浮工具岛 / 浮层胶囊容器（`elevated` 表面 + 清晰描边 + 悬浮阴影）。
#[allow(dead_code)]
pub fn floating_island(ui: &Ui) -> Frame {
    let palette = Palette::from_ui(ui);
    Frame::new()
        .fill(palette.elevated)
        .stroke(Stroke::new(1.0, palette.line_strong))
        .corner_radius(14)
        .shadow(palette.floating_shadow())
        .inner_margin(egui::Margin::symmetric(10, 7))
}

pub fn primary(ui: &Ui, text: String) -> egui::Button<'static> {
    let palette = Palette::from_ui(ui);
    egui::Button::new(
        RichText::new(text)
            .strong()
            .variation("wght", 625.0)
            .color(palette.on_accent),
    )
    .fill(palette.accent)
    .stroke(Stroke::NONE)
    .corner_radius(9)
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
    let palette = Palette::from_ui(ui);
    let hover_t = ui.ctx().animate_bool(response.id.with("hover"), response.hovered());
    let fill = if selected {
        palette.accent_soft
    } else if hover_t > 0.0 {
        Color32::TRANSPARENT.lerp_to_gamma(palette.hover, hover_t)
    } else {
        Color32::TRANSPARENT
    };
    let stroke = if response.has_focus() {
        Stroke::new(1.5, palette.accent)
    } else {
        Stroke::NONE
    };
    ui.painter().rect(r, 9, fill, stroke, StrokeKind::Inside);
    let text = if selected {
        palette.accent
    } else {
        palette.ink
    };
    let active = selected || response.hovered();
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
            if active { text } else { palette.muted },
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
        let palette = Palette::from_ui(ui);
        let fill = palette.line_strong.lerp_to_gamma(palette.accent, t);
        ui.painter().rect_filled(r, 10, fill);
        let knob = r.left_center() + vec2(10.0 + 14.0 * t, 0.0);
        ui.painter().circle_filled(
            knob + vec2(0.0, 0.8),
            8.7,
            Color32::from_black_alpha(palette.floating_shadow_alpha.min(36)),
        );
        ui.painter().circle_filled(knob, 8.0, palette.knob_fill());
        if response.has_focus() || response.hovered() {
            ui.painter().rect_stroke(
                r.expand(2.0),
                14,
                Stroke::new(1.0, palette.accent),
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
    let palette = Palette::from_ui(ui);
    let color = if selected {
        palette.accent
    } else {
        palette.ink
    };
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
    let fill = if selected {
        palette.accent_soft
    } else if response.hovered() {
        palette.hover
    } else {
        palette.bg
    };
    let stroke = if selected || response.has_focus() {
        Stroke::new(1.0, palette.accent)
    } else {
        Stroke::new(1.0, palette.line)
    };
    ui.painter().rect(r, 8, fill, stroke, StrokeKind::Inside);
    if let Some(swatch_color) = swatch {
        ui.painter().circle(
            r.left_center() + vec2(15.0, 0.0),
            6.5,
            swatch_color,
            Stroke::new(1.0, palette.line_strong),
        );
    }
    ui.painter().galley(
        r.left_center() + vec2(left, -0.5 * galley.size().y),
        galley,
        color,
    );
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// 胶囊筛选 / 分段芯片；可选在右侧展示数量微标。
#[allow(dead_code)]
pub fn pill_filter(
    ui: &mut Ui,
    label: &str,
    selected: bool,
    count: Option<usize>,
) -> Response {
    let palette = Palette::from_ui(ui);
    let fg = if selected {
        palette.accent
    } else {
        palette.ink
    };
    let label_galley =
        ui.painter()
            .layout_no_wrap(label.to_owned(), egui::FontId::proportional(13.0), fg);
    let count_galley = count.map(|value| {
        let count_color = if selected {
            palette.accent
        } else {
            palette.muted
        };
        ui.painter().layout_no_wrap(
            value.to_string(),
            egui::FontId::proportional(11.5),
            count_color,
        )
    });
    let count_width = count_galley
        .as_ref()
        .map_or(0.0, |g| g.size().x + 12.0 + 6.0);
    let width = label_galley.size().x + 24.0 + count_width;
    let height = 28.0;
    let (r, response) = ui.allocate_exact_size(vec2(width, height), Sense::click());
    let accessible = match count {
        Some(value) => format!("{label} ({value})"),
        None => label.to_owned(),
    };
    response.widget_info(|| {
        egui::WidgetInfo::selected(
            egui::accesskit::Role::RadioButton,
            ui.is_enabled(),
            selected,
            accessible.clone(),
        )
    });
    let hover_t = ui
        .ctx()
        .animate_bool(response.id.with("pill-hover"), response.hovered());
    let fill = if selected {
        palette.accent_soft
    } else {
        palette.card.lerp_to_gamma(palette.hover, hover_t)
    };
    let stroke = if selected || response.has_focus() {
        Stroke::new(1.0, palette.accent)
    } else {
        Stroke::new(1.0, palette.line)
    };
    ui.painter().rect(
        r,
        CornerRadius::same(14),
        fill,
        stroke,
        StrokeKind::Inside,
    );
    let label_pos = r.left_center() + vec2(12.0, -0.5 * label_galley.size().y);
    let after_label_x = label_pos.x + label_galley.size().x;
    ui.painter().galley(label_pos, label_galley, fg);
    if let Some(count_galley) = count_galley {
        let badge_w = count_galley.size().x + 12.0;
        let badge_rect = Rect::from_min_size(
            egui::pos2(after_label_x + 6.0, r.center().y - 9.0),
            vec2(badge_w, 18.0),
        );
        ui.painter().rect_filled(
            badge_rect,
            CornerRadius::same(9),
            if selected {
                palette.card
            } else {
                palette.panel
            },
        );
        let text_color = if selected {
            palette.accent
        } else {
            palette.muted
        };
        ui.painter().galley(
            badge_rect.center() - count_galley.size() * 0.5,
            count_galley,
            text_color,
        );
    }
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// 语义圆角状态徽标（用于模式、状态、快捷键冲突、贴图浮标等）。
#[allow(dead_code)]
pub fn status_badge(ui: &mut Ui, label: &str, tone: BadgeTone) -> Response {
    let palette = Palette::from_ui(ui);
    let (bg, fg, border) = match tone {
        BadgeTone::Neutral => (palette.panel, palette.muted, palette.line),
        BadgeTone::Accent => (
            palette.accent_soft,
            palette.accent,
            palette.accent.gamma_multiply(0.35),
        ),
        BadgeTone::Success => (
            palette.success_soft,
            palette.success,
            palette.success.gamma_multiply(0.35),
        ),
        BadgeTone::Warning => (
            palette.warning_soft,
            palette.warning,
            palette.warning.gamma_multiply(0.35),
        ),
        BadgeTone::Danger => (
            palette.danger_soft,
            palette.danger,
            palette.danger.gamma_multiply(0.35),
        ),
        BadgeTone::Favorite => (
            palette.favorite_soft,
            palette.favorite,
            palette.favorite.gamma_multiply(0.35),
        ),
    };
    let galley =
        ui.painter()
            .layout_no_wrap(label.to_owned(), egui::FontId::proportional(12.0), fg);
    let size = vec2(galley.size().x + 16.0, 22.0);
    let (rect, response) = ui.allocate_exact_size(size, Sense::hover());
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::accesskit::Role::Label, ui.is_enabled(), label)
    });
    ui.painter().rect(
        rect,
        CornerRadius::same(11),
        bg,
        Stroke::new(1.0, border),
        StrokeKind::Inside,
    );
    ui.painter()
        .galley(rect.center() - galley.size() * 0.5, galley, fg);
    response
}

/// 分段检视器 / 页签切换头；每项为 `(icon_slug, label)`，返回用户点击的索引。
#[allow(dead_code)]
pub fn inspector_tabs(ui: &mut Ui, tabs: &[(&str, &str)], active: usize) -> Option<usize> {
    if tabs.is_empty() {
        return None;
    }
    let palette = Palette::from_ui(ui);
    let mut clicked = None;
    let total_width = ui.available_width().max(tabs.len() as f32 * 48.0);
    let height = 34.0;
    let (outer, _) = ui.allocate_exact_size(vec2(total_width, height), Sense::hover());
    ui.painter().rect(
        outer,
        CornerRadius::same(10),
        palette.panel,
        Stroke::new(1.0, palette.line),
        StrokeKind::Inside,
    );
    let pad = 3.0;
    let inner = outer.shrink(pad);
    let seg_w = inner.width() / tabs.len() as f32;
    for (index, (icon, label)) in tabs.iter().enumerate() {
        let seg_rect = Rect::from_min_size(
            egui::pos2(inner.left() + seg_w * index as f32, inner.top()),
            vec2(seg_w, inner.height()),
        );
        let id = ui.scope_id().with(("inspector-tab", index, *label));
        let response = ui.interact(seg_rect, id, Sense::click());
        let is_active = index == active;
        response.widget_info(|| {
            egui::WidgetInfo::selected(
                egui::accesskit::Role::Tab,
                ui.is_enabled(),
                is_active,
                *label,
            )
        });
        let fill = if is_active {
            if palette.is_dark {
                palette.elevated
            } else {
                palette.card
            }
        } else if response.hovered() {
            palette.hover
        } else {
            Color32::TRANSPARENT
        };
        if is_active {
            ui.painter().add(
                egui::epaint::RectShape::filled(
                    seg_rect.translate(vec2(0.0, 1.0)),
                    7,
                    Color32::from_black_alpha(palette.shadow_alpha),
                )
                .with_blur_width(4.0),
            );
        }
        let stroke = if response.has_focus() {
            Stroke::new(1.5, palette.accent)
        } else if is_active {
            Stroke::new(1.0, palette.line)
        } else {
            Stroke::NONE
        };
        ui.painter()
            .rect(seg_rect, CornerRadius::same(7), fill, stroke, StrokeKind::Inside);

        let fg = if is_active || response.hovered() {
            palette.ink
        } else {
            palette.muted
        };
        let icon_color = if is_active { palette.accent } else { fg };
        let has_icon = !icon.is_empty();
        let icon_slot = if has_icon { 18.0 } else { 0.0 };
        let max_text_w = (seg_rect.width() - 12.0 - icon_slot).max(1.0);
        let mut job = egui::text::LayoutJob::simple_singleline(
            (*label).to_owned(),
            egui::FontId::proportional(13.0),
            fg,
        );
        job.wrap = egui::text::TextWrapping::truncate_at_width(max_text_w);
        let galley = ui.painter().layout_job(job);
        let content_w = icon_slot + galley.size().x;
        let start_x = seg_rect.center().x - content_w * 0.5;
        if has_icon {
            paint(
                ui,
                icon,
                egui::pos2(start_x + 7.5, seg_rect.center().y),
                Vec2::splat(15.0),
                icon_color,
            );
        }
        ui.painter().galley(
            egui::pos2(start_x + icon_slot, seg_rect.center().y - galley.size().y * 0.5),
            galley,
            fg,
        );
        let response = if response.hovered() {
            response.on_hover_cursor(egui::CursorIcon::PointingHand)
        } else {
            response
        };
        if response.clicked() {
            clicked = Some(index);
        }
    }
    clicked
}

/// 美化实时缩略画布（设置导出页与预览美化检视器共享）。
///
/// 几何比例直接调用 `crate::beautify::layout`，渐变端点与 `BEAUTIFY_PRESETS` 保持一致。
#[allow(dead_code)]
pub fn live_beautify_preview(
    ui: &mut Ui,
    options: &crate::beautify::BeautifyOptions,
    size: Vec2,
) -> Response {
    let palette = Palette::from_ui(ui);
    let sanitized = options.clone().sanitized();
    let (rect, response) = ui.allocate_exact_size(size, Sense::hover());
    let accessible = crate::i18n::t("settings.export.beautify_preview");
    response.widget_info(|| {
        egui::WidgetInfo::labeled(
            egui::accesskit::Role::Image,
            ui.is_enabled(),
            accessible.clone(),
        )
    });

    let (start_rgb, end_rgb) = BEAUTIFY_PRESETS
        .iter()
        .find(|(id, ..)| *id == sanitized.preset)
        .map(|(_, _, start, end)| (*start, *end))
        .unwrap_or((BEAUTIFY_PRESETS[0].2, BEAUTIFY_PRESETS[0].3));
    let start = Color32::from_rgb(start_rgb[0], start_rgb[1], start_rgb[2]);
    let end = Color32::from_rgb(end_rgb[0], end_rgb[1], end_rgb[2]);
    let mid = start.lerp_to_gamma(end, 0.5);

    // 渐变背景（与 `beautify::gradient_t` 一致：左上 start、右上/左下 mid、右下 end）
    let painter = ui.painter().with_clip_rect(ui.clip_rect().intersect(rect));
    let mut mesh = egui::Mesh::default();
    for (point, color) in [
        (rect.left_top(), start),
        (rect.right_top(), mid),
        (rect.right_bottom(), end),
        (rect.left_bottom(), mid),
    ] {
        mesh.colored_vertex(point, color);
    }
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(0, 2, 3);
    painter.add(mesh);

    // 以虚拟 320×200 截图按 beautify::layout 等比映射到预览卡片内
    const MOCK_W: u32 = 320;
    const MOCK_H: u32 = 200;
    let geom = crate::beautify::layout(MOCK_W, MOCK_H, &sanitized);
    let out_w = geom.output_width.max(1) as f32;
    let out_h = geom.output_height.max(1) as f32;
    let scale = (rect.width() / out_w).min(rect.height() / out_h);
    let stage_size = vec2(out_w * scale, out_h * scale);
    let stage_origin = rect.center() - stage_size * 0.5;
    let card_rect = Rect::from_min_size(
        stage_origin + vec2(geom.origin_x as f32 * scale, geom.origin_y as f32 * scale),
        vec2(MOCK_W as f32 * scale, MOCK_H as f32 * scale),
    );
    let corner = (geom.radius as f32 * scale)
        .min(card_rect.width() * 0.5)
        .min(card_rect.height() * 0.5);
    let corner_u8 = corner.round().clamp(0.0, 255.0) as u8;

    if sanitized.shadow && geom.shadow_margin > 0 {
        let dy = (geom.shadow_margin as f32 * scale * 0.22).max(1.5);
        let blur = (geom.shadow_margin as f32 * scale * 0.75).clamp(4.0, 24.0);
        painter.add(
            egui::epaint::RectShape::filled(
                card_rect.translate(vec2(0.0, dy)),
                CornerRadius::same(corner_u8),
                Color32::from_black_alpha(if palette.is_dark { 110 } else { 88 }),
            )
            .with_blur_width(blur),
        );
    }

    // 迷你示意窗口内容（完全使用 Palette 表面与语义色）
    let card_painter = ui
        .painter()
        .with_clip_rect(ui.clip_rect().intersect(card_rect));
    card_painter.rect(
        card_rect,
        CornerRadius::same(corner_u8),
        palette.card,
        Stroke::new(1.0, palette.line),
        StrokeKind::Inside,
    );
    let bar_h = (card_rect.height() * 0.22).clamp(10.0, 22.0);
    let dot_r = (bar_h * 0.16).clamp(1.6, 3.0);
    let dot_y = card_rect.top() + bar_h * 0.5;
    let dot_x0 = card_rect.left() + (card_rect.width() * 0.08).max(8.0);
    for (idx, dot_color) in [palette.danger, palette.warning, palette.success]
        .into_iter()
        .enumerate()
    {
        card_painter.circle_filled(
            egui::pos2(dot_x0 + idx as f32 * (dot_r * 3.1), dot_y),
            dot_r,
            dot_color,
        );
    }
    let body_x = card_rect.left() + (card_rect.width() * 0.08).max(8.0);
    let body_w = (card_rect.width() - (body_x - card_rect.left()) * 2.0).max(8.0);
    let accent_bar = Rect::from_min_size(
        egui::pos2(body_x, card_rect.top() + bar_h + 4.0),
        vec2(body_w * 0.42, (card_rect.height() * 0.11).clamp(4.0, 9.0)),
    );
    card_painter.rect_filled(accent_bar, CornerRadius::same(3), palette.accent);

    let line_h = (card_rect.height() * 0.075).clamp(3.0, 6.0);
    for (idx, ratio) in [0.86f32, 0.68, 0.52].into_iter().enumerate() {
        let y = accent_bar.bottom() + 6.0 + idx as f32 * (line_h + 5.0);
        if y + line_h > card_rect.bottom() - 6.0 {
            break;
        }
        let line_rect = Rect::from_min_size(egui::pos2(body_x, y), vec2(body_w * ratio, line_h));
        card_painter.rect_filled(line_rect, CornerRadius::same(2), palette.panel);
    }

    // 外框细腻描边收尾
    ui.painter().rect_stroke(
        rect,
        CornerRadius::same(10),
        Stroke::new(1.0, palette.line),
        StrokeKind::Inside,
    );
    response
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
    let palette = Palette::from_ui(ui);
    wash(ui, ui.clip_rect(), palette.sidebar_wash());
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
    let palette = Palette::from_ui(ui);
    let hover_t = ui
        .ctx()
        .animate_bool(response.id.with("pref-hover"), response.hovered());
    let fill = if selected {
        if palette.is_dark {
            palette.elevated
        } else {
            palette.card
        }
    } else if hover_t > 0.0 {
        Color32::TRANSPARENT.lerp_to_gamma(palette.hover, hover_t)
    } else {
        Color32::TRANSPARENT
    };
    if selected {
        ui.painter().add(
            egui::epaint::RectShape::filled(
                r.translate(vec2(0.0, 1.0)),
                10,
                Color32::from_black_alpha(palette.shadow_alpha),
            )
            .with_blur_width(5.0),
        );
    }
    let border = if response.has_focus() {
        Stroke::new(1.5, palette.accent)
    } else if selected {
        Stroke::new(1.0, palette.line)
    } else {
        Stroke::NONE
    };
    ui.painter().rect(r, 10, fill, border, StrokeKind::Inside);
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
        palette.ink,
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
    let palette = Palette::from_ui(ui);
    let active = response.hovered() || response.has_focus();
    let active_t = ui
        .ctx()
        .animate_bool(response.id.with("icon-active"), active);
    if active_t > 0.0 || icon == "close" {
        let base_fill = if icon == "close" {
            palette.panel
        } else {
            Color32::TRANSPARENT
        };
        let fill = base_fill.lerp_to_gamma(palette.accent_soft, active_t);
        ui.painter().rect_filled(
            if icon == "close" { r.shrink(3.0) } else { r },
            if icon == "close" { 12 } else { 8 },
            fill,
        );
    }
    if response.has_focus() {
        ui.painter().rect_stroke(
            r,
            if icon == "close" { 12 } else { 8 },
            Stroke::new(1.5, palette.accent),
            StrokeKind::Inside,
        );
    }
    paint(
        ui,
        icon,
        r.center(),
        Vec2::splat(if icon == "close" { 15.0 } else { 18.0 }),
        if active {
            palette.accent
        } else if icon == "close" {
            palette.muted
        } else {
            palette.ink
        },
    );
    response
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text(tip)
}

pub fn search(ui: &mut Ui, id: Id, query: &mut String, hint: String, name: String) -> Response {
    let palette = Palette::from_ui(ui);
    let focus = ui.memory(|m| m.has_focus(id));
    let frame = Frame::new()
        .corner_radius(9)
        .fill(palette.card)
        .stroke(if focus {
            Stroke::new(1.5, palette.accent)
        } else {
            Stroke::new(1.0, palette.line)
        })
        .inner_margin(egui::Margin::symmetric(10, 5));
    let mut search = frame
        .show(ui, |ui| {
            ui.spacing_mut().interact_size.y = 20.0;
            ui.horizontal(|ui| {
                let (r, _) = ui.allocate_exact_size(Vec2::splat(16.0), Sense::hover());
                paint(ui, "search", r.center(), r.size(), palette.muted);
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
    let palette = Palette::from_ui(ui);
    let color = if selected && !navigation {
        palette.accent
    } else {
        palette.ink
    };
    let fill = if navigation && selected {
        if palette.is_dark {
            palette.elevated
        } else {
            palette.card
        }
    } else if response.hovered() {
        palette.hover
    } else {
        Color32::TRANSPARENT
    };
    let stroke = if response.has_focus() {
        Stroke::new(1.5, palette.accent)
    } else if navigation && selected {
        Stroke::new(1.0, palette.line)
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
                palette.accent_soft
            } else {
                palette.bg
            },
        );
        if selected {
            let tick = area.right_bottom() - vec2(2.0, 2.0);
            ui.painter()
                .circle(tick, 7.0, palette.accent, Stroke::new(1.6, palette.card));
            paint(ui, "check", tick, Vec2::splat(11.0), palette.on_accent);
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
            palette.muted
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
    let palette = Palette::from_ui(ui);
    let fg = if primary {
        palette.on_accent
    } else {
        palette.ink
    };
    let galley =
        ui.painter()
            .layout_no_wrap(label.to_owned(), egui::FontId::proportional(13.5), fg);
    let width = galley.size().x + if primary { 55.0 } else { 42.0 };
    let (rect, response) = ui.allocate_exact_size(vec2(width, 32.0), Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::accesskit::Role::Button, ui.is_enabled(), label)
    });
    let active = response.hovered() || response.has_focus();
    let fill = if primary {
        if active {
            palette.accent.gamma_multiply(0.88)
        } else {
            palette.accent
        }
    } else if active {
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
        .rect(rect, 9, fill, stroke, StrokeKind::Inside);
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
    let palette = Palette::from_ui(ui);
    let color = palette.ink;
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
    let highlight = editable && (response.hovered() || response.has_focus());
    let border = if highlight {
        Stroke::new(1.0, palette.accent)
    } else {
        Stroke::new(1.0, palette.line_strong)
    };
    let fill = if highlight {
        palette.accent_soft
    } else {
        palette.elevated
    };
    let mut x = rect.left();
    for key in keys {
        let cap = Rect::from_min_size(egui::pos2(x, rect.top() + 2.0), vec2(width(&key), 26.0));
        ui.painter()
            .rect_filled(cap.translate(vec2(0.0, 1.5)), 7, palette.line);
        ui.painter().rect(cap, 7, fill, border, StrokeKind::Inside);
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
    let palette = Palette::from_ui(ui);
    let fill = if selected {
        palette.accent_soft
    } else if response.hovered() {
        palette.hover
    } else {
        palette.bg
    };
    let border = if selected || response.has_focus() {
        Stroke::new(1.0, palette.accent)
    } else {
        Stroke::new(1.0, palette.line)
    };
    ui.painter().rect(r, 8, fill, border, StrokeKind::Inside);
    ui.painter().rect_filled(
        Rect::from_center_size(r.center(), vec2(16.0, width)),
        3,
        if selected {
            palette.accent
        } else {
            palette.ink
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
    let palette = Palette::from_ui(ui);
    ui.painter().circle_filled(r.center(), 11.0, color);
    if selected || response.hovered() || response.has_focus() {
        ui.painter().circle_stroke(
            r.center(),
            14.0,
            Stroke::new(
                1.5,
                if response.has_focus() {
                    palette.ink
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
            Vec2::splat(15.0),
            Palette::on_accent_for(color, palette.is_dark),
        );
    }
    response
        .on_hover_text(label)
        .on_hover_cursor(egui::CursorIcon::PointingHand)
}

pub fn theme_choice(ui: &mut Ui, label: &str, selected: bool, mode: ThemeMode) -> Response {
    let (r, response) = ui.allocate_exact_size(vec2(74.0, 66.0), Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::selected(
            egui::accesskit::Role::RadioButton,
            ui.is_enabled(),
            selected,
            label,
        )
    });
    let palette = Palette::from_ui(ui);
    let active_accent = palette.active_accent();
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
        let sample = Palette::new(active_accent, dark);
        let painter = ui.painter().with_clip_rect(ui.clip_rect().intersect(clip));
        painter.rect_filled(screen, 6, sample.panel);
        let window = screen.shrink2(vec2(7.0, 6.0));
        painter.rect(
            window,
            4,
            sample.card,
            Stroke::new(0.8, sample.line_strong),
            StrokeKind::Inside,
        );
        painter.rect_filled(
            Rect::from_min_size(window.min + vec2(4.0, 4.0), vec2(15.0, 4.0)),
            2,
            sample.accent,
        );
        for (y, width) in [(12.0, 36.0), (18.0, 26.0)] {
            painter.rect_filled(
                Rect::from_min_size(window.min + vec2(4.0, y), vec2(width, 2.5)),
                1,
                sample.line_strong,
            );
        }
    }
    ui.painter().rect_stroke(
        screen,
        6,
        Stroke::new(1.0, palette.line),
        StrokeKind::Inside,
    );
    if selected || response.hovered() || response.has_focus() {
        ui.painter().rect_stroke(
            screen.expand(2.5),
            8,
            Stroke::new(
                2.0,
                if selected || response.has_focus() {
                    palette.accent
                } else {
                    palette.muted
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
            palette.accent
        } else {
            palette.ink
        },
    );
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

pub fn panel_title(ui: &mut Ui, icon: &str, label: String) {
    let palette = Palette::from_ui(ui);
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(22.0), Sense::hover());
    paint(ui, icon, rect.center(), rect.size(), palette.accent);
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
    let palette = Palette::from_ui(ui);
    Frame::new()
        .fill(palette.panel)
        .stroke(Stroke::new(1.0, palette.line))
        .corner_radius(12)
        .inner_margin(10)
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 4.0;
            egui::ScrollArea::vertical()
                .auto_shrink([false, true])
                .max_height(ui.available_height().max(40.0))
                .show(ui, render);
        });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::beautify::BeautifyOptions;
    use crate::ui::theme::{Accent, Theme};
    use egui_kittest::kittest::Queryable;
    use egui_kittest::Harness;

    #[test]
    fn floating_island_uses_elevated_surface_and_floating_shadow() {
        for dark in [false, true] {
            let palette = Palette::new(Accent::Cobalt, dark);
            let ctx = egui::Context::default();
            Theme::with(
                if dark {
                    ThemeMode::Dark
                } else {
                    ThemeMode::Light
                },
                Accent::Cobalt,
            )
            .apply(&ctx, dark);
            let mut captured = None;
            let mut output = ctx.run_ui(Default::default(), |ui| {
                captured = Some(floating_island(ui));
            });
            output.textures_delta.clear();
            let frame = captured.expect("floating_island frame");
            assert_eq!(frame.fill, palette.elevated);
            assert_eq!(frame.stroke.color, palette.line_strong);
            assert_eq!(frame.shadow.color.a(), palette.floating_shadow_alpha);
        }
    }

    #[test]
    fn pill_filter_status_badge_and_live_beautify_preview_expose_accessible_nodes() {
        let selected = std::cell::Cell::new(false);
        let options = BeautifyOptions {
            preset: "ocean".into(),
            padding: 36,
            radius: 18,
            shadow: true,
        };
        let mut fonts_installed = false;
        let mut harness = Harness::builder()
            .with_size(vec2(480.0, 320.0))
            .build_ui(|ui| {
                if !fonts_installed {
                    crate::ui::fonts::install(ui.ctx());
                    fonts_installed = true;
                }
                Theme::with(ThemeMode::Dark, Accent::Jade).apply(ui.ctx(), true);
                floating_island(ui).show(ui, |ui| {
                    if pill_filter(ui, "收藏", selected.get(), Some(12)).clicked() {
                        selected.set(!selected.get());
                    }
                    status_badge(ui, "录制中", BadgeTone::Danger);
                    live_beautify_preview(ui, &options, vec2(220.0, 128.0));
                });
            });
        harness.run();
        assert!(harness.query_by_label("收藏 (12)").is_some());
        assert!(harness.query_by_label("录制中").is_some());
        harness.get_by_label("收藏 (12)").click();
        harness.run();
        assert!(selected.get());
    }

    #[test]
    fn inspector_tabs_switches_active_index_on_click() {
        let active = std::cell::Cell::new(0usize);
        let mut fonts_installed = false;
        let mut harness = Harness::builder()
            .with_size(vec2(360.0, 120.0))
            .build_ui(|ui| {
                if !fonts_installed {
                    crate::ui::fonts::install(ui.ctx());
                    fonts_installed = true;
                }
                Theme::with(ThemeMode::Light, Accent::Iris).apply(ui.ctx(), false);
                if let Some(next) = inspector_tabs(
                    ui,
                    &[("magic", "美化"), ("ocr", "取字"), ("qr", "二维码")],
                    active.get(),
                ) {
                    active.set(next);
                }
            });
        harness.run();
        harness.get_by_label("取字").click();
        harness.run();
        assert_eq!(active.get(), 1);
        harness.get_by_label("二维码").click();
        harness.run();
        assert_eq!(active.get(), 2);
    }

    #[test]
    fn accent_choice_and_theme_choice_render_for_every_accent_in_light_and_dark() {
        for dark in [false, true] {
            for accent in Accent::ALL {
                let palette = Palette::new(accent, dark);
                let mut harness = Harness::builder()
                    .with_size(vec2(320.0, 160.0))
                    .build_ui(|ui| {
                        Theme::with(
                            if dark {
                                ThemeMode::Dark
                            } else {
                                ThemeMode::Light
                            },
                            accent,
                        )
                        .apply(ui.ctx(), dark);
                        ui.horizontal(|ui| {
                            accent_choice(ui, "accent", true, palette.accent);
                            theme_choice(ui, "theme", true, ThemeMode::System);
                        });
                    });
                harness.run();
                assert!(harness.query_by_label("accent").is_some());
                assert!(harness.query_by_label("theme").is_some());
            }
        }
    }
}
