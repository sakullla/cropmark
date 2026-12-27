//! 纯色板与主题令牌计算（无 egui 依赖），供 UI 与选区合成器共享。

use crate::i18n;

/// 无 UI 依赖的 sRGB RGBA 颜色。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Rgba {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Rgba {
    pub const fn from_rgb(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b, a: 255 }
    }

    pub const fn from_rgba(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }

    pub const fn to_array(self) -> [u8; 4] {
        [self.r, self.g, self.b, self.a]
    }

    pub fn gamma_multiply(self, factor: f32) -> Self {
        let scale = |c: u8| -> u8 { ((f32::from(c) * factor) + 0.5).clamp(0.0, 255.0) as u8 };
        Self {
            r: scale(self.r),
            g: scale(self.g),
            b: scale(self.b),
            a: scale(self.a),
        }
    }
}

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
        i18n::t(key)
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
        i18n::t(key)
    }

    /// `(accent, accent_soft, on_accent)`；明暗双模式下均满足高对比度。
    pub const fn rgba_triple(self, dark: bool) -> (Rgba, Rgba, Rgba) {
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

    pub const fn accent_rgba(self, dark: bool) -> Rgba {
        self.rgba_triple(dark).0
    }

    pub const fn accent_soft_rgba(self, dark: bool) -> Rgba {
        self.rgba_triple(dark).1
    }

    pub const fn on_accent_rgba(self, dark: bool) -> Rgba {
        self.rgba_triple(dark).2
    }

    pub fn from_rgba(color: Rgba, dark: bool) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|accent| accent.accent_rgba(dark) == color)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CorePalette {
    pub is_dark: bool,
    pub bg: Rgba,
    pub panel: Rgba,
    pub card: Rgba,
    pub elevated: Rgba,
    pub ink: Rgba,
    pub muted: Rgba,
    pub line: Rgba,
    pub line_strong: Rgba,
    pub hover: Rgba,
    pub accent: Rgba,
    pub accent_soft: Rgba,
    pub on_accent: Rgba,
    pub success: Rgba,
    pub success_soft: Rgba,
    pub warning: Rgba,
    pub warning_soft: Rgba,
    pub danger: Rgba,
    pub danger_soft: Rgba,
    pub favorite: Rgba,
    pub favorite_soft: Rgba,
    pub shadow_alpha: u8,
    pub floating_shadow_alpha: u8,
}

