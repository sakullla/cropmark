//! 原生窗口主题。
//!
//! 沿用设置中的 `system | light | dark` 与五种强调色，首帧就用最终配色，
//! 侧栏、分组与工具栏共用一组明暗层级。

use egui::{Color32, CornerRadius, Stroke, Visuals};

use crate::settings::StoredSettings;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ThemeMode {
    #[default]
    System,
    Light,
    Dark,
}

impl ThemeMode {
    pub fn from_setting(value: &str) -> Self {
        match value.trim() {
            "light" => Self::Light,
            "dark" => Self::Dark,
            _ => Self::System,
        }
    }

    pub fn setting(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Light => "light",
            Self::Dark => "dark",
        }
    }

    pub fn is_dark(self, system_dark: bool) -> bool {
        match self {
            Self::System => system_dark,
            Self::Light => false,
            Self::Dark => true,
        }
    }

    pub fn label(self) -> String {
        let key = match self {
            Self::System => "settings.appearance.system",
            Self::Light => "settings.appearance.light",
            Self::Dark => "settings.appearance.dark",
        };
        crate::i18n::t(key)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Accent {
    #[default]
    Cobalt,
    Iris,
    Amber,
    Jade,
    Graphite,
}

impl Accent {
    pub const ALL: [Self; 5] = [
        Self::Cobalt,
        Self::Iris,
        Self::Amber,
        Self::Jade,
        Self::Graphite,
    ];

    pub fn from_setting(value: &str) -> Self {
        match value.trim() {
            "iris" => Self::Iris,
            "amber" => Self::Amber,
            "jade" => Self::Jade,
            "graphite" => Self::Graphite,
            _ => Self::Cobalt,
        }
    }

    pub fn setting(self) -> &'static str {
        match self {
            Self::Cobalt => "cobalt",
            Self::Iris => "iris",
            Self::Amber => "amber",
            Self::Jade => "jade",
            Self::Graphite => "graphite",
        }
    }

    pub fn label(self) -> String {
        let key = match self {
            Self::Cobalt => "settings.appearance.accent.cobalt",
            Self::Iris => "settings.appearance.accent.iris",
            Self::Amber => "settings.appearance.accent.amber",
            Self::Jade => "settings.appearance.accent.jade",
            Self::Graphite => "settings.appearance.accent.graphite",
        };
        crate::i18n::t(key)
    }

    /// `(accent, accent_soft, on_accent)`。
    fn colors(self, dark: bool) -> (Color32, Color32, Color32) {
        match (self, dark) {
            (Self::Cobalt, false) => (
                rgb(0x09, 0x74, 0xe6),
                rgb(0xe7, 0xf2, 0xff),
                rgb(0xff, 0xff, 0xff),
            ),
            (Self::Cobalt, true) => (
                rgb(0x69, 0xb2, 0xff),
                rgb(0x21, 0x3e, 0x5e),
                rgb(0x07, 0x12, 0x2b),
            ),
            (Self::Iris, false) => (
                rgb(0x63, 0x46, 0xe8),
                rgb(0xef, 0xec, 0xff),
                rgb(0xff, 0xff, 0xff),
            ),
            (Self::Iris, true) => (
                rgb(0xa6, 0x91, 0xff),
                rgb(0x25, 0x1d, 0x47),
                rgb(0x11, 0x09, 0x2e),
            ),
            (Self::Amber, false) => (
                rgb(0xbf, 0x56, 0x0a),
                rgb(0xff, 0xf0, 0xe2),
                rgb(0xff, 0xff, 0xff),
            ),
            (Self::Amber, true) => (
                rgb(0xff, 0x9f, 0x4a),
                rgb(0x3a, 0x23, 0x10),
                rgb(0x26, 0x10, 0x02),
            ),
            (Self::Jade, false) => (
                rgb(0x0a, 0x7a, 0x5e),
                rgb(0xe2, 0xf6, 0xf0),
                rgb(0xff, 0xff, 0xff),
            ),
            (Self::Jade, true) => (
                rgb(0x4c, 0xe0, 0xb3),
                rgb(0x10, 0x33, 0x2a),
                rgb(0x04, 0x24, 0x1b),
            ),
            (Self::Graphite, false) => (
                rgb(0x2c, 0x33, 0x40),
                rgb(0xe9, 0xec, 0xf2),
                rgb(0xff, 0xff, 0xff),
            ),
            (Self::Graphite, true) => (
                rgb(0xd4, 0xdc, 0xe8),
                rgb(0x28, 0x2e, 0x3b),
                rgb(0x10, 0x13, 0x1a),
            ),
        }
    }

    pub fn accent_color(self, dark: bool) -> Color32 {
        self.colors(dark).0
    }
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
            style.spacing.button_padding = egui::vec2(9.0, 5.0);
            style.spacing.item_spacing = egui::vec2(8.0, 6.0);
            style.spacing.interact_size.y = 28.0;
            style.animation_time = 0.16;
        });
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Palette {
    pub is_dark: bool,
    pub bg: Color32,
    pub panel: Color32,
    pub card: Color32,
    pub ink: Color32,
    pub muted: Color32,
    pub line: Color32,
    pub hover: Color32,
    pub accent: Color32,
    pub accent_soft: Color32,
    pub on_accent: Color32,
}

