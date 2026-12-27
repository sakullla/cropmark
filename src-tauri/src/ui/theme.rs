//! 原生窗口主题。
//!
//! 沿用设置中的 `system | light | dark` 与五种强调色，首帧就用最终配色，
//! 侧栏、卡片、悬浮岛与语义状态共用一组明暗视觉令牌。

use egui::{Color32, CornerRadius, Id, Stroke, Visuals};

use crate::settings::StoredSettings;

const PALETTE_DATA_KEY: &str = "cropmark-active-palette";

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

    /// `(accent, accent_soft, on_accent)`；明暗双模式下均满足高对比度。
    fn colors(self, dark: bool) -> (Color32, Color32, Color32) {
        match (self, dark) {
            (Self::Cobalt, false) => (
                rgb(0x09, 0x74, 0xe6),
                rgb(0xeb, 0xf4, 0xff),
                rgb(0xff, 0xff, 0xff),
            ),
            (Self::Cobalt, true) => (
                rgb(0x69, 0xb2, 0xff),
                rgb(0x1d, 0x36, 0x54),
                rgb(0x07, 0x12, 0x2b),
            ),
            (Self::Iris, false) => (
                rgb(0x63, 0x46, 0xe8),
                rgb(0xf1, 0xee, 0xff),
                rgb(0xff, 0xff, 0xff),
            ),
            (Self::Iris, true) => (
                rgb(0xa6, 0x91, 0xff),
                rgb(0x28, 0x21, 0x4a),
                rgb(0x11, 0x09, 0x2e),
            ),
            (Self::Amber, false) => (
                rgb(0xbf, 0x56, 0x0a),
                rgb(0xff, 0xf2, 0xe5),
                rgb(0xff, 0xff, 0xff),
            ),
            (Self::Amber, true) => (
                rgb(0xff, 0x9f, 0x4a),
                rgb(0x3a, 0x25, 0x12),
                rgb(0x26, 0x10, 0x02),
            ),
            (Self::Jade, false) => (
                rgb(0x0a, 0x7a, 0x5e),
                rgb(0xe6, 0xf7, 0xf2),
                rgb(0xff, 0xff, 0xff),
            ),
            (Self::Jade, true) => (
                rgb(0x4c, 0xe0, 0xb3),
                rgb(0x13, 0x35, 0x2c),
                rgb(0x04, 0x24, 0x1b),
            ),
            (Self::Graphite, false) => (
                rgb(0x2c, 0x33, 0x40),
                rgb(0xeb, 0xef, 0xf6),
                rgb(0xff, 0xff, 0xff),
            ),
            (Self::Graphite, true) => (
                rgb(0xd4, 0xdc, 0xe8),
                rgb(0x2b, 0x31, 0x3d),
                rgb(0x10, 0x13, 0x1a),
            ),
        }
    }

    pub fn accent_color(self, dark: bool) -> Color32 {
        self.colors(dark).0
    }

    pub fn accent_soft_color(self, dark: bool) -> Color32 {
        self.colors(dark).1
    }

    pub fn on_accent_color(self, dark: bool) -> Color32 {
        self.colors(dark).2
    }

    pub fn from_color(color: Color32, dark: bool) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|accent| accent.accent_color(dark) == color)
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

impl Palette {
    pub fn new(accent: Accent, dark: bool) -> Self {
        let (accent, accent_soft, on_accent) = accent.colors(dark);
        if dark {
            Self {
                is_dark: true,
                bg: rgb(0x10, 0x14, 0x1c),
                panel: rgb(0x17, 0x1c, 0x26),
                card: rgb(0x1e, 0x25, 0x31),
                elevated: rgb(0x25, 0x2e, 0x3d),
                ink: rgb(0xf3, 0xf5, 0xf8),
                muted: rgb(0xa4, 0xab, 0xb8),
                line: rgb(0x30, 0x39, 0x48),
                line_strong: rgb(0x49, 0x56, 0x6a),
                hover: rgb(0x30, 0x3b, 0x4d),
                accent,
                accent_soft,
                on_accent,
                success: rgb(0x4a, 0xde, 0x97),
                success_soft: rgb(0x14, 0x32, 0x26),
                warning: rgb(0xfb, 0xbf, 0x47),
                warning_soft: rgb(0x38, 0x2a, 0x12),
                danger: rgb(0xff, 0x7a, 0x7e),
                danger_soft: rgb(0x3d, 0x1a, 0x1e),
                favorite: rgb(0xf8, 0xc6, 0x46),
                favorite_soft: rgb(0x3a, 0x2f, 0x12),
                shadow_alpha: 28,
                floating_shadow_alpha: 64,
            }
        } else {
            Self {
                is_dark: false,
                bg: rgb(0xf4, 0xf6, 0xfa),
                panel: rgb(0xeb, 0xef, 0xf6),
                card: rgb(0xff, 0xff, 0xff),
                elevated: rgb(0xff, 0xff, 0xff),
                ink: rgb(0x17, 0x23, 0x37),
                muted: rgb(0x55, 0x63, 0x79),
                line: rgb(0xdf, 0xe5, 0xef),
                line_strong: rgb(0xc7, 0xcc, 0xd8),
                hover: rgb(0xe6, 0xec, 0xf6),
                accent,
                accent_soft,
                on_accent,
                success: rgb(0x0d, 0x7a, 0x4b),
                success_soft: rgb(0xe6, 0xf7, 0xef),
                warning: rgb(0xb4, 0x53, 0x09),
                warning_soft: rgb(0xfe, 0xf3, 0xe2),
                danger: rgb(0xce, 0x2c, 0x31),
                danger_soft: rgb(0xfd, 0xec, 0xec),
                favorite: rgb(0x9e, 0x5c, 0x00),
                favorite_soft: rgb(0xfe, 0xf6, 0xde),
                shadow_alpha: 10,
                floating_shadow_alpha: 26,
            }
        }
    }

