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
        .stroke(Stroke::NONE)
        .corner_radius(14)
        .shadow(egui::epaint::Shadow::NONE)
        .inner_margin(egui::Margin::symmetric(20, 16))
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

/// 主操作按钮（Primary CTA），具备悬停、按下与键盘聚焦反馈。
pub struct PrimaryButton {
    text: String,
    min_size: Vec2,
    corner_radius: u8,
}

impl PrimaryButton {
    pub fn min_size(mut self, min_size: Vec2) -> Self {
        self.min_size = min_size;
        self
    }

    #[allow(dead_code)]
    pub fn corner_radius(mut self, corner_radius: u8) -> Self {
        self.corner_radius = corner_radius;
        self
    }
}

impl egui::Widget for PrimaryButton {
    fn ui(self, ui: &mut Ui) -> Response {
        let palette = Palette::from_ui(ui);
        let enabled = ui.is_enabled();
        let fg = if enabled {
            palette.on_accent
        } else {
            palette.on_accent.gamma_multiply(0.75)
        };
        let widget_text: egui::WidgetText = RichText::new(&self.text)
            .strong()
            .variation("wght", 625.0)
            .color(fg)
            .into();
        let galley = widget_text.into_galley(
            ui,
            Some(egui::TextWrapMode::Extend),
            f32::INFINITY,
            egui::TextStyle::Button,
        );
        let desired = vec2(
            (galley.size().x + 28.0).max(self.min_size.x),
            (galley.size().y + 12.0).max(self.min_size.y),
        );
        let (rect, response) = ui.allocate_exact_size(desired, Sense::click());
        response.widget_info(|| {
            egui::WidgetInfo::labeled(egui::accesskit::Role::Button, enabled, &self.text)
        });
        let hover_t = ui.ctx().animate_bool(
            response.id.with("primary-hover"),
            enabled && response.hovered(),
        );
        let pressed = enabled && response.is_pointer_button_down_on();
        let fill = if !enabled {
            palette.accent.gamma_multiply(0.45)
        } else if pressed {
            palette.accent_active()
        } else if hover_t > 0.0 {
            palette.accent.lerp_to_gamma(palette.accent_hover(), hover_t)
        } else {
            palette.accent
        };
        ui.painter().rect_filled(rect, self.corner_radius, fill);
        if enabled && response.has_focus() {
            ui.painter().rect_stroke(
                rect.expand(2.0),
                self.corner_radius.saturating_add(2),
                Stroke::new(1.5, palette.accent),
                StrokeKind::Outside,
            );
        }
        ui.painter()
            .galley(rect.center() - galley.size() * 0.5, galley, fg);
        if enabled {
            response.on_hover_cursor(egui::CursorIcon::PointingHand)
        } else {
            response
        }
    }
}

pub fn primary(_ui: &Ui, text: String) -> PrimaryButton {
    PrimaryButton {
        text,
        min_size: vec2(86.0, 34.0),
        corner_radius: 9,
    }
}

fn artwork(ui: &Ui, name: &str, width: u32, height: u32) -> TextureHandle {
    let width = width.max(1);
    let height = height.max(1);
    let id = Id::unique(("cropmark-art", name, width, height));
    if let Some(handle) = ui.ctx().data(|data| data.get_temp::<TextureHandle>(id)) {
        return handle;
    }
    let image = if let Some(symbol) = super::icons::Icon::from_slug(name) {
        super::icons::icon_image(symbol, width)
    } else {
        let svg = match name {
            "guide-scene" => include_str!("../../assets/guide-scene.svg"),
            "brand" => include_str!("../../assets/icons/brand.svg"),
            "landscape" => include_str!("../../assets/icons/landscape.svg"),
            _ => super::icons::tile_source(name)
                .unwrap_or_else(|| panic!("missing UI symbol {name}")),
        };
        let pix = raster_svg_size(svg, width, height);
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
    let scale = ui.ctx().pixels_per_point().max(0.5);
    let (rect, px_w, px_h) = if super::icons::Icon::from_slug(name).is_some() {
        let edge = (size.x * scale).round().clamp(1.0, 128.0);
        let origin = center * scale - Vec2::splat(edge * 0.5);
        let rect = Rect::from_min_size(
            egui::pos2(origin.x.round(), origin.y.round()) / scale,
            Vec2::splat(edge / scale),
        );
        (rect, edge as u32, edge as u32)
    } else {
        let w = (size.x * scale).round().clamp(1.0, 1024.0);
        let h = (size.y * scale).round().clamp(1.0, 1024.0);
        let origin = center * scale - vec2(w * 0.5, h * 0.5);
        let rect = Rect::from_min_size(
            egui::pos2(origin.x.round(), origin.y.round()) / scale,
            vec2(w / scale, h / scale),
        );
        (rect, w as u32, h as u32)
    };
    ui.painter().image(
        artwork(ui, name, px_w, px_h).id(),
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
    nav_with_shortcut(ui, icon, label, None, selected, height)
}

/// 带可选右侧快捷键提示的导航/菜单行：先预留快捷键宽度再截断左侧标签，避免文字重叠。
pub fn nav_with_shortcut(
    ui: &mut Ui,
    icon: &str,
    label: &str,
    shortcut: Option<&str>,
    selected: bool,
    height: f32,
) -> Response {
    let (r, response) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::click());
    let enabled = ui.is_enabled();
    response.widget_info(|| {
        egui::WidgetInfo::selected(egui::accesskit::Role::Button, enabled, selected, label)
    });
    let palette = Palette::from_ui(ui);
    let hover_t = ui
        .ctx()
        .animate_bool(response.id.with("hover"), enabled && response.hovered());
    let fill = if selected {
        palette.accent_soft
    } else if hover_t > 0.0 {
        Color32::TRANSPARENT.lerp_to_gamma(palette.hover, hover_t)
    } else {
        Color32::TRANSPARENT
    };
    let stroke = if enabled && response.has_focus() {
        Stroke::new(1.5, palette.accent)
    } else {
        Stroke::NONE
    };
    ui.painter().rect(r, 9, fill, stroke, StrokeKind::Inside);
    let text = if !enabled {
        palette.muted.gamma_multiply(0.65)
    } else if selected {
        palette.accent
    } else {
        palette.ink
    };
    let active = enabled && (selected || response.hovered());
    if r.width() < 70.0 && !icon.is_empty() {
        paint(ui, icon, r.center(), Vec2::splat(19.0), text);
        return if enabled {
            response.on_hover_cursor(egui::CursorIcon::PointingHand)
        } else {
            response
        };
    }
    let start = if icon.is_empty() { 14.0 } else { 40.0 };
    if !icon.is_empty() {
        paint(
            ui,
            icon,
            r.left_center() + vec2(21.0, 0.0),
            Vec2::splat(18.0),
            if !enabled {
                palette.muted.gamma_multiply(0.55)
            } else if active {
                text
            } else {
                palette.muted
            },
        );
    }
    let shortcut = shortcut.map(str::trim).filter(|s| !s.is_empty());
    let shortcut_color = if enabled {
        palette.muted
    } else {
        palette.muted.gamma_multiply(0.55)
    };
    let shortcut_galley = shortcut.map(|hint| {
        ui.painter()
            .layout_no_wrap(hint.to_owned(), egui::FontId::proportional(11.5), shortcut_color)
    });
    let right_reserve = shortcut_galley
        .as_ref()
        .map(|galley| galley.size().x + 18.0)
        .unwrap_or(6.0);
    let mut layout = egui::text::LayoutJob::simple_singleline(
        label.to_owned(),
        egui::FontId::proportional(14.0),
        text,
    );
    layout.wrap = egui::text::TextWrapping::truncate_at_width(
        (r.width() - start - right_reserve).max(1.0),
    );
    let galley = ui.painter().layout_job(layout);
    let response = if galley.elided {
        response.on_hover_text(label)
    } else {
        response
    };
    ui.painter().galley(
        r.left_center() + vec2(start, -galley.size().y * 0.5),
        galley,
        text,
    );
    if let Some(hint_galley) = shortcut_galley {
        ui.painter().galley(
            r.right_center() + vec2(-10.0 - hint_galley.size().x, -hint_galley.size().y * 0.5),
            hint_galley,
            shortcut_color,
        );
    }
    if enabled {
        response.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        response
    }
}

pub fn toggle(value: &mut bool) -> impl egui::Widget + '_ {
    toggle_labeled(value, "")
}

