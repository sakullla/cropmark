//! 原生窗口主题 egui 适配器：底层明暗色板与 WCAG 对比度由 `cropmark_core::theme` 提供。

use egui::{Color32, CornerRadius, Id, Stroke, Visuals};

pub use cropmark_core::theme::{Accent, CorePalette, Rgba, ThemeMode};

use crate::settings::StoredSettings;

const PALETTE_DATA_KEY: &str = "cropmark-active-palette";

#[inline]
fn to_color32(c: Rgba) -> Color32 {
    Color32::from_rgba_unmultiplied(c.r, c.g, c.b, c.a)
}

#[inline]
const fn from_color32(c: Color32) -> Rgba {
    Rgba::from_rgba(c.r(), c.g(), c.b(), c.a())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Theme {
    pub mode: ThemeMode,
    pub accent: Accent,
}

impl Theme {
    pub fn from_settings(settings: &StoredSettings) -> Self {
        Self {
            mode: ThemeMode::from_setting(&settings.theme),
            accent: Accent::from_setting(&settings.accent),
        }
    }

    pub fn with(mode: ThemeMode, accent: Accent) -> Self {
        Self { mode, accent }
    }

    pub fn core_palette(self, system_dark: bool) -> CorePalette {
        CorePalette::new(self.accent, self.mode.is_dark(system_dark))
    }

    pub fn palette(self, system_dark: bool) -> Palette {
        Palette::new(self.accent, self.mode.is_dark(system_dark))
    }

    /// 把主题写入 egui 上下文；窗口首帧之前调用即可避免闪色。
    pub fn apply(self, context: &egui::Context, system_dark: bool) {
        let palette = self.palette(system_dark);
        context.set_theme(if palette.is_dark {
            egui::Theme::Dark
        } else {
            egui::Theme::Light
        });
        context.data_mut(|data| {
            data.insert_temp(Id::unique(PALETTE_DATA_KEY), palette);
        });
        context.global_style_mut(|style| {
            style.visuals = palette.visuals();
            for (kind, size) in [
                (egui::TextStyle::Heading, 21.0),
                (egui::TextStyle::Body, 14.0),
                (egui::TextStyle::Button, 14.0),
                (egui::TextStyle::Small, 12.0),
            ] {
                style
                    .text_styles
                    .insert(kind, egui::FontId::proportional(size));
            }
            style
                .text_styles
                .insert(egui::TextStyle::Monospace, egui::FontId::monospace(13.0));
            style.spacing.button_padding = egui::vec2(9.0, 5.0);
            style.spacing.item_spacing = egui::vec2(8.0, 6.0);
            style.spacing.interact_size.y = 28.0;
            style.animation_time = 0.15;
        });
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Palette {
    pub is_dark: bool,
    pub bg: Color32,
    pub panel: Color32,
    pub card: Color32,
    pub elevated: Color32,
    pub ink: Color32,
    pub muted: Color32,
    pub line: Color32,
    pub line_strong: Color32,
    pub hover: Color32,
    pub accent: Color32,
    pub accent_soft: Color32,
    pub on_accent: Color32,
    pub success: Color32,
    pub success_soft: Color32,
    pub warning: Color32,
    pub warning_soft: Color32,
    pub danger: Color32,
    pub danger_soft: Color32,
    pub favorite: Color32,
    pub favorite_soft: Color32,
    pub shadow_alpha: u8,
    pub floating_shadow_alpha: u8,
}

impl From<CorePalette> for Palette {
    fn from(p: CorePalette) -> Self {
        Self {
            is_dark: p.is_dark,
            bg: to_color32(p.bg),
            panel: to_color32(p.panel),
            card: to_color32(p.card),
            elevated: to_color32(p.elevated),
            ink: to_color32(p.ink),
            muted: to_color32(p.muted),
            line: to_color32(p.line),
            line_strong: to_color32(p.line_strong),
            hover: to_color32(p.hover),
            accent: to_color32(p.accent),
            accent_soft: to_color32(p.accent_soft),
            on_accent: to_color32(p.on_accent),
            success: to_color32(p.success),
            success_soft: to_color32(p.success_soft),
            warning: to_color32(p.warning),
            warning_soft: to_color32(p.warning_soft),
            danger: to_color32(p.danger),
            danger_soft: to_color32(p.danger_soft),
            favorite: to_color32(p.favorite),
            favorite_soft: to_color32(p.favorite_soft),
            shadow_alpha: p.shadow_alpha,
            floating_shadow_alpha: p.floating_shadow_alpha,
        }
    }
}

impl Palette {
    pub fn new(accent: Accent, dark: bool) -> Self {
        Self::from(CorePalette::new(accent, dark))
    }

    pub fn to_core(self) -> CorePalette {
        CorePalette::new(self.active_accent(), self.is_dark)
    }

    pub fn from_ctx(ctx: &egui::Context) -> Self {
        let style = ctx.style_of(ctx.theme());
        let visuals = &style.visuals;
        if let Some(cached) =
            ctx.data(|data| data.get_temp::<Self>(Id::unique(PALETTE_DATA_KEY)))
        {
            if cached.is_dark == visuals.dark_mode && cached.accent == visuals.selection.bg_fill {
                return cached;
            }
        }
        Self::from_visuals(visuals)
    }

    pub fn from_ui(ui: &egui::Ui) -> Self {
        let visuals = ui.visuals();
        if let Some(cached) = ui
            .ctx()
            .data(|data| data.get_temp::<Self>(Id::unique(PALETTE_DATA_KEY)))
        {
            if cached.is_dark == visuals.dark_mode && cached.accent == visuals.selection.bg_fill {
                return cached;
            }
        }
        Self::from_visuals(visuals)
    }

    pub fn from_visuals(visuals: &Visuals) -> Self {
        let dark = visuals.dark_mode;
        let accent = Accent::from_rgba(from_color32(visuals.hyperlink_color), dark)
            .or_else(|| Accent::from_rgba(from_color32(visuals.selection.bg_fill), dark))
            .unwrap_or(Accent::Cobalt);
        Self::new(accent, dark)
    }

    pub fn active_accent(self) -> Accent {
        Accent::from_rgba(from_color32(self.accent), self.is_dark).unwrap_or(Accent::Cobalt)
    }

    pub fn on_accent_for(color: Color32, dark: bool) -> Color32 {
        to_color32(CorePalette::on_accent_for(from_color32(color), dark))
    }

    pub fn card_shadow(self) -> egui::epaint::Shadow {
        egui::epaint::Shadow {
            offset: [0, 2],
            blur: 8,
            spread: 0,
            color: Color32::from_black_alpha(self.shadow_alpha),
        }
    }

    pub fn floating_shadow(self) -> egui::epaint::Shadow {
        egui::epaint::Shadow {
            offset: [0, 6],
            blur: 18,
            spread: 0,
            color: Color32::from_black_alpha(self.floating_shadow_alpha),
        }
    }

    pub fn knob_fill(self) -> Color32 {
        Color32::WHITE
    }

    pub fn accent_hover(self) -> Color32 {
        to_color32(self.to_core().accent_hover())
    }

    pub fn accent_active(self) -> Color32 {
        to_color32(self.to_core().accent_active())
    }

    pub fn sidebar_wash(self) -> [Color32; 4] {
        self.to_core().sidebar_wash().map(to_color32)
    }

    pub fn visuals(self) -> Visuals {
        let mut visuals = if self.is_dark {
            Visuals::dark()
        } else {
            Visuals::light()
        };
        visuals.dark_mode = self.is_dark;
        visuals.override_text_color = None;
        visuals.weak_text_color = Some(self.muted);
        visuals.warn_fg_color = self.warning;
        visuals.error_fg_color = self.danger;
        visuals.panel_fill = self.panel;
        visuals.window_fill = self.card;
        visuals.extreme_bg_color = self.bg;
        visuals.faint_bg_color = self.panel;
        visuals.window_stroke = Stroke::new(1.0, self.line);
        visuals.window_corner_radius = CornerRadius::same(12);
        visuals.menu_corner_radius = CornerRadius::same(10);
        visuals.window_shadow = self.card_shadow();
        visuals.popup_shadow = self.floating_shadow();
        visuals.selection.bg_fill = self.accent;
        visuals.selection.stroke = Stroke::new(1.0, self.on_accent);
        visuals.hyperlink_color = self.accent;

        visuals.widgets.noninteractive.bg_fill = self.panel;
        visuals.widgets.noninteractive.weak_bg_fill = self.panel;
        visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0, self.line);
        visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0, self.ink);

        visuals.widgets.inactive.weak_bg_fill = Color32::TRANSPARENT;
        visuals.widgets.inactive.bg_fill = self.line;
        visuals.widgets.inactive.bg_stroke = Stroke::NONE;
        visuals.widgets.inactive.fg_stroke = Stroke::new(1.0, self.ink);

        visuals.widgets.hovered.weak_bg_fill = self.hover;
        visuals.widgets.hovered.bg_fill = self.hover;
        visuals.widgets.hovered.bg_stroke = Stroke::new(1.0, self.accent);
        visuals.widgets.hovered.fg_stroke = Stroke::new(1.0, self.ink);

        visuals.widgets.active.weak_bg_fill = self.accent_soft;
        visuals.widgets.active.bg_fill = self.accent_soft;
        visuals.widgets.active.bg_stroke = Stroke::new(1.0, self.accent);
        visuals.widgets.active.fg_stroke = Stroke::new(1.0, self.ink);

        visuals.widgets.open = visuals.widgets.hovered;
        for widget in [
            &mut visuals.widgets.inactive,
            &mut visuals.widgets.hovered,
            &mut visuals.widgets.active,
            &mut visuals.widgets.open,
        ] {
            widget.corner_radius = CornerRadius::same(8);
            widget.expansion = 0.0;
        }
        visuals
    }
}

/// 按 WCAG 2.1 相对亮度计算两色对比度（1.0–21.0）。
pub fn contrast_ratio(a: Color32, b: Color32) -> f32 {
    cropmark_core::theme::contrast_ratio(from_color32(a), from_color32(b))
}