    /// 从 egui 上下文读取当前激活的 `Palette`；若测试未调用 `Theme::apply`，
    /// 则从 `Visuals` 自动推导匹配的明暗与强调色令牌。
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
        let accent = Accent::from_color(visuals.hyperlink_color, dark)
            .or_else(|| Accent::from_color(visuals.selection.bg_fill, dark))
            .unwrap_or(Accent::Cobalt);
        Self::new(accent, dark)
    }

    pub fn active_accent(self) -> Accent {
        Accent::from_color(self.accent, self.is_dark).unwrap_or(Accent::Cobalt)
    }

    /// 根据强调色返回高对比度前景色（优先精确匹配 5 种强调色的 `on_accent`）。
    pub fn on_accent_for(color: Color32, dark: bool) -> Color32 {
        if let Some(accent) = Accent::from_color(color, dark) {
            return accent.on_accent_color(dark);
        }
        let light_fg = rgb(0xff, 0xff, 0xff);
        let dark_fg = rgb(0x10, 0x13, 0x1a);
        if contrast_ratio(color, light_fg) >= contrast_ratio(color, dark_fg) {
            light_fg
        } else {
            dark_fg
        }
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
        rgb(0xff, 0xff, 0xff)
    }

    /// 主强调按钮悬停态背景色：明暗双主题与 `on_accent` 保持 WCAG AA 对比度。
    pub fn accent_hover(self) -> Color32 {
        if self.is_dark {
            blend(self.accent, rgb(0xff, 0xff, 0xff), 0.14)
        } else {
            blend(self.accent, rgb(0x00, 0x00, 0x00), 0.12)
        }
    }

    /// 主强调按钮按下态背景色：明暗双主题与 `on_accent` 保持 WCAG AA 对比度。
    pub fn accent_active(self) -> Color32 {
        if self.is_dark {
            blend(self.accent, rgb(0x00, 0x00, 0x00), 0.12)
        } else {
            blend(self.accent, rgb(0x00, 0x00, 0x00), 0.24)
        }
    }

    /// 侧栏微弱层次渐变，派生自当前明暗表面与强调色，不含硬编码色块。
    pub fn sidebar_wash(self) -> [Color32; 4] {
        let surface = if self.is_dark { self.panel } else { self.card };
        let tint = blend(
            surface,
            self.accent,
            if self.is_dark { 0.06 } else { 0.035 },
        );
        [surface, surface, surface, tint]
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

        // egui 的 `Visuals::strong_text_color()` 直接读取 `widgets.active.fg_stroke`，
        // 因此 `active.fg_stroke` 必须保持 `self.ink`（否则全部 `RichText::strong()` 会隐形）；
        // 同步将 `active.bg_fill` 与 `active.weak_bg_fill` 统一为 `self.accent_soft`，
        // 使按钮/滑块/复选框按下态与强调边框在 5 种强调色明暗模式下均满足 WCAG AA/AAA 对比度，
        // 而强调色实底选中态走 `selection.bg_fill = self.accent` + `selection.stroke = self.on_accent`。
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
    let la = relative_luminance(a);
    let lb = relative_luminance(b);
    let (hi, lo) = if la >= lb { (la, lb) } else { (lb, la) };
    (hi + 0.05) / (lo + 0.05)
}