/// 带可读无障碍名称的自绘开关控件（AccessKit `CheckBox` + 选中状态语义）。
pub fn toggle_labeled<'a>(value: &'a mut bool, label: &'a str) -> impl egui::Widget + 'a {
    move |ui: &mut Ui| {
        let (r, mut response) = ui.allocate_exact_size(vec2(34.0, 20.0), Sense::click());
        if response.clicked() {
            *value = !*value;
            response.mark_changed();
        }
        response.widget_info(|| {
            egui::WidgetInfo::selected(
                egui::accesskit::Role::CheckBox,
                ui.is_enabled(),
                *value,
                label,
            )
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

fn raster_svg_size(svg: &str, target_width: u32, target_height: u32) -> resvg::tiny_skia::Pixmap {
    let tree =
        resvg::usvg::Tree::from_str(svg, &Default::default(), &resvg::usvg::Resolvers::default())
            .expect("bundled svg");
    let src = tree.size();
    let width = target_width.max(1);
    let height = target_height.max(1);
    let sx = width as f32 / src.width().max(1.0);
    let sy = height as f32 / src.height().max(1.0);
    let mut pix = resvg::tiny_skia::Pixmap::new(width, height).unwrap();
    resvg::render(
        &tree,
        resvg::tiny_skia::Transform::from_scale(sx, sy),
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
    let enabled = ui.is_enabled();
    let color = if !enabled {
        palette.muted.gamma_multiply(0.65)
    } else if selected {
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
            enabled,
            selected,
            label,
        )
    });
    let fill = if selected {
        palette.accent_soft
    } else if enabled && response.hovered() {
        palette.hover
    } else {
        Color32::TRANSPARENT
    };
    let stroke = if enabled && response.has_focus() {
        Stroke::new(1.5, palette.accent)
    } else {
        Stroke::NONE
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
    if enabled {
        response.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        response
    }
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
        palette.on_accent
    } else {
        palette.muted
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
        palette.accent
    } else {
        Color32::TRANSPARENT.lerp_to_gamma(palette.hover, hover_t)
    };
    let stroke = if response.has_focus() {
        Stroke::new(1.5, palette.ink)
    } else {
        Stroke::NONE
    };
    ui.painter().rect(r, 8, fill, stroke, StrokeKind::Inside);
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
    segmented_tabs(ui, tabs, Some(active))
        .iter()
        .position(Response::clicked)
}

pub fn segmented_tabs(ui: &mut Ui, tabs: &[(&str, &str)], active: Option<usize>) -> Vec<Response> {
    let mut responses = Vec::with_capacity(tabs.len());
    if tabs.is_empty() {
        return responses;
    }
    let palette = Palette::from_ui(ui);
    let total_width = ui.available_width().max(tabs.len() as f32 * 48.0);
    let (outer, outer_response) = ui.allocate_exact_size(vec2(total_width, 38.0), Sense::hover());
    ui.painter().line_segment(
        [outer.left_bottom(), outer.right_bottom()],
        Stroke::new(1.0, palette.line),
    );
    let inner = outer.shrink2(vec2(0.0, 2.0));
    let seg_w = inner.width() / tabs.len() as f32;
    for (index, (icon, label)) in tabs.iter().enumerate() {
        let seg_rect = Rect::from_min_size(
            egui::pos2(inner.left() + seg_w * index as f32, inner.top()),
            vec2(seg_w, inner.height()),
        );
        let id = outer_response.id.with(("inspector-tab", index));
        let response = ui.interact(seg_rect, id, Sense::click());
        let is_active = Some(index) == active;
        response.widget_info(|| {
            egui::WidgetInfo::selected(
                egui::accesskit::Role::Tab,
                ui.is_enabled(),
                is_active,
                *label,
            )
        });
        if response.hovered() || response.has_focus() {
            ui.painter()
                .rect_filled(seg_rect.shrink(2.0), 8, palette.hover);
        }
        if response.has_focus() {
            ui.painter().rect_stroke(
                seg_rect.shrink(1.0),
                8,
                Stroke::new(1.5, palette.accent),
                StrokeKind::Inside,
            );
        }
        if is_active {
            let base = egui::pos2(seg_rect.center().x, outer.bottom() - 0.5);
            ui.painter().rect_filled(
                Rect::from_center_size(base, vec2(seg_w - 10.0, 3.0)),
                2,
                palette.accent,
            );
        }
        let fg = if is_active {
            palette.accent
        } else if response.hovered() {
            palette.ink
        } else {
            palette.muted
        };
        let icon_color = fg;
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
        let response = if galley.elided {
            response.on_hover_text(*label)
        } else {
            response
        };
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
        responses.push(response);
    }
    responses
}

const BEAUTIFY_PREVIEW_OUTER_RADIUS: f32 = 10.0;

struct BeautifyPreviewShadow {
    rect: Rect,
    corner: f32,
    blur: f32,
}

struct BeautifyPreviewGeometry {
    outer_radius: f32,
    bg_rect: Rect,
    bg_radius: f32,
    card_rect: Rect,
    card_corner_u8: u8,
    shadow: Option<BeautifyPreviewShadow>,
    dots: [Option<(Pos2, f32)>; 3],
    accent_bar: Option<Rect>,
    body_lines: Vec<Rect>,
}

/// 构造圆角凸多边形渐变 `Mesh`，各顶点按 `(tx + ty) * 0.5` 与 `beautify::gradient_t` 一致插值。
fn rounded_gradient_mesh(rect: Rect, radius: f32, start: Color32, end: Color32) -> egui::Mesh {
    let mut mesh = egui::Mesh::default();
    if rect.width() <= 0.0 || rect.height() <= 0.0 {
        return mesh;
    }
    let radius = radius.clamp(0.0, (rect.width() * 0.5).min(rect.height() * 0.5));
    let color_at = |point: Pos2| -> Color32 {
        let tx = ((point.x - rect.left()) / rect.width()).clamp(0.0, 1.0);
        let ty = ((point.y - rect.top()) / rect.height()).clamp(0.0, 1.0);
        start.lerp_to_gamma(end, (tx + ty) * 0.5)
    };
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
        return mesh;
    }

    const ARC_STEPS: usize = 8;
    let center = rect.center();
    mesh.colored_vertex(center, color_at(center));

    let corners = [
        (
            egui::pos2(rect.left() + radius, rect.top() + radius),
            std::f32::consts::PI,
            1.5 * std::f32::consts::PI,
        ),
        (
            egui::pos2(rect.right() - radius, rect.top() + radius),
            -0.5 * std::f32::consts::PI,
            0.0,
        ),
        (
            egui::pos2(rect.right() - radius, rect.bottom() - radius),
            0.0,
            0.5 * std::f32::consts::PI,
        ),
        (
            egui::pos2(rect.left() + radius, rect.bottom() - radius),
            0.5 * std::f32::consts::PI,
            std::f32::consts::PI,
        ),
    ];

    let mut perimeter: Vec<Pos2> = Vec::with_capacity(4 * (ARC_STEPS + 1));
    for (arc_center, start_angle, end_angle) in corners {
        for step in 0..=ARC_STEPS {
            let frac = step as f32 / ARC_STEPS as f32;
            let angle = start_angle + (end_angle - start_angle) * frac;
            let point = egui::pos2(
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
    mesh
}

fn beautify_preview_geometry(
    rect: Rect,
    sanitized: &crate::beautify::BeautifyOptions,
) -> BeautifyPreviewGeometry {
    let outer_radius = BEAUTIFY_PREVIEW_OUTER_RADIUS
        .min(rect.width() * 0.5)
        .min(rect.height() * 0.5)
        .max(0.0);
    // 渐变背景内缩 0.5px 对齐 1px Inside 描边中线，避免尖角或未抗锯齿边缘外溢。
    let (bg_rect, bg_radius) = if rect.width() > 1.0 && rect.height() > 1.0 {
        (rect.shrink(0.5), (outer_radius - 0.5).max(0.0))
    } else {
        (rect, outer_radius)
    };

    // 以虚拟 320×200 截图按 beautify::layout 等比映射到预览卡片内
    const MOCK_W: u32 = 320;
    const MOCK_H: u32 = 200;
    let geom = crate::beautify::layout(MOCK_W, MOCK_H, sanitized);
    let out_w = geom.output_width.max(1) as f32;
    let out_h = geom.output_height.max(1) as f32;
    let scale = (rect.width() / out_w).min(rect.height() / out_h).max(0.0);
    let stage_size = vec2(out_w * scale, out_h * scale);
    let stage_origin = rect.center() - stage_size * 0.5;
    let card_rect = Rect::from_min_size(
        stage_origin + vec2(geom.card_x as f32 * scale, geom.card_y as f32 * scale),
        vec2(geom.card_width as f32 * scale, geom.card_height as f32 * scale),
    );
    let max_card_corner = (card_rect.width() * 0.5).min(card_rect.height() * 0.5);
    let card_margin_x = (card_rect.left() - rect.left())
        .min(rect.right() - card_rect.right())
        .max(0.0);
    let card_margin_y = (card_rect.top() - rect.top())
        .min(rect.bottom() - card_rect.bottom())
        .max(0.0);
    let min_card_corner = (outer_radius - card_margin_x)
        .min(outer_radius - card_margin_y)
        .max(0.0);
    let card_corner = (geom.radius as f32 * scale)
        .max(min_card_corner.ceil())
        .min(max_card_corner);
    let card_corner_u8 = card_corner.round().clamp(0.0, 255.0) as u8;
    let effective_card_corner = f32::from(card_corner_u8).min(max_card_corner);

    let shadow = if sanitized.shadow && geom.shadow_margin > 0 {
        let avail_x = (card_rect.left() - rect.left())
            .min(rect.right() - card_rect.right())
            .max(0.0);
        let avail_top = (card_rect.top() - rect.top()).max(0.0);
        let avail_bottom = (rect.bottom() - card_rect.bottom()).max(0.0);
        let shadow_space = (geom.shadow_margin as f32 * scale).min(avail_bottom);
        let dy = (shadow_space * 0.22).min(avail_bottom * 0.4);
        let max_half_blur = avail_x
            .min(avail_top + dy)
            .min((avail_bottom - dy).max(0.0));
        let blur = (geom.shadow_margin as f32 * scale * 0.75)
            .min(max_half_blur * 2.0)
            .clamp(0.0, 24.0);
        let shadow_rect = card_rect.translate(vec2(0.0, dy));
        let half_blur = blur * 0.5;
        let s_mx = (shadow_rect.left() - half_blur - rect.left())
            .min(rect.right() - (shadow_rect.right() + half_blur))
            .max(0.0);
        let s_my = (shadow_rect.top() - half_blur - rect.top())
            .min(rect.bottom() - (shadow_rect.bottom() + half_blur))
            .max(0.0);
        let min_shadow_corner = (outer_radius - s_mx).min(outer_radius - s_my).max(0.0);
        let shadow_corner = effective_card_corner
            .max(min_shadow_corner.ceil())
            .min(shadow_rect.width() * 0.5)
            .min(shadow_rect.height() * 0.5);
        (blur > 0.0).then_some(BeautifyPreviewShadow {
            rect: shadow_rect,
            corner: shadow_corner,
            blur,
        })
    } else {
        None
    };

    // 圆角安全内边距：1 - 1/sqrt(2) ≈ 0.293，取 0.35 * corner + 2.0 保证内接矩形严格落于圆角内描边以内。
    let corner_safe = effective_card_corner * 0.35 + 2.0;
    let inset_x = (card_rect.width() * 0.08).max(8.0).max(corner_safe);
    let inset_y = (card_rect.height() * 0.08).max(5.0).max(corner_safe);

    let mut dots = [None; 3];
    let mut accent_bar = None;
    let mut body_lines = Vec::new();
    if card_rect.width() > inset_x * 2.0 + 4.0 && card_rect.height() > inset_y * 2.0 + 4.0 {
        let safe_rect = Rect::from_min_max(
            egui::pos2(card_rect.left() + inset_x, card_rect.top() + inset_y),
            egui::pos2(card_rect.right() - inset_x, card_rect.bottom() - inset_y),
        );
        let bar_h = (safe_rect.height() * 0.22)
            .clamp(5.0, 18.0)
            .min(safe_rect.height());
        let dot_r = (bar_h * 0.18)
            .clamp(1.2, 2.8)
            .min(safe_rect.height() * 0.25);
        let dot_y = safe_rect.top() + dot_r.max(bar_h * 0.45);
        let dot_x0 = safe_rect.left() + dot_r;
        for (idx, slot) in dots.iter_mut().enumerate() {
            let cx = dot_x0 + idx as f32 * (dot_r * 3.1);
            if cx + dot_r <= safe_rect.right()
                && dot_y - dot_r >= safe_rect.top()
                && dot_y + dot_r <= safe_rect.bottom()
            {
                *slot = Some((egui::pos2(cx, dot_y), dot_r));
            }
        }

        let accent_top = (dot_y + dot_r + (safe_rect.height() * 0.08).clamp(2.0, 5.0))
            .max(safe_rect.top() + bar_h);
        let accent_h = (safe_rect.height() * 0.14).clamp(3.0, 9.0);
        if accent_top + accent_h <= safe_rect.bottom() && safe_rect.width() >= 6.0 {
            let bar = Rect::from_min_size(
                egui::pos2(safe_rect.left(), accent_top),
                vec2(safe_rect.width() * 0.42, accent_h),
            );
            accent_bar = Some(bar);

            let line_h = (safe_rect.height() * 0.095).clamp(2.5, 6.0);
            let line_gap = (safe_rect.height() * 0.08).clamp(2.5, 5.0);
            for (idx, ratio) in [0.86f32, 0.68, 0.52].into_iter().enumerate() {
                let y = bar.bottom() + line_gap + idx as f32 * (line_h + line_gap);
                if y + line_h > safe_rect.bottom() {
                    break;
                }
                body_lines.push(Rect::from_min_size(
                    egui::pos2(safe_rect.left(), y),
                    vec2(safe_rect.width() * ratio, line_h),
                ));
            }
        }
    }

    BeautifyPreviewGeometry {
        outer_radius,
        bg_rect,
        bg_radius,
        card_rect,
        card_corner_u8,
        shadow,
        dots,
        accent_bar,
        body_lines,
    }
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

    let layout = beautify_preview_geometry(rect, &sanitized);
    let painter = ui.painter().with_clip_rect(ui.clip_rect().intersect(rect));
    match &sanitized.background_mode {
        crate::beautify::BeautifyBackgroundMode::Transparent => {
            let bg_radius_u8 = layout.bg_radius.round().clamp(0.0, 255.0) as u8;
            let light = if palette.is_dark {
                Color32::from_rgb(54, 60, 72)
            } else {
                Color32::from_rgb(235, 238, 244)
            };
            let dark = if palette.is_dark {
                Color32::from_rgb(38, 43, 53)
            } else {
                Color32::from_rgb(214, 219, 228)
            };
            painter.rect_filled(layout.bg_rect, CornerRadius::same(bg_radius_u8), light);
            let cell = 8.0f32;
            let cols = (layout.bg_rect.width() / cell).ceil() as usize;
            let rows = (layout.bg_rect.height() / cell).ceil() as usize;
            for r in 0..rows {
                for c in 0..cols {
                    if (r + c) % 2 == 1 {
                        let min = layout.bg_rect.min + vec2(c as f32 * cell, r as f32 * cell);
                        let tile = Rect::from_min_size(min, vec2(cell, cell))
                            .intersect(layout.bg_rect.shrink(1.0));
                        if tile.is_positive() {
                            painter.rect_filled(tile, CornerRadius::ZERO, dark);
                        }
                    }
                }
            }
        }
        crate::beautify::BeautifyBackgroundMode::Solid { color } => {
            let rgb = crate::beautify::parse_rgb_hex(color, start_rgb);
            let c = Color32::from_rgb(rgb[0], rgb[1], rgb[2]);
            painter.add(rounded_gradient_mesh(layout.bg_rect, layout.bg_radius, c, c));
        }
        crate::beautify::BeautifyBackgroundMode::Gradient {
            start: s_hex,
            end: e_hex,
            ..
        } => {
            let s_rgb = crate::beautify::parse_rgb_hex(s_hex, start_rgb);
            let e_rgb = crate::beautify::parse_rgb_hex(e_hex, end_rgb);
            painter.add(rounded_gradient_mesh(
                layout.bg_rect,
                layout.bg_radius,
                Color32::from_rgb(s_rgb[0], s_rgb[1], s_rgb[2]),
                Color32::from_rgb(e_rgb[0], e_rgb[1], e_rgb[2]),
            ));
        }
        crate::beautify::BeautifyBackgroundMode::Preset
        | crate::beautify::BeautifyBackgroundMode::Image { .. } => {
            painter.add(rounded_gradient_mesh(
                layout.bg_rect,
                layout.bg_radius,
                start,
                end,
            ));
        }
    }

    if let Some(shadow) = &layout.shadow {
        let shadow_corner_u8 = shadow.corner.round().clamp(0.0, 255.0) as u8;
        let base_alpha = if palette.is_dark { 110.0 } else { 88.0 };
        let scaled_alpha = (base_alpha * (sanitized.shadow_strength / 0.38).clamp(0.0, 2.2))
            .round()
            .clamp(0.0, 220.0) as u8;
        painter.add(
            egui::epaint::RectShape::filled(
                shadow.rect,
                CornerRadius::same(shadow_corner_u8),
                Color32::from_black_alpha(scaled_alpha),
            )
            .with_blur_width(shadow.blur),
        );
    }

    // 迷你示意窗口内容（完全使用 Palette 表面与语义色）
    let card_painter = ui
        .painter()
        .with_clip_rect(ui.clip_rect().intersect(layout.card_rect));
    let border_stroke = if sanitized.border_width > 0.0 {
        let b = crate::beautify::parse_rgba_hex(&sanitized.border_color, [255, 255, 255, 255]);
        Stroke::new(
            (sanitized.border_width * 0.45).clamp(1.0, 4.0),
            Color32::from_rgba_unmultiplied(b[0], b[1], b[2], b[3]),
        )
    } else {
        Stroke::new(1.0, palette.line)
    };
    card_painter.rect(
        layout.card_rect,
        CornerRadius::same(layout.card_corner_u8),
        palette.card,
        border_stroke,
        StrokeKind::Inside,
    );
    let dot_palette = match sanitized.frame_style {
        crate::beautify::BeautifyFrameStyle::MinimalBar => {
            [palette.muted, palette.muted, palette.muted]
        }
        _ => [palette.danger, palette.warning, palette.success],
    };
    for (dot, dot_color) in layout.dots.into_iter().zip(dot_palette) {
        if let Some((center, dot_r)) = dot {
            card_painter.circle_filled(center, dot_r, dot_color);
        }
    }
    if let Some(accent_bar) = layout.accent_bar {
        card_painter.rect_filled(accent_bar, CornerRadius::same(3), palette.accent);
    }
    for line_rect in layout.body_lines {
        card_painter.rect_filled(line_rect, CornerRadius::same(2), palette.panel);
    }

    if sanitized.watermark.is_active() {
        let wm_rgb = crate::beautify::parse_rgb_hex(&sanitized.watermark.color, [255, 255, 255]);
        let wm_alpha = (sanitized.watermark.opacity * 220.0).round().clamp(30.0, 255.0) as u8;
        let wm_color = Color32::from_rgba_unmultiplied(wm_rgb[0], wm_rgb[1], wm_rgb[2], wm_alpha);
        let align = match sanitized.watermark.position {
            crate::beautify::WatermarkPosition::TopLeft => egui::Align2::LEFT_TOP,
            crate::beautify::WatermarkPosition::TopRight => egui::Align2::RIGHT_TOP,
            crate::beautify::WatermarkPosition::BottomLeft => egui::Align2::LEFT_BOTTOM,
            crate::beautify::WatermarkPosition::BottomRight => egui::Align2::RIGHT_BOTTOM,
            crate::beautify::WatermarkPosition::Center => egui::Align2::CENTER_CENTER,
        };
        let pos = match sanitized.watermark.position {
            crate::beautify::WatermarkPosition::TopLeft => layout.bg_rect.left_top() + vec2(8.0, 6.0),
            crate::beautify::WatermarkPosition::TopRight => layout.bg_rect.right_top() + vec2(-8.0, 6.0),
            crate::beautify::WatermarkPosition::BottomLeft => layout.bg_rect.left_bottom() + vec2(8.0, -6.0),
            crate::beautify::WatermarkPosition::BottomRight => layout.bg_rect.right_bottom() + vec2(-8.0, -6.0),
            crate::beautify::WatermarkPosition::Center => layout.bg_rect.center(),
        };
        painter.text(
            pos,
            align,
            sanitized.watermark.text.trim(),
            egui::FontId::proportional(9.5),
            wm_color,
        );
    }

    // 外框细腻描边收尾
    let outer_radius_u8 = layout.outer_radius.round().clamp(0.0, 255.0) as u8;
    ui.painter().rect_stroke(
        rect,
        CornerRadius::same(outer_radius_u8),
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
    let mut layout = egui::text::LayoutJob::simple_singleline(
        label.to_owned(),
        egui::FontId::proportional(14.0),
        palette.ink,
    );
    layout.wrap = egui::text::TextWrapping::truncate_at_width((r.width() - 45.0 - 8.0).max(1.0));
    let galley = ui.painter().layout_job(layout);
    let response = if galley.elided {
        response.on_hover_text(label)
    } else {
        response
    };
    ui.painter().galley(
        r.left_center() + vec2(45.0, -galley.size().y * 0.5),
        galley,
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
    let enabled = ui.is_enabled();
    let palette = Palette::from_ui(ui);
    let active = enabled && (response.hovered() || response.has_focus());
    let active_t = ui
        .ctx()
        .animate_bool(response.id.with("icon-active"), active);
    if active_t > 0.0 {
        let fill = Color32::TRANSPARENT.lerp_to_gamma(palette.accent_soft, active_t);
        ui.painter().rect_filled(r, 8, fill);
    }
    if enabled && response.has_focus() {
        ui.painter().rect_stroke(
            r,
            8,
            Stroke::new(1.5, palette.accent),
            StrokeKind::Inside,
        );
    }
    paint(
        ui,
        icon,
        r.center(),
        Vec2::splat(if icon == "close" { 15.0 } else { 18.0 }),
        if !enabled {
            palette.muted.gamma_multiply(0.42)
        } else if active {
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
                ui.spacing_mut().item_spacing.x = 4.0;
                let show_clear = !query.is_empty() && ui.available_width() >= 64.0;
                let width = ui.available_width() - if show_clear { 24.0 } else { 0.0 };
                let mut field = ui.add(
                    egui::TextEdit::singleline(query)
                        .id(id)
                        .frame(Frame::NONE)
                        .margin(0)
                        .hint_text(hint)
                        .desired_width(width)
                        .font(egui::FontId::proportional(13.0)),
                );
                if show_clear {
                    let (rect, clear) = ui.allocate_exact_size(Vec2::splat(20.0), Sense::click());
                    let label = crate::i18n::t("history.search.clear");
                    clear.widget_info(|| {
                        egui::WidgetInfo::labeled(
                            egui::accesskit::Role::Button,
                            ui.is_enabled(),
                            &label,
                        )
                    });
                    let active = clear.hovered() || clear.has_focus();
                    ui.painter().circle_filled(
                        rect.center(),
                        10.0,
                        if active {
                            palette.accent_soft
                        } else {
                            palette.panel
                        },
                    );
                    paint(
                        ui,
                        "close",
                        rect.center(),
                        Vec2::splat(13.0),
                        if active {
                            palette.accent
                        } else {
                            palette.muted
                        },
                    );
                    if clear
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .on_hover_text(label)
                        .clicked()
                    {
                        query.clear();
                        field.mark_changed();
                        field.request_focus();
                    }
                }
                field
            })
            .inner
        })
        .inner;
    let ime_active = ui.input(|i| i.events.iter().any(|e| matches!(e, egui::Event::Ime(_))));
    if focus
        && !ime_active
        && ui.input(|i| i.key_pressed(egui::Key::Escape))
        && !query.is_empty()
    {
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
    action_sized(ui, icon, label, primary, vec2(0.0, 32.0))
}

/// A nonzero width gives actions in a grid equal hit targets.
pub fn action_sized(ui: &mut Ui, icon: &str, label: &str, primary: bool, size: Vec2) -> Response {
    let palette = Palette::from_ui(ui);
    let fg = if primary {
        palette.on_accent
    } else {
        palette.ink
    };
    let sized = size.x > 0.0;
    let mut job = egui::text::LayoutJob::simple_singleline(
        label.to_owned(),
        egui::FontId::proportional(13.5),
        fg,
    );
    if sized {
        job.wrap = egui::text::TextWrapping::truncate_at_width((size.x - 33.0).max(1.0));
    }
    let galley = ui.painter().layout_job(job);
    let width = if sized {
        size.x
    } else {
        galley.size().x + if primary { 55.0 } else { 42.0 }
    };
    let (rect, response) = ui.allocate_exact_size(vec2(width, size.y), Sense::click());
    let response = if galley.elided {
        response.on_hover_text(label)
    } else {
        response
    };
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::accesskit::Role::Button, ui.is_enabled(), label)
    });
    let enabled = ui.is_enabled();
    let pressed = enabled && response.is_pointer_button_down_on();
    let active = enabled && (response.hovered() || response.has_focus());
    let fill = if primary {
        if !enabled {
            palette.accent.gamma_multiply(0.45)
        } else if pressed {
            palette.accent_active()
        } else if active {
            palette.accent_hover()
        } else {
            palette.accent
        }
    } else if pressed {
        palette.line
    } else if active {
        palette.hover
    } else {
        Color32::TRANSPARENT
    };
    ui.painter().rect_filled(rect, 9, fill);
    if enabled && response.has_focus() {
        ui.painter().rect_stroke(
            if primary { rect.expand(2.0) } else { rect },
            if primary { 11 } else { 9 },
            Stroke::new(1.5, palette.accent),
            if primary {
                StrokeKind::Outside
            } else {
                StrokeKind::Inside
            },
        );
    }
    let start = rect.center() - vec2((galley.size().x + 23.0) * 0.5, 0.0);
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
    let enabled = ui.is_enabled();
    response.widget_info(|| {
        egui::WidgetInfo::selected(
            egui::accesskit::Role::RadioButton,
            enabled,
            selected,
            label,
        )
    });
    let palette = Palette::from_ui(ui);
    let fill = if selected {
        palette.accent_soft
    } else if enabled && response.hovered() {
        palette.hover
    } else {
        Color32::TRANSPARENT
    };
    let border = if enabled && response.has_focus() {
        Stroke::new(1.5, palette.accent)
    } else {
        Stroke::NONE
    };
    ui.painter().rect(r, 8, fill, border, StrokeKind::Inside);
    ui.painter().rect_filled(
        Rect::from_center_size(r.center(), vec2(16.0, width)),
        3,
        if !enabled {
            palette.muted.gamma_multiply(0.65)
        } else if selected {
            palette.accent
        } else {
            palette.ink
        },
    );
    let response = response.on_hover_text(label);
    if enabled {
        response.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        response
    }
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
        .stroke(Stroke::NONE)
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
            ..Default::default()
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

    fn point_in_rounded_rect(point: Pos2, rect: Rect, radius: f32, eps: f32) -> bool {
        if point.x < rect.left() - eps
            || point.x > rect.right() + eps
            || point.y < rect.top() - eps
            || point.y > rect.bottom() + eps
        {
            return false;
        }
        let r = radius.clamp(0.0, (rect.width() * 0.5).min(rect.height() * 0.5));
        let cx = point.x.clamp(rect.left() + r, rect.right() - r);
        let cy = point.y.clamp(rect.top() + r, rect.bottom() - r);
        point.distance(egui::pos2(cx, cy)) <= r + eps
    }

    fn collect_meshes(shapes: &[egui::epaint::ClippedShape], out: &mut Vec<egui::Mesh>) {
        for clipped in shapes {
            match &clipped.shape {
                egui::Shape::Mesh(mesh) => out.push((**mesh).clone()),
                egui::Shape::Vec(nested) => {
                    for shape in nested {
                        if let egui::Shape::Mesh(mesh) = shape {
                            out.push((**mesh).clone());
                        }
                    }
                }
                _ => {}
            }
        }
    }

    #[test]
    fn live_beautify_preview_gradient_mesh_stays_inside_rounded_contour() {
        let ctx = egui::Context::default();
        Theme::with(ThemeMode::Dark, Accent::Cobalt).apply(&ctx, true);

        for size in [
            vec2(220.0, 128.0),
            vec2(160.0, 100.0),
            vec2(64.0, 40.0),
            vec2(14.0, 14.0),
        ] {
            for (preset, ..) in BEAUTIFY_PRESETS {
                let options = BeautifyOptions {
                    preset: preset.into(),
                    padding: 24,
                    radius: 16,
                    shadow: true,
                    ..Default::default()
                };
                let mut preview_rect = Rect::NOTHING;
                let mut output = ctx.run_ui(Default::default(), |ui| {
                    preview_rect = live_beautify_preview(ui, &options, size).rect;
                });
                let outer_radius = BEAUTIFY_PREVIEW_OUTER_RADIUS
                    .min(preview_rect.width() * 0.5)
                    .min(preview_rect.height() * 0.5);
                let mut meshes = Vec::new();
                collect_meshes(&output.shapes, &mut meshes);
                output.textures_delta.clear();
                assert!(
                    !meshes.is_empty(),
                    "expected rounded gradient mesh for {preset} at {size:?}"
                );
                for mesh in &meshes {
                    assert!(!mesh.vertices.is_empty());
                    assert_eq!(mesh.indices.len() % 3, 0);
                    for vertex in &mesh.vertices {
                        assert!(
                            point_in_rounded_rect(vertex.pos, preview_rect, outer_radius, 1e-3),
                            "vertex {:?} outside rounded rect {:?} (r={outer_radius}) for {preset}",
                            vertex.pos,
                            preview_rect
                        );
                        if outer_radius >= 2.0 {
                            for sharp_corner in [
                                preview_rect.left_top(),
                                preview_rect.right_top(),
                                preview_rect.right_bottom(),
                                preview_rect.left_bottom(),
                            ] {
                                assert!(
                                    vertex.pos.distance(sharp_corner) > 1.0,
                                    "mesh vertex {:?} touched sharp outer corner {:?}",
                                    vertex.pos,
                                    sharp_corner
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn live_beautify_preview_high_radius_and_edge_options_keep_card_shadow_and_elements_in_bounds()
    {
        for size in [vec2(220.0, 128.0), vec2(160.0, 100.0), vec2(96.0, 64.0)] {
            let rect = Rect::from_min_size(Pos2::ZERO, size);
            for padding in [0, 32, 120, crate::beautify::MAX_PADDING] {
                for radius in [0, 16, 80, 120, crate::beautify::MAX_RADIUS] {
                    for shadow in [false, true] {
                        let options = BeautifyOptions {
                            preset: "ocean".into(),
                            padding,
                            radius,
                            shadow,
                            ..Default::default()
                        }
                        .sanitized();
                        let layout = beautify_preview_geometry(rect, &options);
                        let card_r = f32::from(layout.card_corner_u8)
                            .min(layout.card_rect.width() * 0.5)
                            .min(layout.card_rect.height() * 0.5);

                        // 验证内层示意卡片四角圆弧顶点均位于外层圆角轮廓内
                        let card_corners = [
                            (
                                egui::pos2(
                                    layout.card_rect.left() + card_r,
                                    layout.card_rect.top() + card_r,
                                ),
                                std::f32::consts::PI,
                                1.5 * std::f32::consts::PI,
                            ),
                            (
                                egui::pos2(
                                    layout.card_rect.right() - card_r,
                                    layout.card_rect.top() + card_r,
                                ),
                                -0.5 * std::f32::consts::PI,
                                0.0,
                            ),
                            (
                                egui::pos2(
                                    layout.card_rect.right() - card_r,
                                    layout.card_rect.bottom() - card_r,
                                ),
                                0.0,
                                0.5 * std::f32::consts::PI,
                            ),
                            (
                                egui::pos2(
                                    layout.card_rect.left() + card_r,
                                    layout.card_rect.bottom() - card_r,
                                ),
                                0.5 * std::f32::consts::PI,
                                std::f32::consts::PI,
                            ),
                        ];
                        for (center, a0, a1) in card_corners {
                            for step in 0..=4 {
                                let angle = a0 + (a1 - a0) * (step as f32 / 4.0);
                                let pt = egui::pos2(
                                    center.x + card_r * angle.cos(),
                                    center.y + card_r * angle.sin(),
                                );
                                assert!(
                                    point_in_rounded_rect(pt, rect, layout.outer_radius, 0.5),
                                    "card arc point {pt:?} outside outer rect {rect:?} (size={size:?}, padding={padding}, radius={radius}, shadow={shadow})"
                                );
                            }
                        }

                        // 验证阴影扩散范围不越过外层圆角轮廓
                        if let Some(s) = &layout.shadow {
                            let expanded = s.rect.expand(s.blur * 0.5);
                            let exp_r = (s.corner + s.blur * 0.5)
                                .min(expanded.width() * 0.5)
                                .min(expanded.height() * 0.5);
                            for (cx, cy, a) in [
                                (expanded.left() + exp_r, expanded.top() + exp_r, 1.25 * std::f32::consts::PI),
                                (expanded.right() - exp_r, expanded.top() + exp_r, -0.25 * std::f32::consts::PI),
                                (expanded.right() - exp_r, expanded.bottom() - exp_r, 0.25 * std::f32::consts::PI),
                                (expanded.left() + exp_r, expanded.bottom() - exp_r, 0.75 * std::f32::consts::PI),
                            ] {
                                let pt = egui::pos2(cx + exp_r * a.cos(), cy + exp_r * a.sin());
                                assert!(
                                    point_in_rounded_rect(pt, rect, layout.outer_radius, 0.5),
                                    "shadow corner {pt:?} outside outer rect {rect:?} (size={size:?}, padding={padding}, radius={radius})"
                                );
                            }
                        }

                        // 验证红黄绿圆点（含半径）严格位于内层圆角卡片轮廓内
                        for (center, dot_r) in layout.dots.into_iter().flatten() {
                            for step in 0..8 {
                                let angle = step as f32 * std::f32::consts::FRAC_PI_4;
                                let pt = egui::pos2(
                                    center.x + dot_r * angle.cos(),
                                    center.y + dot_r * angle.sin(),
                                );
                                assert!(
                                    point_in_rounded_rect(pt, layout.card_rect, card_r, 0.0),
                                    "dot edge {pt:?} escaped rounded card {:?} (card_r={card_r}, size={size:?}, padding={padding}, radius={radius})",
                                    layout.card_rect
                                );
                            }
                        }

                        // 验证强调条与正文横条四角均严格位于内层圆角卡片轮廓内
                        for bar in layout
                            .accent_bar
                            .into_iter()
                            .chain(layout.body_lines.iter().copied())
                        {
                            for pt in [
                                bar.left_top(),
                                bar.right_top(),
                                bar.right_bottom(),
                                bar.left_bottom(),
                            ] {
                                assert!(
                                    point_in_rounded_rect(pt, layout.card_rect, card_r, 0.0),
                                    "bar corner {pt:?} escaped rounded card {:?} (card_r={card_r}, size={size:?}, padding={padding}, radius={radius})",
                                    layout.card_rect
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn inspector_tabs_with_identical_labels_in_same_scope_have_independent_ids() {
        let active_first = std::cell::Cell::new(0usize);
        let active_second = std::cell::Cell::new(0usize);
        let mut fonts_installed = false;
        let tabs = [("magic", "美化"), ("ocr", "取字"), ("qr", "二维码")];
        let mut harness = Harness::builder()
            .with_size(vec2(360.0, 160.0))
            .build_ui(|ui| {
                if !fonts_installed {
                    crate::ui::fonts::install(ui.ctx());
                    fonts_installed = true;
                }
                Theme::with(ThemeMode::Light, Accent::Iris).apply(ui.ctx(), false);
                if let Some(next) = inspector_tabs(ui, &tabs, active_first.get()) {
                    active_first.set(next);
                }
                ui.add_space(8.0);
                if let Some(next) = inspector_tabs(ui, &tabs, active_second.get()) {
                    active_second.set(next);
                }
            });
        harness.run();
        let ocr_tabs: Vec<_> = harness.query_all_by_label("取字").collect();
        assert_eq!(ocr_tabs.len(), 2);
        ocr_tabs[1].click();
        harness.run();
        assert_eq!(active_first.get(), 0);
        assert_eq!(active_second.get(), 1);

        let qr_tabs: Vec<_> = harness.query_all_by_label("二维码").collect();
        assert_eq!(qr_tabs.len(), 2);
        qr_tabs[0].click();
        harness.run();
        assert_eq!(active_first.get(), 2);
        assert_eq!(active_second.get(), 1);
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

    #[test]
    fn primary_button_handles_click_focus_and_disabled_states() {
        let clicked = std::cell::Cell::new(0usize);
        let mut harness = Harness::builder()
            .with_size(vec2(260.0, 120.0))
            .build_ui(|ui| {
                Theme::with(ThemeMode::Light, Accent::Cobalt).apply(ui.ctx(), false);
                if ui.add(primary(ui, "Confirm".into())).clicked() {
                    clicked.set(clicked.get() + 1);
                }
                ui.add_enabled(
                    false,
                    primary(ui, "Disabled".into()).min_size(vec2(64.0, 28.0)),
                );
            });
        harness.run();
        harness.check_accessibility();
        harness.get_by_label("Confirm").click();
        harness.run();
        assert_eq!(clicked.get(), 1);
        assert!(harness.query_by_label("Disabled").is_some());
    }

    #[test]
    fn toggle_labeled_exposes_accessible_name_and_toggles_state() {
        let state = std::cell::Cell::new(false);
        let mut harness = Harness::builder()
            .with_size(vec2(220.0, 80.0))
            .build_ui(|ui| {
                Theme::with(ThemeMode::Dark, Accent::Jade).apply(ui.ctx(), true);
                let mut value = state.get();
                if ui.add(toggle_labeled(&mut value, "Capture cursor")).changed() {
                    state.set(value);
                }
            });
        harness.run();
        harness.check_accessibility();
        harness.get_by_label("Capture cursor").click();
        harness.run();
        assert!(state.get());
    }

    #[test]
    fn preference_and_nav_with_shortcut_truncate_cleanly_at_narrow_width() {
        let picked = std::cell::Cell::new(0usize);
        let long_label = "Very long navigation label that must truncate without overflowing";
        let mut harness = Harness::builder()
            .with_size(vec2(180.0, 140.0))
            .build_ui(|ui| {
                Theme::with(ThemeMode::Light, Accent::Cobalt).apply(ui.ctx(), false);
                if preference(ui, "capture", long_label, true, 34.0).clicked() {
                    picked.set(1);
                }
                if nav_with_shortcut(ui, "copy", long_label, Some("Ctrl+Shift+C"), false, 34.0)
                    .clicked()
                {
                    picked.set(2);
                }
            });
        harness.run();
        harness.check_accessibility();
        let matches: Vec<_> = harness.query_all_by_label(long_label).collect();
        assert_eq!(matches.len(), 2);
        matches[1].click();
        harness.run();
        assert_eq!(picked.get(), 2);
    }

    #[test]
    fn non_icon_svg_caches_by_physical_dpi_pixels() {
        for ppp in [1.0f32, 2.0f32] {
            let ctx = egui::Context::default();
            let raw = egui::RawInput {
                viewports: std::iter::once((
                    egui::ViewportId::ROOT,
                    egui::ViewportInfo {
                        native_pixels_per_point: Some(ppp),
                        ..Default::default()
                    },
                ))
                .collect(),
                ..Default::default()
            };
            let mut output = ctx.run_ui(raw, |ui| {
                paint(ui, "brand", Pos2::new(20.0, 20.0), vec2(34.0, 34.0), Color32::WHITE);
                paint(
                    ui,
                    "tile-capture",
                    Pos2::new(60.0, 20.0),
                    vec2(23.0, 23.0),
                    Color32::WHITE,
                );
            });
            output.textures_delta.clear();
            let brand_px = (34.0 * ppp).round() as u32;
            let tile_px = (23.0 * ppp).round() as u32;
            let brand_handle = ctx
                .data(|data| {
                    data.get_temp::<TextureHandle>(Id::unique((
                        "cropmark-art",
                        "brand",
                        brand_px,
                        brand_px,
                    )))
                })
                .expect("brand cached at physical DPI pixels");
            assert_eq!(
                brand_handle.resolution(),
                [brand_px as usize, brand_px as usize]
            );
            let tile_handle = ctx
                .data(|data| {
                    data.get_temp::<TextureHandle>(Id::unique((
                        "cropmark-art",
                        "tile-capture",
                        tile_px,
                        tile_px,
                    )))
                })
                .expect("tile svg cached at physical DPI pixels");
            assert_eq!(
                tile_handle.resolution(),
                [tile_px as usize, tile_px as usize]
            );
        }
    }

    fn collect_rect_shapes(
        shapes: &[egui::epaint::ClippedShape],
        out: &mut Vec<egui::epaint::RectShape>,
    ) {
        for clipped in shapes {
            match &clipped.shape {
                egui::Shape::Rect(rect) => out.push(rect.clone()),
                egui::Shape::Vec(nested) => {
                    for shape in nested {
                        if let egui::Shape::Rect(rect) = shape {
                            out.push(rect.clone());
                        }
                    }
                }
                _ => {}
            }
        }
    }

    #[test]
    fn sheet_is_borderless_and_shadowless_with_soft_surface() {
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
                captured = Some(sheet(ui));
            });
            output.textures_delta.clear();
            let frame = captured.expect("sheet frame");
            assert_eq!(frame.fill, palette.card);
            assert_eq!(frame.stroke, Stroke::NONE);
            assert_eq!(frame.shadow, egui::epaint::Shadow::NONE);
            assert!(frame.inner_margin.left >= 20 && frame.inner_margin.top >= 15);
        }
    }

    #[test]
    fn borderless_primitives_omit_resting_strokes_and_show_focus_and_selection() {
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

            let mut choice_rect = Rect::NOTHING;
            let mut selected_choice_rect = Rect::NOTHING;
            let mut weight_rect = Rect::NOTHING;
            let mut selected_weight_rect = Rect::NOTHING;
            let mut action_rect = Rect::NOTHING;
            let mut close_rect = Rect::NOTHING;
            let mut results_rect = Rect::NOTHING;

            let mut output = ctx.run_ui(Default::default(), |ui| {
                choice_rect = choice(ui, "Idle", false, None).rect;
                selected_choice_rect = choice(ui, "Picked", true, None).rect;
                weight_rect = line_weight(ui, "2px", false, 2.0).rect;
                selected_weight_rect = line_weight(ui, "4px", true, 4.0).rect;
                action_rect = action_sized(ui, "copy", "Copy", false, vec2(120.0, 32.0)).rect;
                close_rect = icon_button(ui, "close", "Close").rect;
                let before_results = ui.next_widget_position();
                results(ui, |ui| {
                    ui.label("Result item");
                });
                results_rect = Rect::from_min_max(before_results, ui.min_rect().right_bottom());
            });
            let mut rects = Vec::new();
            collect_rect_shapes(&output.shapes, &mut rects);
            output.textures_delta.clear();

            for (name, target) in [
                ("idle choice", choice_rect),
                ("selected choice", selected_choice_rect),
                ("idle line_weight", weight_rect),
                ("selected line_weight", selected_weight_rect),
                ("non-primary action_sized", action_rect),
                ("idle close icon_button", close_rect),
            ] {
                assert!(
                    !rects
                        .iter()
                        .any(|r| r.rect == target && r.stroke.width > 0.0),
                    "{name} dark={dark} must not draw a resting border"
                );
            }
            assert!(
                !rects
                    .iter()
                    .any(|r| r.rect.intersects(close_rect) && r.fill != Color32::TRANSPARENT),
                "idle close icon_button dark={dark} must not draw a resting filled pill"
            );
            assert!(
                rects
                    .iter()
                    .any(|r| r.rect == selected_choice_rect && r.fill == palette.accent_soft),
                "selected choice dark={dark} must fill with accent_soft"
            );
            assert!(
                rects
                    .iter()
                    .any(|r| r.rect == selected_weight_rect && r.fill == palette.accent_soft),
                "selected line_weight dark={dark} must fill with accent_soft"
            );
            assert!(
                rects.iter().any(|r| {
                    r.fill == palette.panel
                        && r.stroke == Stroke::NONE
                        && r.rect.intersects(results_rect)
                }),
                "results container dark={dark} must use borderless panel fill"
            );

            // 验证键盘聚焦态绘制清晰的 1.5px accent 焦点环
            let mut focus_ids = Vec::new();
            let mut output = ctx.run_ui(Default::default(), |ui| {
                focus_ids.push(choice(ui, "FocusChoice", false, None).id);
                focus_ids.push(line_weight(ui, "FocusWeight", false, 2.0).id);
                focus_ids.push(
                    action_sized(ui, "copy", "FocusAction", false, vec2(120.0, 32.0)).id,
                );
                focus_ids.push(icon_button(ui, "close", "FocusClose").id);
            });
            output.textures_delta.clear();

            for (index, id) in focus_ids.into_iter().enumerate() {
                ctx.memory_mut(|mem| mem.request_focus(id));
                let mut focused_rect = Rect::NOTHING;
                let mut output = ctx.run_ui(Default::default(), |ui| {
                    let r0 = choice(ui, "FocusChoice", false, None);
                    let r1 = line_weight(ui, "FocusWeight", false, 2.0);
                    let r2 = action_sized(ui, "copy", "FocusAction", false, vec2(120.0, 32.0));
                    let r3 = icon_button(ui, "close", "FocusClose");
                    focused_rect = [r0.rect, r1.rect, r2.rect, r3.rect][index];
                });
                let mut focus_rects = Vec::new();
                collect_rect_shapes(&output.shapes, &mut focus_rects);
                output.textures_delta.clear();
                assert!(
                    focus_rects.iter().any(|r| {
                        r.rect == focused_rect && r.stroke == Stroke::new(1.5, palette.accent)
                    }),
                    "focused primitive #{index} dark={dark} must paint 1.5px accent focus ring"
                );
            }
        }
    }

    #[test]
    fn borderless_primitives_preserve_accesskit_roles_and_clicks() {
        let picked_choice = std::cell::Cell::new(false);
        let picked_weight = std::cell::Cell::new(false);
        let clicked_action = std::cell::Cell::new(false);
        let clicked_close = std::cell::Cell::new(false);
        let mut harness = Harness::builder()
            .with_size(vec2(360.0, 240.0))
            .build_ui(|ui| {
                Theme::with(ThemeMode::Light, Accent::Cobalt).apply(ui.ctx(), false);
                sheet(ui).show(ui, |ui| {
                    if choice(ui, "Option A", picked_choice.get(), None).clicked() {
                        picked_choice.set(true);
                    }
                    if line_weight(ui, "Medium stroke", picked_weight.get(), 3.0).clicked() {
                        picked_weight.set(true);
                    }
                    if action_sized(ui, "copy", "Copy item", false, vec2(120.0, 32.0)).clicked() {
                        clicked_action.set(true);
                    }
                    if icon_button(ui, "close", "Close panel").clicked() {
                        clicked_close.set(true);
                    }
                    results(ui, |ui| {
                        ui.label("Result line");
                    });
                });
            });
        harness.run();
        harness.check_accessibility();
        harness.get_by_label("Option A").click();
        harness.run();
        assert!(picked_choice.get());
        harness.get_by_label("Medium stroke").click();
        harness.run();
        assert!(picked_weight.get());
        harness.get_by_label("Copy item").click();
        harness.run();
        assert!(clicked_action.get());
        harness.get_by_label("Close panel").click();
        harness.run();
        assert!(clicked_close.get());
    }
}