impl CorePalette {
    pub const fn new(accent: Accent, dark: bool) -> Self {
        let (accent, accent_soft, on_accent) = accent.rgba_triple(dark);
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

    pub fn active_accent(self) -> Accent {
        Accent::from_rgba(self.accent, self.is_dark).unwrap_or(Accent::Cobalt)
    }

    pub fn on_accent_for(color: Rgba, dark: bool) -> Rgba {
        if let Some(accent) = Accent::from_rgba(color, dark) {
            return accent.on_accent_rgba(dark);
        }
        let light_fg = rgb(0xff, 0xff, 0xff);
        let dark_fg = rgb(0x10, 0x13, 0x1a);
        if contrast_ratio(color, light_fg) >= contrast_ratio(color, dark_fg) {
            light_fg
        } else {
            dark_fg
        }
    }

    pub const fn knob_fill(self) -> Rgba {
        rgb(0xff, 0xff, 0xff)
    }

    pub fn accent_hover(self) -> Rgba {
        if self.is_dark {
            blend(self.accent, rgb(0xff, 0xff, 0xff), 0.14)
        } else {
            blend(self.accent, rgb(0x00, 0x00, 0x00), 0.12)
        }
    }

    pub fn accent_active(self) -> Rgba {
        if self.is_dark {
            blend(self.accent, rgb(0x00, 0x00, 0x00), 0.12)
        } else {
            blend(self.accent, rgb(0x00, 0x00, 0x00), 0.24)
        }
    }

    pub fn sidebar_wash(self) -> [Rgba; 4] {
        let surface = if self.is_dark { self.panel } else { self.card };
        let tint = blend(
            surface,
            self.accent,
            if self.is_dark { 0.06 } else { 0.035 },
        );
        [surface, surface, surface, tint]
    }
}

/// 按 WCAG 2.1 相对亮度计算两色对比度（1.0–21.0）。
pub fn contrast_ratio(a: Rgba, b: Rgba) -> f32 {
    let la = relative_luminance(a);
    let lb = relative_luminance(b);
    let (hi, lo) = if la >= lb { (la, lb) } else { (lb, la) };
    (hi + 0.05) / (lo + 0.05)
}

fn relative_luminance(color: Rgba) -> f32 {
    fn channel(value: u8) -> f32 {
        let s = f32::from(value) / 255.0;
        if s <= 0.03928 {
            s / 12.92
        } else {
            ((s + 0.055) / 1.055).powf(2.4)
        }
    }
    0.2126 * channel(color.r) + 0.7152 * channel(color.g) + 0.0722 * channel(color.b)
}

pub fn blend(base: Rgba, overlay: Rgba, t: f32) -> Rgba {
    let t = t.clamp(0.0, 1.0);
    let mix = |a: u8, b: u8| -> u8 {
        (f32::from(a) * (1.0 - t) + f32::from(b) * t)
            .round()
            .clamp(0.0, 255.0) as u8
    };
    rgb(
        mix(base.r, overlay.r),
        mix(base.g, overlay.g),
        mix(base.b, overlay.b),
    )
}

const fn rgb(r: u8, g: u8, b: u8) -> Rgba {
    Rgba::from_rgb(r, g, b)
}

#[cfg(windows)]
pub fn windows_prefers_dark() -> Option<bool> {
    use winreg::enums::HKEY_CURRENT_USER;
    use winreg::RegKey;
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let key = hkcu
        .open_subkey(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize")
        .ok()?;
    let light: u32 = key.get_value("AppsUseLightTheme").ok()?;
    Some(light == 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn theme_modes_accents_and_wcag_aa_contrast() {
        assert_eq!(ThemeMode::from_setting("light"), ThemeMode::Light);
        assert_eq!(ThemeMode::from_setting("dark"), ThemeMode::Dark);
        assert_eq!(ThemeMode::from_setting("unknown"), ThemeMode::System);
        assert!(ThemeMode::System.is_dark(true));
        assert!(!ThemeMode::Light.is_dark(true));
        assert!(ThemeMode::Dark.is_dark(false));

        assert_eq!(Accent::from_setting("jade"), Accent::Jade);
        assert_eq!(Accent::from_setting("other"), Accent::Cobalt);

        for dark in [false, true] {
            for accent in Accent::ALL {
                let p = CorePalette::new(accent, dark);
                assert_eq!(p.active_accent(), accent);
                assert_eq!(CorePalette::on_accent_for(p.accent, dark), p.on_accent);
                assert!(contrast_ratio(p.accent, p.on_accent) >= 4.5, "{accent:?} dark={dark}");
                assert!(contrast_ratio(p.accent_hover(), p.on_accent) >= 4.5, "{accent:?} hover dark={dark}");
                assert!(contrast_ratio(p.accent_active(), p.on_accent) >= 4.5, "{accent:?} active dark={dark}");
                assert!(contrast_ratio(p.ink, p.card) >= 7.0);
                assert!(contrast_ratio(p.muted, p.card) >= 4.5);
                assert!(contrast_ratio(p.ink, p.accent_soft) >= 4.5);
                assert!(contrast_ratio(p.danger, p.danger_soft) >= 4.5);
                assert!(contrast_ratio(p.success, p.success_soft) >= 4.5);
                assert!(contrast_ratio(p.warning, p.warning_soft) >= 4.5);
            }
        }
    }
}