fn relative_luminance(color: Color32) -> f32 {
    fn channel(value: u8) -> f32 {
        let s = f32::from(value) / 255.0;
        if s <= 0.03928 {
            s / 12.92
        } else {
            ((s + 0.055) / 1.055).powf(2.4)
        }
    }
    0.2126 * channel(color.r()) + 0.7152 * channel(color.g()) + 0.0722 * channel(color.b())
}

fn blend(base: Color32, overlay: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let mix = |a: u8, b: u8| -> u8 {
        (f32::from(a) * (1.0 - t) + f32::from(b) * t)
            .round()
            .clamp(0.0, 255.0) as u8
    };
    rgb(
        mix(base.r(), overlay.r()),
        mix(base.g(), overlay.g()),
        mix(base.b(), overlay.b()),
    )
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
            assert_eq!(Accent::from_color(light.accent, false), Some(accent));
            assert_eq!(Accent::from_color(dark.accent, true), Some(accent));
            assert_eq!(
                Palette::on_accent_for(light.accent, false),
                light.on_accent,
                "{accent:?} light"
            );
            assert_eq!(
                Palette::on_accent_for(dark.accent, true),
                dark.on_accent,
                "{accent:?} dark"
            );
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
    fn every_accent_and_semantic_pair_meets_wcag_aa_contrast() {
        for dark in [false, true] {
            for accent in Accent::ALL {
                let p = Palette::new(accent, dark);
                assert!(
                    contrast_ratio(p.accent, p.on_accent) >= 4.5,
                    "{accent:?} dark={dark} accent/on_accent contrast={:.2}",
                    contrast_ratio(p.accent, p.on_accent)
                );
                let visuals = p.visuals();
                assert_eq!(
                    visuals.strong_text_color(),
                    p.ink,
                    "{accent:?} dark={dark} strong_text_color must remain ink"
                );
                assert!(
                    contrast_ratio(
                        visuals.widgets.active.bg_fill,
                        visuals.widgets.active.fg_stroke.color
                    ) >= 4.5,
                    "{accent:?} dark={dark} active bg_fill contrast={:.2}",
                    contrast_ratio(
                        visuals.widgets.active.bg_fill,
                        visuals.widgets.active.fg_stroke.color
                    )
                );
                assert!(
                    contrast_ratio(
                        visuals.widgets.active.weak_bg_fill,
                        visuals.widgets.active.fg_stroke.color
                    ) >= 4.5,
                    "{accent:?} dark={dark} active weak_bg_fill contrast={:.2}",
                    contrast_ratio(
                        visuals.widgets.active.weak_bg_fill,
                        visuals.widgets.active.fg_stroke.color
                    )
                );
                assert!(
                    contrast_ratio(visuals.selection.bg_fill, visuals.selection.stroke.color)
                        >= 4.5,
                    "{accent:?} dark={dark} selection accent/on_accent contrast={:.2}",
                    contrast_ratio(visuals.selection.bg_fill, visuals.selection.stroke.color)
                );
                assert_ne!(p.accent_hover(), p.accent, "{accent:?} dark={dark} hover");
                assert_ne!(p.accent_active(), p.accent, "{accent:?} dark={dark} active");
                assert_ne!(
                    p.accent_active(),
                    p.accent_hover(),
                    "{accent:?} dark={dark} hover vs active"
                );
                assert!(
                    contrast_ratio(p.accent_hover(), p.on_accent) >= 4.5,
                    "{accent:?} dark={dark} accent_hover/on_accent contrast={:.2}",
                    contrast_ratio(p.accent_hover(), p.on_accent)
                );
                assert!(
                    contrast_ratio(p.accent_active(), p.on_accent) >= 4.5,
                    "{accent:?} dark={dark} accent_active/on_accent contrast={:.2}",
                    contrast_ratio(p.accent_active(), p.on_accent)
                );
                assert!(
                    contrast_ratio(p.accent, p.card) >= 4.5,
                    "{accent:?} dark={dark} accent/card contrast={:.2}",
                    contrast_ratio(p.accent, p.card)
                );
                assert!(
                    contrast_ratio(p.accent, p.elevated) >= 4.5,
                    "{accent:?} dark={dark} accent/elevated contrast={:.2}",
                    contrast_ratio(p.accent, p.elevated)
                );
                assert!(contrast_ratio(p.ink, p.bg) >= 7.0, "ink/bg dark={dark}");
                assert!(contrast_ratio(p.ink, p.card) >= 7.0, "ink/card dark={dark}");
                assert!(
                    contrast_ratio(p.ink, p.elevated) >= 7.0,
                    "ink/elevated dark={dark}"
                );
                assert!(
                    contrast_ratio(p.muted, p.card) >= 4.5,
                    "muted/card dark={dark}"
                );
                assert!(
                    contrast_ratio(p.muted, p.elevated) >= 4.5,
                    "muted/elevated dark={dark}"
                );
                assert!(
                    contrast_ratio(p.success, p.card) >= 4.5
                        && contrast_ratio(p.success, p.success_soft) >= 4.5,
                    "success contrast dark={dark}"
                );
                assert!(
                    contrast_ratio(p.warning, p.card) >= 4.5
                        && contrast_ratio(p.warning, p.warning_soft) >= 4.5,
                    "warning contrast dark={dark}"
                );
                assert!(
                    contrast_ratio(p.danger, p.card) >= 4.5
                        && contrast_ratio(p.danger, p.danger_soft) >= 4.5,
                    "danger contrast dark={dark}"
                );
                assert!(
                    contrast_ratio(p.favorite, p.card) >= 4.5
                        && contrast_ratio(p.favorite, p.favorite_soft) >= 4.5,
                    "favorite contrast dark={dark}"
                );
            }
        }
    }

    #[test]
    fn surface_layers_and_shadow_hierarchy_are_well_ordered() {
        let light = Palette::new(Accent::Cobalt, false);
        assert_ne!(light.bg, light.panel);
        assert_ne!(light.panel, light.card);
        assert_ne!(light.line, light.line_strong);
        assert!(light.floating_shadow_alpha > light.shadow_alpha);

        let dark = Palette::new(Accent::Cobalt, true);
        assert!(relative_luminance(dark.bg) < relative_luminance(dark.panel));
        assert!(relative_luminance(dark.panel) < relative_luminance(dark.card));
        assert!(relative_luminance(dark.card) < relative_luminance(dark.elevated));
        assert!(dark.floating_shadow_alpha > dark.shadow_alpha);
        assert!(dark.shadow_alpha > light.shadow_alpha);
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
    fn visuals_and_context_roundtrip_palette_tokens() {
        let theme = Theme::with(ThemeMode::Dark, Accent::Iris);
        let palette = theme.palette(false);
        let visuals = palette.visuals();
        assert_eq!(visuals.panel_fill, palette.panel);
        assert_eq!(visuals.window_fill, palette.card);
        assert_eq!(visuals.selection.bg_fill, palette.accent);
        assert_eq!(visuals.text_color(), palette.ink);
        assert_eq!(visuals.strong_text_color(), palette.ink);
        assert_eq!(visuals.selection.stroke.color, palette.on_accent);
        assert_eq!(visuals.warn_fg_color, palette.warning);
        assert_eq!(visuals.error_fg_color, palette.danger);
        assert!(visuals.dark_mode);

        let ctx = egui::Context::default();
        theme.apply(&ctx, false);
        assert_eq!(Palette::from_ctx(&ctx), palette);
        assert!((ctx.style_of(ctx.theme()).animation_time - 0.15).abs() < f32::EPSILON);
    }

    #[test]
    fn inactive_default_buttons_are_borderless_while_hover_and_focus_stay_visible() {
        for dark in [false, true] {
            for accent in Accent::ALL {
                let palette = Palette::new(accent, dark);
                let visuals = palette.visuals();
                assert_eq!(
                    visuals.widgets.inactive.weak_bg_fill,
                    Color32::TRANSPARENT,
                    "{accent:?} dark={dark} inactive weak_bg_fill must be transparent"
                );
                assert_eq!(
                    visuals.widgets.inactive.bg_stroke,
                    Stroke::NONE,
                    "{accent:?} dark={dark} inactive bg_stroke must be none"
                );
                assert_eq!(
                    visuals.widgets.inactive.fg_stroke.color, palette.ink,
                    "{accent:?} dark={dark} inactive text must remain ink"
                );
                assert_eq!(
                    visuals.widgets.hovered.weak_bg_fill, palette.hover,
                    "{accent:?} dark={dark} hover must show soft surface"
                );
                assert!(
                    visuals.widgets.hovered.bg_stroke.width > 0.0,
                    "{accent:?} dark={dark} hover stroke must remain visible"
                );
                assert_eq!(
                    visuals.widgets.active.bg_stroke,
                    Stroke::new(1.0, palette.accent),
                    "{accent:?} dark={dark} active/focus stroke must use accent"
                );
                assert_eq!(
                    visuals.selection.stroke,
                    Stroke::new(1.0, palette.on_accent),
                    "{accent:?} dark={dark} selection stroke must remain intact"
                );
            }
        }
    }
}