impl Palette {
    pub fn new(accent: Accent, dark: bool) -> Self {
        let (accent, accent_soft, on_accent) = accent.colors(dark);
        let (bg, panel, card, ink, muted, line, hover) = if dark {
            (
                rgb(0x20, 0x21, 0x25),
                rgb(0x27, 0x28, 0x2d),
                rgb(0x30, 0x31, 0x36),
                rgb(0xf5, 0xf5, 0xf7),
                rgb(0xb2, 0xb3, 0xbb),
                rgb(0x40, 0x41, 0x47),
                rgb(0x39, 0x3b, 0x41),
            )
        } else {
            (
                rgb(0xf7, 0xf8, 0xfa),
                rgb(0xef, 0xf1, 0xf5),
                rgb(0xff, 0xff, 0xff),
                rgb(0x22, 0x23, 0x29),
                rgb(0x68, 0x6a, 0x73),
                rgb(0xe5, 0xe6, 0xea),
                rgb(0xeb, 0xed, 0xf2),
            )
        };
        Self {
            is_dark: dark,
            bg,
            panel,
            card,
            ink,
            muted,
            line,
            hover,
            accent,
            accent_soft,
            on_accent,
        }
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
        visuals.panel_fill = self.panel;
        visuals.window_fill = self.card;
        visuals.extreme_bg_color = self.bg;
        visuals.faint_bg_color = self.panel;
        visuals.window_stroke = Stroke::new(1.0, self.line);
        visuals.window_corner_radius = CornerRadius::same(10);
        visuals.menu_corner_radius = CornerRadius::same(8);
        visuals.selection.bg_fill = self.accent;
        visuals.selection.stroke = Stroke::new(1.0, self.on_accent);
        visuals.hyperlink_color = self.accent;

        visuals.widgets.noninteractive.bg_fill = self.panel;
        visuals.widgets.noninteractive.weak_bg_fill = self.panel;
        visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0, self.line);
        visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0, self.ink);

        visuals.widgets.inactive.weak_bg_fill = self.card;
        visuals.widgets.inactive.bg_fill = self.line;
        visuals.widgets.inactive.bg_stroke = Stroke::new(1.0, self.line);
        visuals.widgets.inactive.fg_stroke = Stroke::new(1.0, self.ink);

        visuals.widgets.hovered.weak_bg_fill = self.hover;
        visuals.widgets.hovered.bg_fill = self.hover;
        visuals.widgets.hovered.bg_stroke = Stroke::new(1.0, self.accent);
        visuals.widgets.hovered.fg_stroke = Stroke::new(1.0, self.ink);

        visuals.widgets.active.weak_bg_fill = self.accent_soft;
        visuals.widgets.active.bg_fill = self.accent;
        visuals.widgets.active.bg_stroke = Stroke::new(1.0, self.accent);
        visuals.widgets.active.fg_stroke = Stroke::new(1.0, self.ink);

        visuals.widgets.open = visuals.widgets.hovered;
        for widget in [
            &mut visuals.widgets.inactive,
            &mut visuals.widgets.hovered,
            &mut visuals.widgets.active,
            &mut visuals.widgets.open,
        ] {
            widget.corner_radius = CornerRadius::same(7);
            widget.expansion = 0.0;
        }
        visuals
    }
}

const fn rgb(red: u8, green: u8, blue: u8) -> Color32 {
    Color32::from_rgb(red, green, blue)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_values_are_parsed_and_unknowns_fall_back() {
        assert_eq!(ThemeMode::from_setting("light"), ThemeMode::Light);
        assert_eq!(ThemeMode::from_setting("dark"), ThemeMode::Dark);
        assert_eq!(ThemeMode::from_setting("neon"), ThemeMode::System);
        assert_eq!(Accent::from_setting("jade"), Accent::Jade);
        assert_eq!(Accent::from_setting("magenta"), Accent::Cobalt);
    }

    #[test]
    fn system_mode_uses_detected_background_while_explicit_modes_win() {
        assert!(
            Theme::with(ThemeMode::System, Accent::Cobalt)
                .palette(true)
                .is_dark
        );
        assert!(
            !Theme::with(ThemeMode::System, Accent::Cobalt)
                .palette(false)
                .is_dark
        );
        assert!(
            !Theme::with(ThemeMode::Light, Accent::Cobalt)
                .palette(true)
                .is_dark
        );
        assert!(
            Theme::with(ThemeMode::Dark, Accent::Cobalt)
                .palette(false)
                .is_dark
        );
    }

    #[test]
    fn every_accent_has_light_and_dark_variants() {
        for accent in Accent::ALL {
            let light = Palette::new(accent, false);
            let dark = Palette::new(accent, true);
            assert_ne!(light.accent, dark.accent, "{accent:?}");
            assert!(!light.accent_soft.eq(&dark.accent_soft), "{accent:?}");
        }
        assert_eq!(
            Accent::Cobalt.accent_color(false),
            Color32::from_rgb(0x09, 0x74, 0xe6)
        );
        assert_eq!(
            Accent::Jade.accent_color(true),
            Color32::from_rgb(0x4c, 0xe0, 0xb3)
        );
    }

    #[test]
    fn stored_settings_map_to_theme() {
        let stored = StoredSettings {
            theme: "dark".into(),
            accent: "amber".into(),
            ..StoredSettings::default()
        };
        assert_eq!(
            Theme::from_settings(&stored),
            Theme::with(ThemeMode::Dark, Accent::Amber)
        );
    }

    #[test]
    fn visuals_use_palette_surface_and_accent() {
        let palette = Palette::new(Accent::Iris, true);
        let visuals = palette.visuals();
        assert_eq!(visuals.panel_fill, palette.panel);
        assert_eq!(visuals.selection.bg_fill, palette.accent);
        assert_eq!(visuals.text_color(), palette.ink);
        assert_eq!(visuals.strong_text_color(), palette.ink);
        assert_eq!(visuals.selection.stroke.color, palette.on_accent);
        assert!(visuals.dark_mode);
    }
}
