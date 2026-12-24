//! 导出美化合成（R4, R9, ADR-4）。几何与配色以本模块为准，预览画布与设置缩略图共用同一公式。
//!
//! 支持：
//! - 6 组内置预设、自定义纯色、自定义双色角度渐变、本地图片背景（含模糊/适配/缺失回退与分辨率上限保护）、透明画布；
//! - 画幅比例预设（自适应 / 16:9 / 4:3 / 1:1 / 9:16）；
//! - 内边距（Padding）、内框留白（Inset）、圆角裁切、内框描边、简洁窗口标题栏样机；
//! - 复用工作缓冲区的 3 遍平滑阴影（支持透明画布真 Alpha 投影，可调强度与柔化）；
//! - 可选自定义文字水印（文本、位置、字号、透明度）。

use std::path::Path;

use image::imageops;
use serde::{Deserialize, Serialize};

use crate::annotate::blur::{blur_f32_3pass, blur_rgba_buffer, box_blur_radii_for_sigma};
use crate::annotate::parse_hex_color;
use crate::capture::buffer::Frame;
use crate::capture::error::CaptureError;

pub const MAX_PADDING: u32 = 240;
pub const MAX_RADIUS: u32 = 160;
pub const MAX_INSET: u32 = 64;
pub const MAX_BORDER_WIDTH: f32 = 16.0;
pub const MAX_BG_IMAGE_BLUR: f32 = 32.0;
pub const MAX_WALLPAPER_EDGE: u32 = 2048;
pub const DEFAULT_PRESET: &str = "paper";
pub const DEFAULT_SOLID_COLOR: &str = "#f4f1ea";
pub const DEFAULT_GRADIENT_START: &str = "#38bdf8";
pub const DEFAULT_GRADIENT_END: &str = "#6366f1";
pub const DEFAULT_GRADIENT_ANGLE: f32 = 135.0;
pub const DEFAULT_BORDER_COLOR: &str = "#ffffff";
pub const DEFAULT_SHADOW_STRENGTH: f32 = 0.38;
pub const DEFAULT_SHADOW_BLUR: f32 = 1.0;
pub const MIN_SHADOW_BLUR: f32 = 0.25;
pub const MAX_SHADOW_BLUR: f32 = 2.0;
pub const MIN_WATERMARK_SIZE: f32 = 10.0;
pub const MAX_WATERMARK_SIZE: f32 = 72.0;
pub const DEFAULT_WATERMARK_SIZE: f32 = 16.0;
pub const MIN_WATERMARK_OPACITY: f32 = 0.05;
pub const MAX_WATERMARK_OPACITY: f32 = 1.0;
pub const DEFAULT_WATERMARK_OPACITY: f32 = 0.55;
pub const DEFAULT_WATERMARK_COLOR: &str = "#ffffff";
pub const MAX_WATERMARK_CHARS: usize = 80;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Rgba {
    r: u8,
    g: u8,
    b: u8,
    a: u8,
}

impl Rgba {
    const fn new(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b, a: 255 }
    }

    const fn from_rgb(rgb: [u8; 3]) -> Self {
        Self {
            r: rgb[0],
            g: rgb[1],
            b: rgb[2],
            a: 255,
        }
    }

    fn to_bytes(self) -> [u8; 4] {
        [self.r, self.g, self.b, self.a]
    }
}

struct Preset {
    id: &'static str,
    start: Rgba,
    end: Rgba,
}

const PRESETS: &[Preset] = &[
    Preset {
        id: "paper",
        start: Rgba::new(0xF4, 0xF1, 0xEA),
        end: Rgba::new(0xF4, 0xF1, 0xEA),
    },
    Preset {
        id: "slate",
        start: Rgba::new(0x33, 0x41, 0x55),
        end: Rgba::new(0x33, 0x41, 0x55),
    },
    Preset {
        id: "ink",
        start: Rgba::new(0x0B, 0x12, 0x20),
        end: Rgba::new(0x0B, 0x12, 0x20),
    },
    Preset {
        id: "dawn",
        start: Rgba::new(0xFD, 0xE6, 0x8A),
        end: Rgba::new(0xFB, 0x71, 0x85),
    },
    Preset {
        id: "ocean",
        start: Rgba::new(0x38, 0xBD, 0xF8),
        end: Rgba::new(0x1E, 0x3A, 0x8A),
    },
    Preset {
        id: "dusk",
        start: Rgba::new(0x31, 0x2E, 0x81),
        end: Rgba::new(0xF4, 0x72, 0xB6),
    },
];

/// 本地背景图片的填充适配模式。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackgroundImageFit {
    #[default]
    Cover,
    Contain,
    Stretch,
}

impl BackgroundImageFit {
    pub const ALL: [Self; 3] = [Self::Cover, Self::Contain, Self::Stretch];
}

fn default_solid_color() -> String {
    DEFAULT_SOLID_COLOR.into()
}

fn default_gradient_start() -> String {
    DEFAULT_GRADIENT_START.into()
}

fn default_gradient_end() -> String {
    DEFAULT_GRADIENT_END.into()
}

fn default_gradient_angle() -> f32 {
    DEFAULT_GRADIENT_ANGLE
}

fn default_border_color() -> String {
    DEFAULT_BORDER_COLOR.into()
}

fn default_shadow_strength() -> f32 {
    DEFAULT_SHADOW_STRENGTH
}

fn default_shadow_blur() -> f32 {
    DEFAULT_SHADOW_BLUR
}

fn default_watermark_size() -> f32 {
    DEFAULT_WATERMARK_SIZE
}

fn default_watermark_opacity() -> f32 {
    DEFAULT_WATERMARK_OPACITY
}

fn default_watermark_color() -> String {
    DEFAULT_WATERMARK_COLOR.into()
}

/// 美化画布背景源（向后兼容：旧配置无此字段时默认为 `Preset`）。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum BeautifyBackgroundMode {
    #[default]
    Preset,
    Solid {
        #[serde(default = "default_solid_color")]
        color: String,
    },
    Gradient {
        #[serde(default = "default_gradient_start")]
        start: String,
        #[serde(default = "default_gradient_end")]
        end: String,
        #[serde(default = "default_gradient_angle")]
        angle_deg: f32,
    },
    Image {
        #[serde(default)]
        path: String,
        #[serde(default)]
        blur: f32,
        #[serde(default)]
        fit: BackgroundImageFit,
    },
    Transparent,
}

impl BeautifyBackgroundMode {
    pub fn is_transparent(&self) -> bool {
        matches!(self, Self::Transparent)
    }

    pub fn sanitized(self) -> Self {
        match self {
            Self::Preset => Self::Preset,
            Self::Solid { color } => Self::Solid {
                color: sanitize_hex(&color, DEFAULT_SOLID_COLOR),
            },
            Self::Gradient {
                start,
                end,
                angle_deg,
            } => Self::Gradient {
                start: sanitize_hex(&start, DEFAULT_GRADIENT_START),
                end: sanitize_hex(&end, DEFAULT_GRADIENT_END),
                angle_deg: if angle_deg.is_finite() {
                    angle_deg.rem_euclid(360.0)
                } else {
                    DEFAULT_GRADIENT_ANGLE
                },
            },
            Self::Image { path, blur, fit } => Self::Image {
                path: path.trim().to_string(),
                blur: if blur.is_finite() {
                    blur.clamp(0.0, MAX_BG_IMAGE_BLUR)
                } else {
                    0.0
                },
                fit,
            },
            Self::Transparent => Self::Transparent,
        }
    }
}

/// 画幅比例预设（R4）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BeautifyAspectRatio {
    #[default]
    Auto,
    Ratio16x9,
    Ratio4x3,
    Ratio1x1,
    Ratio9x16,
}

impl BeautifyAspectRatio {
    pub const ALL: [Self; 5] = [
        Self::Auto,
        Self::Ratio16x9,
        Self::Ratio4x3,
        Self::Ratio1x1,
        Self::Ratio9x16,
    ];

    pub fn ratio(self) -> Option<(u32, u32)> {
        match self {
            Self::Auto => None,
            Self::Ratio16x9 => Some((16, 9)),
            Self::Ratio4x3 => Some((4, 3)),
            Self::Ratio1x1 => Some((1, 1)),
            Self::Ratio9x16 => Some((9, 16)),
        }
    }

    pub fn short_label(self) -> Option<&'static str> {
        match self {
            Self::Auto => None,
            Self::Ratio16x9 => Some("16:9"),
            Self::Ratio4x3 => Some("4:3"),
            Self::Ratio1x1 => Some("1:1"),
            Self::Ratio9x16 => Some("9:16"),
        }
    }
}

/// 简洁窗口样机样式（R4）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BeautifyFrameStyle {
    #[default]
    None,
    MacTitlebar,
    MinimalBar,
}

impl BeautifyFrameStyle {
    pub const ALL: [Self; 3] = [Self::None, Self::MacTitlebar, Self::MinimalBar];
}

/// 文字水印位置（R4）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WatermarkPosition {
    TopLeft,
    TopRight,
    BottomLeft,
    #[default]
    BottomRight,
    Center,
}

impl WatermarkPosition {
    pub const ALL: [Self; 5] = [
        Self::TopLeft,
        Self::TopRight,
        Self::BottomLeft,
        Self::BottomRight,
        Self::Center,
    ];
}

/// 自定义文字水印选项（R4）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct WatermarkOptions {
    pub enabled: bool,
    pub text: String,
    pub position: WatermarkPosition,
    #[serde(default = "default_watermark_size")]
    pub font_size: f32,
    #[serde(default = "default_watermark_opacity")]
    pub opacity: f32,
    #[serde(default = "default_watermark_color")]
    pub color: String,
}

impl Default for WatermarkOptions {
    fn default() -> Self {
        Self {
            enabled: false,
            text: String::new(),
            position: WatermarkPosition::BottomRight,
            font_size: DEFAULT_WATERMARK_SIZE,
            opacity: DEFAULT_WATERMARK_OPACITY,
            color: DEFAULT_WATERMARK_COLOR.into(),
        }
    }
}

impl WatermarkOptions {
    pub fn sanitized(self) -> Self {
        let text: String = self
            .text
            .chars()
            .filter(|ch| *ch != '\r' && *ch != '\n')
            .take(MAX_WATERMARK_CHARS)
            .collect();
        Self {
            enabled: self.enabled,
            text,
            position: self.position,
            font_size: if self.font_size.is_finite() {
                self.font_size.clamp(MIN_WATERMARK_SIZE, MAX_WATERMARK_SIZE)
            } else {
                DEFAULT_WATERMARK_SIZE
            },
            opacity: if self.opacity.is_finite() {
                self.opacity
                    .clamp(MIN_WATERMARK_OPACITY, MAX_WATERMARK_OPACITY)
            } else {
                DEFAULT_WATERMARK_OPACITY
            },
            color: sanitize_hex(&self.color, DEFAULT_WATERMARK_COLOR),
        }
    }

    pub fn is_active(&self) -> bool {
        self.enabled && !self.text.trim().is_empty()
    }
}

/// 画布美化参数（向后兼容：所有新增字段均有 `#[serde(default)]`）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct BeautifyOptions {
    pub preset: String,
    pub padding: u32,
    pub radius: u32,
    pub shadow: bool,
    #[serde(default)]
    pub background_mode: BeautifyBackgroundMode,
    #[serde(default)]
    pub aspect_ratio: BeautifyAspectRatio,
    #[serde(default)]
    pub inset: u32,
    #[serde(default)]
    pub border_width: f32,
    #[serde(default = "default_border_color")]
    pub border_color: String,
    #[serde(default)]
    pub frame_style: BeautifyFrameStyle,
    #[serde(default = "default_shadow_strength")]
    pub shadow_strength: f32,
    #[serde(default = "default_shadow_blur")]
    pub shadow_blur: f32,
    #[serde(default)]
    pub watermark: WatermarkOptions,
}

impl Default for BeautifyOptions {
    fn default() -> Self {
        Self {
            preset: DEFAULT_PRESET.into(),
            padding: 32,
            radius: 16,
            shadow: true,
            background_mode: BeautifyBackgroundMode::Preset,
            aspect_ratio: BeautifyAspectRatio::Auto,
            inset: 0,
            border_width: 0.0,
            border_color: DEFAULT_BORDER_COLOR.into(),
            frame_style: BeautifyFrameStyle::None,
            shadow_strength: DEFAULT_SHADOW_STRENGTH,
            shadow_blur: DEFAULT_SHADOW_BLUR,
            watermark: WatermarkOptions::default(),
        }
    }
}

impl BeautifyOptions {
    pub fn sanitized(self) -> Self {
        let preset = if PRESETS.iter().any(|item| item.id == self.preset) {
            self.preset
        } else {
            DEFAULT_PRESET.into()
        };
        Self {
            preset,
            padding: self.padding.min(MAX_PADDING),
            radius: self.radius.min(MAX_RADIUS),
            shadow: self.shadow,
            background_mode: self.background_mode.sanitized(),
            aspect_ratio: self.aspect_ratio,
            inset: self.inset.min(MAX_INSET),
            border_width: if self.border_width.is_finite() {
                self.border_width.clamp(0.0, MAX_BORDER_WIDTH)
            } else {
                0.0
            },
            border_color: sanitize_hex(&self.border_color, DEFAULT_BORDER_COLOR),
            frame_style: self.frame_style,
            shadow_strength: if self.shadow_strength.is_finite() {
                self.shadow_strength.clamp(0.0, 1.0)
            } else {
                DEFAULT_SHADOW_STRENGTH
            },
            shadow_blur: if self.shadow_blur.is_finite() {
                self.shadow_blur.clamp(MIN_SHADOW_BLUR, MAX_SHADOW_BLUR)
            } else {
                DEFAULT_SHADOW_BLUR
            },
            watermark: self.watermark.sanitized(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BeautifyLayout {
    pub padding: u32,
    pub radius: u32,
    pub shadow_margin: u32,
    pub origin_x: u32,
    pub origin_y: u32,
    pub output_width: u32,
    pub output_height: u32,
    pub card_x: u32,
    pub card_y: u32,
    pub card_width: u32,
    pub card_height: u32,
    pub inset: u32,
    pub titlebar_height: u32,
}

/// 默认倍率（`shadow_blur == 1.0`）下的阴影边距。
pub fn shadow_margin(radius: u32, shadow: bool) -> u32 {
    if !shadow {
        return 0;
    }
    (12 + radius / 2).clamp(12, 48)
}

/// 按柔化系数缩放后的阴影边距；默认 `shadow_blur == 1.0` 时与 `shadow_margin` 严格一致。
pub fn shadow_margin_scaled(radius: u32, shadow: bool, shadow_blur: f32) -> u32 {
    if !shadow {
        return 0;
    }
    let base = shadow_margin(radius, true);
    let factor = if shadow_blur.is_finite() {
        shadow_blur.clamp(MIN_SHADOW_BLUR, MAX_SHADOW_BLUR)
    } else {
        DEFAULT_SHADOW_BLUR
    };
    if (factor - 1.0).abs() < 1e-4 {
        return base;
    }
    ((base as f32) * factor).round().clamp(8.0, 96.0) as u32
}

/// 窗口样机顶栏高度（物理像素），预览与导出同源。
pub fn titlebar_height(frame_width: u32, frame_height: u32, style: BeautifyFrameStyle) -> u32 {
    let min_dim = frame_width.min(frame_height);
    if min_dim == 0 {
        return 0;
    }
    match style {
        BeautifyFrameStyle::None => 0,
        BeautifyFrameStyle::MacTitlebar => (min_dim / 12).clamp(22, 38),
        BeautifyFrameStyle::MinimalBar => (min_dim / 16).clamp(16, 28),
    }
}

/// 预设背景的起止 RGB 色值，与 `apply` 渐变渲染同源，未知预设回退到默认预设。
pub fn preset_colors(id: &str) -> ([u8; 3], [u8; 3]) {
    let preset = preset_by_id(id);
    (
        [preset.start.r, preset.start.g, preset.start.b],
        [preset.end.r, preset.end.g, preset.end.b],
    )
}

pub fn parse_rgb_hex(hex: &str, fallback: [u8; 3]) -> [u8; 3] {
    match parse_hex_color(hex) {
        Some([r, g, b, _]) => [r, g, b],
        None => fallback,
    }
}

pub fn parse_rgba_hex(hex: &str, fallback: [u8; 4]) -> [u8; 4] {
    parse_hex_color(hex).unwrap_or(fallback)
}

fn sanitize_hex(input: &str, fallback: &str) -> String {
    let trimmed = input.trim();
    if parse_hex_color(trimmed).is_some() {
        trimmed.to_string()
    } else {
        fallback.to_string()
    }
}

/// 阴影垂直偏移（物理像素），与 `paint_shadow` 同源，供预览 GPU 绘制对齐。
pub fn shadow_offset_y(shadow_margin: u32) -> f32 {
    if shadow_margin == 0 {
        0.0
    } else {
        (shadow_margin / 5).max(1) as f32
    }
}

/// 阴影基础模糊半径（物理像素），与 `paint_shadow` 同源，供预览 GPU 绘制对齐。
pub fn shadow_blur_radius(shadow_margin: u32) -> f32 {
    if shadow_margin == 0 {
        0.0
    } else {
        (shadow_margin / 3).max(1) as f32
    }
}

/// 沿任意角度（CSS 惯例：0°=下到上，90°=左到右，135°=左上到右下）计算线性渐变插值因子 `[0, 1]`。
pub fn gradient_t_angled(x: f32, y: f32, width: f32, height: f32, angle_deg: f32) -> f32 {
    let tx = if width <= 1.0 {
        0.0
    } else {
        (x / (width - 1.0)).clamp(0.0, 1.0)
    };
    let ty = if height <= 1.0 {
        0.0
    } else {
        (y / (height - 1.0)).clamp(0.0, 1.0)
    };
    let rad = angle_deg.to_radians();
    let dx = rad.sin();
    let dy = -rad.cos();
    let half_len = 0.5 * (dx.abs() + dy.abs());
    if half_len <= 1e-6 {
        return (tx + ty) * 0.5;
    }
    let proj = (tx - 0.5) * dx + (ty - 0.5) * dy;
    (proj / (2.0 * half_len) + 0.5).clamp(0.0, 1.0)
}

/// 采样画面四周边缘的平均颜色，用于 Inset 内框背景和窗口样机亮暗适配。
pub fn sample_edge_color(frame: &Frame) -> [u8; 3] {
    if frame.width == 0 || frame.height == 0 || frame.rgba.len() < 4 {
        return [0xF8, 0xFA, 0xFC];
    }
    let w = frame.width as usize;
    let h = frame.height as usize;
    let step_x = (w / 32).max(1);
    let step_y = (h / 32).max(1);
    let mut sum = [0u64; 3];
    let mut count = 0u64;
    let mut add = |x: usize, y: usize| {
        let i = (y * w + x) * 4;
        if i + 3 < frame.rgba.len() && frame.rgba[i + 3] > 16 {
            sum[0] += u64::from(frame.rgba[i]);
            sum[1] += u64::from(frame.rgba[i + 1]);
            sum[2] += u64::from(frame.rgba[i + 2]);
            count += 1;
        }
    };
    for x in (0..w).step_by(step_x) {
        add(x, 0);
        add(x, h - 1);
    }
    for y in (0..h).step_by(step_y) {
        add(0, y);
        add(w - 1, y);
    }
    if count == 0 {
        return [0xF8, 0xFA, 0xFC];
    }
    [
        (sum[0] / count) as u8,
        (sum[1] / count) as u8,
        (sum[2] / count) as u8,
    ]
}

/// 根据边缘色亮度推导窗口样机顶栏底色与底部分割线色。
pub fn titlebar_colors(edge_rgb: [u8; 3]) -> ([u8; 3], [u8; 3]) {
    let luma = 0.299 * f32::from(edge_rgb[0])
        + 0.587 * f32::from(edge_rgb[1])
        + 0.114 * f32::from(edge_rgb[2]);
    if luma < 128.0 {
        ([0x22, 0x27, 0x33], [0x36, 0x3D, 0x4E])
    } else {
        ([0xF1, 0xF3, 0xF7], [0xDC, 0xE1, 0xEA])
    }
}

/// 计算水印文本左上角坐标（物理像素），预览与导出共用。
pub fn watermark_origin(
    canvas_w: f32,
    canvas_h: f32,
    text_w: f32,
    text_h: f32,
    font_size: f32,
    position: WatermarkPosition,
) -> (f32, f32) {
    let margin = (font_size * 0.75).clamp(10.0, 36.0);
    let x = match position {
        WatermarkPosition::TopLeft | WatermarkPosition::BottomLeft => margin,
        WatermarkPosition::TopRight | WatermarkPosition::BottomRight => {
            (canvas_w - text_w - margin).max(margin)
        }
        WatermarkPosition::Center => ((canvas_w - text_w) * 0.5).max(0.0),
    };
    let y = match position {
        WatermarkPosition::TopLeft | WatermarkPosition::TopRight => margin,
        WatermarkPosition::BottomLeft | WatermarkPosition::BottomRight => {
            (canvas_h - text_h - margin).max(margin)
        }
        WatermarkPosition::Center => ((canvas_h - text_h) * 0.5).max(0.0),
    };
    (x, y)
}

/// 检查自定义图片背景路径是否存在且可读；非图片模式或空路径视为无缺失警告。
pub fn background_image_missing(options: &BeautifyOptions) -> bool {
    match &options.background_mode {
        BeautifyBackgroundMode::Image { path, .. } => {
            let trimmed = path.trim();
            !trimmed.is_empty() && !Path::new(trimmed).is_file()
        }
        _ => false,
    }
}

/// 读取、安全降采样、适配裁剪并按需 3 遍模糊本地壁纸背景（供导出与预览缓存共用）。
/// 超出 `MAX_WALLPAPER_EDGE` 的原图先降采样，防止高分辨率壁纸撑爆内存或显存。
pub fn load_background_image_rgba(
    path: &str,
    target_w: u32,
    target_h: u32,
    fit: BackgroundImageFit,
    blur: f32,
    fallback_rgb: [u8; 3],
) -> Result<Vec<u8>, String> {
    let trimmed = path.trim();
    if trimmed.is_empty() || target_w == 0 || target_h == 0 {
        return Err("empty background image path or target".into());
    }
    let bytes = std::fs::read(trimmed).map_err(|err| err.to_string())?;
    let mut decoded = decode_wallpaper_rgba(&bytes)?;
    // 源图分辨率上限保护：最长边不超过 MAX_WALLPAPER_EDGE。
    let max_edge = decoded.width().max(decoded.height());
    if max_edge > MAX_WALLPAPER_EDGE {
        let scale = f64::from(MAX_WALLPAPER_EDGE) / f64::from(max_edge);
        let sw = ((f64::from(decoded.width()) * scale).round() as u32).max(1);
        let sh = ((f64::from(decoded.height()) * scale).round() as u32).max(1);
        decoded = imageops::resize(&decoded, sw, sh, imageops::FilterType::Triangle);
    }

    let mut out = fit_wallpaper_rgba(&decoded, target_w, target_h, fit, fallback_rgb);
    if blur.is_finite() && blur > 0.05 {
        let clamped_blur = blur.clamp(0.0, MAX_BG_IMAGE_BLUR);
        // 大画布背景模糊按工作分辨率上限保护，保持实时响应与低内存。
        let max_blur_edge = 1280u32;
        if target_w.max(target_h) > max_blur_edge {
            let scale = f64::from(max_blur_edge) / f64::from(target_w.max(target_h));
            let bw = ((f64::from(target_w) * scale).round() as u32).max(2);
            let bh = ((f64::from(target_h) * scale).round() as u32).max(2);
            if let Some(img) = image::RgbaImage::from_raw(target_w, target_h, out) {
                let mut small = imageops::resize(&img, bw, bh, imageops::FilterType::Triangle);
                let small_sigma = (clamped_blur * scale as f32).max(0.5);
                blur_rgba_buffer(small.as_mut(), bw as usize, bh as usize, small_sigma);
                let up =
                    imageops::resize(&small, target_w, target_h, imageops::FilterType::Triangle);
                out = up.into_raw();
            } else {
                return Err("background buffer mismatch".into());
            }
        } else {
            blur_rgba_buffer(
                &mut out,
                target_w as usize,
                target_h as usize,
                clamped_blur,
            );
        }
    }
    Ok(out)
}

fn decode_wallpaper_rgba(bytes: &[u8]) -> Result<image::RgbaImage, String> {
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        if let Some(decoded) = webp::Decoder::new(bytes).decode() {
            let (w, h) = (decoded.width(), decoded.height());
            let raw: &[u8] = &decoded;
            if decoded.is_alpha() {
                if let Some(img) = image::RgbaImage::from_raw(w, h, raw.to_vec()) {
                    return Ok(img);
                }
            } else {
                let mut rgba = Vec::with_capacity((w as usize) * (h as usize) * 4);
                for rgb in raw.chunks_exact(3) {
                    rgba.extend_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
                }
                if let Some(img) = image::RgbaImage::from_raw(w, h, rgba) {
                    return Ok(img);
                }
            }
        }
    }
    image::load_from_memory(bytes)
        .map(|img| img.to_rgba8())
        .map_err(|err| err.to_string())
}

fn fit_wallpaper_rgba(
    src: &image::RgbaImage,
    target_w: u32,
    target_h: u32,
    fit: BackgroundImageFit,
    fallback_rgb: [u8; 3],
) -> Vec<u8> {
    let sw = src.width().max(1);
    let sh = src.height().max(1);
    match fit {
        BackgroundImageFit::Stretch => {
            imageops::resize(src, target_w, target_h, imageops::FilterType::Triangle).into_raw()
        }
        BackgroundImageFit::Cover => {
            let scale_x = f64::from(target_w) / f64::from(sw);
            let scale_y = f64::from(target_h) / f64::from(sh);
            let scale = scale_x.max(scale_y);
            let rw = ((f64::from(sw) * scale).ceil() as u32).max(target_w);
            let rh = ((f64::from(sh) * scale).ceil() as u32).max(target_h);
            let resized = imageops::resize(src, rw, rh, imageops::FilterType::Triangle);
            let ox = (rw - target_w) / 2;
            let oy = (rh - target_h) / 2;
            let mut out = vec![0u8; target_w as usize * target_h as usize * 4];
            let raw = resized.as_raw();
            let row_bytes = target_w as usize * 4;
            for y in 0..target_h {
                let src_start = (((oy + y) as usize * rw as usize) + ox as usize) * 4;
                let dst_start = y as usize * row_bytes;
                out[dst_start..dst_start + row_bytes]
                    .copy_from_slice(&raw[src_start..src_start + row_bytes]);
            }
            out
        }
        BackgroundImageFit::Contain => {
            let scale_x = f64::from(target_w) / f64::from(sw);
            let scale_y = f64::from(target_h) / f64::from(sh);
            let scale = scale_x.min(scale_y);
            let rw = ((f64::from(sw) * scale).round() as u32).clamp(1, target_w);
            let rh = ((f64::from(sh) * scale).round() as u32).clamp(1, target_h);
            let resized = imageops::resize(src, rw, rh, imageops::FilterType::Triangle);
            let mut out = Vec::with_capacity(target_w as usize * target_h as usize * 4);
            for _ in 0..(target_w as usize * target_h as usize) {
                out.extend_from_slice(&[fallback_rgb[0], fallback_rgb[1], fallback_rgb[2], 255]);
            }
            let ox = (target_w - rw) / 2;
            let oy = (target_h - rh) / 2;
            let raw = resized.as_raw();
            for y in 0..rh {
                for x in 0..rw {
                    let si = ((y as usize * rw as usize) + x as usize) * 4;
                    let di = (((oy + y) as usize * target_w as usize) + (ox + x) as usize) * 4;
                    let mixed = over(
                        [out[di], out[di + 1], out[di + 2], out[di + 3]],
                        [raw[si], raw[si + 1], raw[si + 2], raw[si + 3]],
                        1.0,
                    );
                    out[di..di + 4].copy_from_slice(&mixed);
                }
            }
            out
        }
    }
}

pub fn layout(width: u32, height: u32, options: &BeautifyOptions) -> BeautifyLayout {
    let options = options.clone().sanitized();
    let padding = options.padding;
    let inset = options.inset;
    let titlebar_h = titlebar_height(width, height, options.frame_style);
    let card_width = width.saturating_add(inset.saturating_mul(2));
    let card_height = height
        .saturating_add(inset.saturating_mul(2))
        .saturating_add(titlebar_h);
    let max_radius = (card_width / 2).min(card_height / 2).min(MAX_RADIUS);
    let radius = options.radius.min(max_radius);
    let shadow_margin = shadow_margin_scaled(radius, options.shadow, options.shadow_blur);
    let base_margin = padding.saturating_add(shadow_margin);
    let base_w = card_width.saturating_add(base_margin.saturating_mul(2));
    let base_h = card_height.saturating_add(base_margin.saturating_mul(2));

    let (output_width, output_height) = if let Some((rw, rh)) = options.aspect_ratio.ratio() {
        let target_w = ((f64::from(base_h) * f64::from(rw) / f64::from(rh)).ceil() as u32).max(1);
        let target_h = ((f64::from(base_w) * f64::from(rh) / f64::from(rw)).ceil() as u32).max(1);
        if target_w >= base_w {
            (target_w.max(base_w), base_h)
        } else {
            (base_w, target_h.max(base_h))
        }
    } else {
        (base_w, base_h)
    };

    let card_x = output_width.saturating_sub(card_width) / 2;
    let card_y = output_height.saturating_sub(card_height) / 2;
    let origin_x = card_x.saturating_add(inset);
    let origin_y = card_y.saturating_add(titlebar_h).saturating_add(inset);

    BeautifyLayout {
        padding,
        radius,
        shadow_margin,
        origin_x,
        origin_y,
        output_width,
        output_height,
        card_x,
        card_y,
        card_width,
        card_height,
        inset,
        titlebar_height: titlebar_h,
    }
}

pub fn apply(frame: &Frame, options: &BeautifyOptions) -> Result<Frame, CaptureError> {
    let options = options.clone().sanitized();
    let geom = layout(frame.width, frame.height, &options);
    if geom.padding == 0
        && geom.radius == 0
        && geom.shadow_margin == 0
        && geom.inset == 0
        && geom.titlebar_height == 0
        && geom.output_width == frame.width
        && geom.output_height == frame.height
        && options.border_width <= 0.0
        && !options.watermark.is_active()
    {
        return Ok(frame.clone());
    }
    let len = byte_len(geom.output_width, geom.output_height)?;
    let mut rgba = vec![0u8; len];
    fill_background(&mut rgba, geom.output_width, geom.output_height, &options);
    if geom.shadow_margin > 0 && options.shadow_strength > 0.0 {
        paint_shadow(&mut rgba, &geom, &options)?;
    }
    let edge_rgb = if geom.inset > 0 || geom.titlebar_height > 0 {
        sample_edge_color(frame)
    } else {
        [0xF8, 0xFA, 0xFC]
    };
    if geom.inset > 0 || geom.titlebar_height > 0 {
        paint_card_chrome(&mut rgba, &geom, &options, edge_rgb);
    }
    composite_frame(&mut rgba, frame, &geom);
    if options.border_width > 0.0 {
        paint_card_border(&mut rgba, &geom, &options);
    }
    if options.watermark.is_active() {
        paint_watermark(&mut rgba, geom.output_width, geom.output_height, &options.watermark);
    }
    Ok(Frame {
        width: geom.output_width,
        height: geom.output_height,
        rgba,
        scale: frame.scale,
    })
}

/// 与预览导出 `compose_output` 同一规则。关闭时原样返回 `frame`。
/// 还要保留未美化帧的调用方必须传入克隆，避免回写冻结画面。
pub fn compose_frame(
    frame: Frame,
    enabled: bool,
    options: &BeautifyOptions,
) -> Result<Frame, CaptureError> {
    if !enabled {
        return Ok(frame);
    }
    apply(&frame, options)
}

fn preset_by_id(id: &str) -> &'static Preset {
    PRESETS
        .iter()
        .find(|item| item.id == id)
        .unwrap_or(&PRESETS[0])
}

fn byte_len(width: u32, height: u32) -> Result<usize, CaptureError> {
    (width as usize)
        .checked_mul(height as usize)
        .and_then(|pixels| pixels.checked_mul(4))
        .filter(|len| *len > 0)
        .ok_or_else(|| CaptureError::api("error.capture.export"))
}

fn fill_background(rgba: &mut [u8], width: u32, height: u32, options: &BeautifyOptions) {
    match &options.background_mode {
        BeautifyBackgroundMode::Preset => {
            fill_preset_background(rgba, width, height, preset_by_id(&options.preset));
        }
        BeautifyBackgroundMode::Solid { color } => {
            let preset = preset_by_id(&options.preset);
            let rgb = parse_rgb_hex(color, [preset.start.r, preset.start.g, preset.start.b]);
            let px = Rgba::from_rgb(rgb).to_bytes();
            for chunk in rgba.chunks_exact_mut(4) {
                chunk.copy_from_slice(&px);
            }
        }
        BeautifyBackgroundMode::Gradient {
            start,
            end,
            angle_deg,
        } => {
            let s = Rgba::from_rgb(parse_rgb_hex(start, [0x38, 0xBD, 0xF8]));
            let e = Rgba::from_rgb(parse_rgb_hex(end, [0x63, 0x66, 0xF1]));
            let w_f = width as f32;
            let h_f = height as f32;
            for y in 0..height {
                for x in 0..width {
                    let t = gradient_t_angled(x as f32, y as f32, w_f, h_f, *angle_deg);
                    let color = lerp(s, e, t);
                    let index = ((y as usize * width as usize) + x as usize) * 4;
                    rgba[index..index + 4].copy_from_slice(&color.to_bytes());
                }
            }
        }
        BeautifyBackgroundMode::Image { path, blur, fit } => {
            let preset = preset_by_id(&options.preset);
            let fallback = [preset.start.r, preset.start.g, preset.start.b];
            match load_background_image_rgba(path, width, height, *fit, *blur, fallback) {
                Ok(img) if img.len() == rgba.len() => rgba.copy_from_slice(&img),
                _ => fill_preset_background(rgba, width, height, preset),
            }
        }
        BeautifyBackgroundMode::Transparent => {
            // 保持全透明 [0, 0, 0, 0]；阴影与画框通过 Porter-Duff over 叠加真透明像素。
        }
    }
}

fn fill_preset_background(rgba: &mut [u8], width: u32, height: u32, preset: &Preset) {
    let solid = preset.start == preset.end;
    if solid {
        let px = preset.start.to_bytes();
        for chunk in rgba.chunks_exact_mut(4) {
            chunk.copy_from_slice(&px);
        }
        return;
    }
    for y in 0..height {
        for x in 0..width {
            let color = lerp(preset.start, preset.end, gradient_t(x, y, width, height));
            let index = ((y as usize * width as usize) + x as usize) * 4;
            rgba[index..index + 4].copy_from_slice(&color.to_bytes());
        }
    }
}

fn gradient_t(x: u32, y: u32, width: u32, height: u32) -> f32 {
    let tx = if width <= 1 {
        0.0
    } else {
        x as f32 / (width - 1) as f32
    };
    let ty = if height <= 1 {
        0.0
    } else {
        y as f32 / (height - 1) as f32
    };
    (tx + ty) * 0.5
}

fn lerp(start: Rgba, end: Rgba, t: f32) -> Rgba {
    let t = t.clamp(0.0, 1.0);
    let channel = |a: u8, b: u8| -> u8 {
        let value = f32::from(a) + (f32::from(b) - f32::from(a)) * t;
        value.round().clamp(0.0, 255.0) as u8
    };
    Rgba {
        r: channel(start.r, end.r),
        g: channel(start.g, end.g),
        b: channel(start.b, end.b),
        a: 255,
    }
}

fn paint_shadow(
    rgba: &mut [u8],
    geom: &BeautifyLayout,
    options: &BeautifyOptions,
) -> Result<(), CaptureError> {
    let width = geom.output_width as usize;
    let height = geom.output_height as usize;
    let mut alpha = vec![0f32; width * height];
    let dy = shadow_offset_y(geom.shadow_margin);
    let radius = geom.radius as f32;
    for y in 0..height {
        for x in 0..width {
            let coverage = round_rect_coverage(
                x as f32 + 0.5 - geom.card_x as f32,
                y as f32 + 0.5 - (geom.card_y as f32 + dy),
                geom.card_width as f32,
                geom.card_height as f32,
                radius,
            );
            if coverage > 0.0 {
                alpha[y * width + x] = coverage;
            }
        }
    }
    // `geom.shadow_margin` 已由 `shadow_margin_scaled` 按 `options.shadow_blur` 线性缩放，
    // 直接取 `shadow_blur_radius(geom.shadow_margin)` 维持 `3 * sigma <= shadow_margin` 不变量，
    // 避免 `shadow_blur > 1.0` 且 `padding == 0` 时阴影尾迹在画布边缘被硬裁切。
    let sigma = shadow_blur_radius(geom.shadow_margin).max(1.0);
    let radii = box_blur_radii_for_sigma(sigma);
    blur_f32_3pass(&mut alpha, width, height, radii);

    let strength = options.shadow_strength.clamp(0.0, 1.0);
    for (index, shade) in alpha.iter().enumerate() {
        let amount = (*shade * strength).clamp(0.0, 1.0);
        if amount <= 0.0 {
            continue;
        }
        let base = index * 4;
        let dst = [
            rgba[base],
            rgba[base + 1],
            rgba[base + 2],
            rgba[base + 3],
        ];
        let mixed = over(dst, [0, 0, 0, 255], amount);
        rgba[base..base + 4].copy_from_slice(&mixed);
    }
    Ok(())
}

fn paint_card_chrome(
    rgba: &mut [u8],
    geom: &BeautifyLayout,
    options: &BeautifyOptions,
    edge_rgb: [u8; 3],
) {
    let radius = geom.radius as f32;
    let card_w = geom.card_width as f32;
    let card_h = geom.card_height as f32;
    let (bar_rgb, sep_rgb) = titlebar_colors(edge_rgb);

    // 填充卡片底色（Inset 区域 + 窗口样机顶栏区域），按外框圆角裁切。
    for ly in 0..geom.card_height {
        let dy = geom.card_y + ly;
        let row_rgb = if ly < geom.titlebar_height {
            if ly + 1 == geom.titlebar_height {
                sep_rgb
            } else {
                bar_rgb
            }
        } else {
            edge_rgb
        };
        for lx in 0..geom.card_width {
            let coverage = if geom.radius == 0 {
                1.0
            } else {
                round_rect_coverage(lx as f32 + 0.5, ly as f32 + 0.5, card_w, card_h, radius)
            };
            if coverage <= 0.0 {
                continue;
            }
            let dx = geom.card_x + lx;
            let dst_index = ((dy as usize * geom.output_width as usize) + dx as usize) * 4;
            let dst = [
                rgba[dst_index],
                rgba[dst_index + 1],
                rgba[dst_index + 2],
                rgba[dst_index + 3],
            ];
            let src = [row_rgb[0], row_rgb[1], row_rgb[2], 255];
            let mixed = if coverage >= 1.0 {
                src
            } else {
                over(dst, src, coverage)
            };
            rgba[dst_index..dst_index + 4].copy_from_slice(&mixed);
        }
    }

    // 绘制极简圆点顶栏。
    if geom.titlebar_height > 0 {
        let dot_colors: [[u8; 3]; 3] = match options.frame_style {
            BeautifyFrameStyle::MacTitlebar => [
                [0xFF, 0x5F, 0x56],
                [0xFF, 0xBD, 0x2E],
                [0x27, 0xC9, 0x3F],
            ],
            BeautifyFrameStyle::MinimalBar => {
                let luma = 0.299 * f32::from(bar_rgb[0])
                    + 0.587 * f32::from(bar_rgb[1])
                    + 0.114 * f32::from(bar_rgb[2]);
                let dot = if luma < 128.0 {
                    [0x64, 0x74, 0x8B]
                } else {
                    [0xB4, 0xBE, 0xCC]
                };
                [dot, dot, dot]
            }
            BeautifyFrameStyle::None => return,
        };
        let bar_h = geom.titlebar_height as f32;
        let dot_r = (bar_h * 0.19).clamp(3.0, 6.5);
        let dot_cy = geom.card_y as f32 + bar_h * 0.5;
        let start_x = geom.card_x as f32 + (bar_h * 0.55).max(dot_r * 2.2);
        let spacing = dot_r * 3.1;
        for (idx, rgb) in dot_colors.into_iter().enumerate() {
            let cx = start_x + idx as f32 * spacing;
            if cx + dot_r < (geom.card_x + geom.card_width) as f32 {
                paint_circle_aa(rgba, geom.output_width, geom.output_height, cx, dot_cy, dot_r, rgb);
            }
        }
    }
}

fn paint_circle_aa(
    rgba: &mut [u8],
    width: u32,
    height: u32,
    cx: f32,
    cy: f32,
    r: f32,
    rgb: [u8; 3],
) {
    let x0 = (cx - r - 1.5).floor().max(0.0) as u32;
    let y0 = (cy - r - 1.5).floor().max(0.0) as u32;
    let x1 = (cx + r + 1.5).ceil().min(width as f32) as u32;
    let y1 = (cy + r + 1.5).ceil().min(height as f32) as u32;
    for py in y0..y1 {
        for px in x0..x1 {
            let dist = (px as f32 + 0.5 - cx).hypot(py as f32 + 0.5 - cy);
            let cov = (r + 0.5 - dist).clamp(0.0, 1.0);
            if cov <= 0.0 {
                continue;
            }
            let idx = ((py as usize * width as usize) + px as usize) * 4;
            let dst = [rgba[idx], rgba[idx + 1], rgba[idx + 2], rgba[idx + 3]];
            let mixed = over(dst, [rgb[0], rgb[1], rgb[2], 255], cov);
            rgba[idx..idx + 4].copy_from_slice(&mixed);
        }
    }
}

fn composite_frame(rgba: &mut [u8], frame: &Frame, geom: &BeautifyLayout) {
    let radius = geom.radius as f32;
    let card_w = geom.card_width as f32;
    let card_h = geom.card_height as f32;
    let offset_x = geom.inset as f32;
    let offset_y = (geom.titlebar_height + geom.inset) as f32;
    for y in 0..frame.height {
        for x in 0..frame.width {
            let coverage = if geom.radius == 0 {
                1.0
            } else {
                round_rect_coverage(
                    x as f32 + offset_x + 0.5,
                    y as f32 + offset_y + 0.5,
                    card_w,
                    card_h,
                    radius,
                )
            };
            if coverage <= 0.0 {
                continue;
            }
            let src_index = ((y as usize * frame.width as usize) + x as usize) * 4;
            let dx = geom.origin_x + x;
            let dy = geom.origin_y + y;
            let dst_index = ((dy as usize * geom.output_width as usize) + dx as usize) * 4;
            let src = [
                frame.rgba[src_index],
                frame.rgba[src_index + 1],
                frame.rgba[src_index + 2],
                frame.rgba[src_index + 3],
            ];
            let dst = [
                rgba[dst_index],
                rgba[dst_index + 1],
                rgba[dst_index + 2],
                rgba[dst_index + 3],
            ];
            let mixed = if coverage >= 1.0 && src[3] == 255 {
                src
            } else {
                over(dst, src, coverage)
            };
            rgba[dst_index..dst_index + 4].copy_from_slice(&mixed);
        }
    }
}

fn paint_card_border(rgba: &mut [u8], geom: &BeautifyLayout, options: &BeautifyOptions) {
    let bw = options.border_width.clamp(0.0, MAX_BORDER_WIDTH);
    if bw <= 0.0 {
        return;
    }
    let border_rgba = parse_rgba_hex(&options.border_color, [255, 255, 255, 255]);
    let card_w = geom.card_width as f32;
    let card_h = geom.card_height as f32;
    let radius = geom.radius as f32;
    for ly in 0..geom.card_height {
        let dy = geom.card_y + ly;
        for lx in 0..geom.card_width {
            let dist = round_rect_sdf(lx as f32 + 0.5, ly as f32 + 0.5, card_w, card_h, radius);
            if dist > 1.0 || dist < -(bw + 1.0) {
                continue;
            }
            let c_out = (0.5 - dist).clamp(0.0, 1.0);
            let c_in = (0.5 - (dist + bw)).clamp(0.0, 1.0);
            let cov = (c_out - c_in).clamp(0.0, 1.0);
            if cov <= 0.0 {
                continue;
            }
            let dx = geom.card_x + lx;
            let idx = ((dy as usize * geom.output_width as usize) + dx as usize) * 4;
            let dst = [rgba[idx], rgba[idx + 1], rgba[idx + 2], rgba[idx + 3]];
            let mixed = over(dst, border_rgba, cov);
            rgba[idx..idx + 4].copy_from_slice(&mixed);
        }
    }
}

fn paint_watermark(rgba: &mut [u8], width: u32, height: u32, watermark: &WatermarkOptions) {
    let text = watermark.text.trim();
    if text.is_empty() {
        return;
    }
    let font_size = watermark
        .font_size
        .clamp(MIN_WATERMARK_SIZE, MAX_WATERMARK_SIZE);
    let opacity = watermark
        .opacity
        .clamp(MIN_WATERMARK_OPACITY, MAX_WATERMARK_OPACITY);
    let (tw, th) = crate::annotate::raster::measure_text_bounds(text, font_size);
    let (wx, wy) = watermark_origin(
        width as f32,
        height as f32,
        tw,
        th,
        font_size,
        watermark.position,
    );
    let rgb = parse_rgb_hex(&watermark.color, [255, 255, 255]);
    let shadow_alpha = (opacity * 0.45 * 255.0).round().clamp(1.0, 255.0) as u8;
    let fg_alpha = (opacity * 255.0).round().clamp(1.0, 255.0) as u8;
    let _ = crate::annotate::raster::draw_text_alpha(
        rgba,
        width,
        height,
        wx + 1.0,
        wy + 1.0,
        text,
        font_size,
        [0, 0, 0, shadow_alpha],
        None,
    );
    let _ = crate::annotate::raster::draw_text_alpha(
        rgba,
        width,
        height,
        wx,
        wy,
        text,
        font_size,
        [rgb[0], rgb[1], rgb[2], fg_alpha],
        None,
    );
}

fn over(dst: [u8; 4], src: [u8; 4], coverage: f32) -> [u8; 4] {
    let src_a = (f32::from(src[3]) / 255.0) * coverage.clamp(0.0, 1.0);
    let dst_a = f32::from(dst[3]) / 255.0;
    let out_a = src_a + dst_a * (1.0 - src_a);
    if out_a <= 0.0 {
        return [0, 0, 0, 0];
    }
    let channel = |s: u8, d: u8| -> u8 {
        let value =
            (f32::from(s) / 255.0) * src_a + (f32::from(d) / 255.0) * dst_a * (1.0 - src_a);
        (value / out_a * 255.0).round().clamp(0.0, 255.0) as u8
    };
    [
        channel(src[0], dst[0]),
        channel(src[1], dst[1]),
        channel(src[2], dst[2]),
        (out_a * 255.0).round().clamp(0.0, 255.0) as u8,
    ]
}

/// 圆角矩形有向距离函数（内部为负，外部为正）。
fn round_rect_sdf(x: f32, y: f32, width: f32, height: f32, radius: f32) -> f32 {
    let radius = radius.clamp(0.0, (width * 0.5).min(height * 0.5));
    let px = x - width * 0.5;
    let py = y - height * 0.5;
    let qx = px.abs() - width * 0.5 + radius;
    let qy = py.abs() - height * 0.5 + radius;
    let outside = qx.max(0.0).hypot(qy.max(0.0));
    let inside = qx.max(qy).min(0.0);
    outside + inside - radius
}

/// 圆角矩形覆盖率。`radius == 0` 时像素中心落在矩形内即为 1。
fn round_rect_coverage(x: f32, y: f32, width: f32, height: f32, radius: f32) -> f32 {
    if width <= 0.0 || height <= 0.0 {
        return 0.0;
    }
    if radius <= 0.0 {
        return if (0.0..width).contains(&x) && (0.0..height).contains(&y) {
            1.0
        } else {
            0.0
        };
    }
    (0.5 - round_rect_sdf(x, y, width, height, radius)).clamp(0.0, 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capture::buffer::{accept_buffer, encode_png, encode_webp, RawBuffer};

    fn solid(width: u32, height: u32, color: [u8; 4]) -> Frame {
        let mut bytes = Vec::with_capacity((width * height * 4) as usize);
        for _ in 0..width * height {
            bytes.extend_from_slice(&color);
        }
        accept_buffer(RawBuffer::ready(width, height, bytes)).unwrap()
    }

    fn pixel(frame: &Frame, x: u32, y: u32) -> [u8; 4] {
        let index = ((y * frame.width + x) * 4) as usize;
        frame.rgba[index..index + 4].try_into().unwrap()
    }

    fn options(preset: &str, padding: u32, radius: u32, shadow: bool) -> BeautifyOptions {
        BeautifyOptions {
            preset: preset.into(),
            padding,
            radius,
            shadow,
            ..Default::default()
        }
    }

    #[test]
    fn zero_options_keep_the_original_frame() {
        let frame = solid(12, 8, [10, 20, 30, 255]);
        let out = apply(&frame, &options("paper", 0, 0, false)).unwrap();
        assert_eq!(out.width, frame.width);
        assert_eq!(out.height, frame.height);
        assert_eq!(out.rgba, frame.rgba);
    }

    #[test]
    fn padding_expands_output_and_corners_are_background() {
        let frame = solid(20, 10, [255, 0, 0, 255]);
        let geom = layout(20, 10, &options("paper", 4, 0, false));
        assert_eq!(geom.output_width, 28);
        assert_eq!(geom.output_height, 18);
        assert_eq!(geom.origin_x, 4);
        let out = apply(&frame, &options("paper", 4, 0, false)).unwrap();
        assert_eq!((out.width, out.height), (28, 18));
        assert_eq!(pixel(&out, 0, 0), [0xF4, 0xF1, 0xEA, 255]);
        assert_eq!(pixel(&out, 27, 17), [0xF4, 0xF1, 0xEA, 255]);
        assert_eq!(pixel(&out, 4, 4), [255, 0, 0, 255]);
        assert_eq!(pixel(&out, 23, 13), [255, 0, 0, 255]);
    }

    #[test]
    fn rounded_corners_reveal_background_without_changing_center() {
        let frame = solid(20, 20, [0, 255, 0, 255]);
        let out = apply(&frame, &options("ink", 0, 8, false)).unwrap();
        assert_eq!((out.width, out.height), (20, 20));
        assert_eq!(pixel(&out, 0, 0), [0x0B, 0x12, 0x20, 255]);
        assert_eq!(pixel(&out, 10, 10), [0, 255, 0, 255]);
    }

    #[test]
    fn shadow_margin_follows_radius_and_grows_the_canvas() {
        assert_eq!(shadow_margin(0, false), 0);
        assert_eq!(shadow_margin(0, true), 12);
        assert_eq!(shadow_margin(8, true), 16);
        assert_eq!(shadow_margin(200, true), 48);
        let geom = layout(20, 20, &options("paper", 0, 8, true));
        assert_eq!(geom.radius, 8);
        assert_eq!(geom.shadow_margin, 16);
        assert_eq!(geom.output_width, 52);
        let frame = solid(20, 20, [0, 0, 255, 255]);
        let out = apply(&frame, &options("paper", 0, 8, true)).unwrap();
        assert_eq!((out.width, out.height), (52, 52));
        assert_eq!(pixel(&out, 0, 0), [0xF4, 0xF1, 0xEA, 255]);
        assert_eq!(
            pixel(&out, geom.origin_x + 10, geom.origin_y + 10),
            [0, 0, 255, 255]
        );
    }

    #[test]
    fn gradient_preset_runs_from_start_to_end() {
        let frame = solid(4, 4, [255, 255, 255, 255]);
        let out = apply(&frame, &options("dawn", 2, 0, false)).unwrap();
        assert_eq!(pixel(&out, 0, 0), [0xFD, 0xE6, 0x8A, 255]);
        let last_x = out.width - 1;
        let last_y = out.height - 1;
        assert_eq!(pixel(&out, last_x, last_y), [0xFB, 0x71, 0x85, 255]);
    }

    #[test]
    fn unknown_preset_and_oversized_options_are_clamped() {
        let dirty = options("nope", 10_000, 10_000, true).sanitized();
        assert_eq!(dirty.preset, "paper");
        assert_eq!(dirty.padding, MAX_PADDING);
        assert_eq!(dirty.radius, MAX_RADIUS);
        let geom = layout(30, 10, &dirty);
        assert_eq!(geom.padding, MAX_PADDING);
        assert_eq!(geom.radius, 5);
    }

    #[test]
    fn preset_colors_and_shadow_helpers_match_rasterizer() {
        assert_eq!(
            preset_colors("dawn"),
            ([0xFD, 0xE6, 0x8A], [0xFB, 0x71, 0x85])
        );
        assert_eq!(preset_colors("unknown"), preset_colors(DEFAULT_PRESET));
        assert_eq!(shadow_offset_y(0), 0.0);
        assert_eq!(shadow_blur_radius(0), 0.0);
        assert_eq!(shadow_offset_y(20), 4.0);
        assert_eq!(shadow_blur_radius(20), 6.0);
    }

    #[test]
    fn legacy_json_deserializes_with_backward_compatible_defaults() {
        let raw = r#"{"preset":"ocean","padding":40,"radius":12,"shadow":true}"#;
        let parsed: BeautifyOptions = serde_json::from_str(raw).unwrap();
        assert_eq!(parsed.preset, "ocean");
        assert_eq!(parsed.padding, 40);
        assert_eq!(parsed.radius, 12);
        assert!(parsed.shadow);
        assert_eq!(parsed.background_mode, BeautifyBackgroundMode::Preset);
        assert_eq!(parsed.aspect_ratio, BeautifyAspectRatio::Auto);
        assert_eq!(parsed.inset, 0);
        assert_eq!(parsed.frame_style, BeautifyFrameStyle::None);
        assert!(!parsed.watermark.enabled);
    }

    #[test]
    fn solid_and_angled_gradient_backgrounds_render_expected_colors() {
        let frame = solid(8, 8, [255, 255, 255, 255]);
        let solid_opt = BeautifyOptions {
            padding: 4,
            radius: 0,
            shadow: false,
            background_mode: BeautifyBackgroundMode::Solid {
                color: "#112233".into(),
            },
            ..Default::default()
        };
        let out = apply(&frame, &solid_opt).unwrap();
        assert_eq!(pixel(&out, 0, 0), [0x11, 0x22, 0x33, 255]);

        // 90° = 左到右线性渐变
        let grad_opt = BeautifyOptions {
            padding: 4,
            radius: 0,
            shadow: false,
            background_mode: BeautifyBackgroundMode::Gradient {
                start: "#ff0000".into(),
                end: "#0000ff".into(),
                angle_deg: 90.0,
            },
            ..Default::default()
        };
        let grad_out = apply(&frame, &grad_opt).unwrap();
        assert_eq!(pixel(&grad_out, 0, 0), [255, 0, 0, 255]);
        assert_eq!(pixel(&grad_out, grad_out.width - 1, 0), [0, 0, 255, 255]);
    }

    #[test]
    fn transparent_canvas_preserves_true_alpha_and_soft_shadow_in_png_and_webp() {
        let frame = solid(24, 24, [40, 120, 220, 255]);
        let opt = BeautifyOptions {
            padding: 16,
            radius: 8,
            shadow: true,
            background_mode: BeautifyBackgroundMode::Transparent,
            shadow_strength: 0.5,
            ..Default::default()
        };
        let geom = layout(24, 24, &opt);
        let out = apply(&frame, &opt).unwrap();
        // 远角保持完全透明（alpha = 0）
        assert_eq!(pixel(&out, 0, 0)[3], 0);
        // 卡片底部正下方阴影区为半透明黑色（0 < alpha < 255）
        let below_card = pixel(&out, geom.card_x + 12, geom.card_y + geom.card_height + 2);
        assert!(
            below_card[3] > 0 && below_card[3] < 255,
            "expected translucent shadow alpha, got {below_card:?}"
        );
        assert_eq!([below_card[0], below_card[1], below_card[2]], [0, 0, 0]);
        // 截图中心完全不透明
        assert_eq!(
            pixel(&out, geom.origin_x + 12, geom.origin_y + 12),
            [40, 120, 220, 255]
        );
        // PNG 与 WebP 均保留透明通道
        let png = encode_png(&out).unwrap();
        assert!(png.starts_with(&[137, 80, 78, 71]));
        let webp_bytes = encode_webp(&out, 85).unwrap();
        let decoded_webp = webp::Decoder::new(&webp_bytes).decode().unwrap();
        assert!(decoded_webp.is_alpha(), "WebP export must retain alpha");
    }

    #[test]
    fn aspect_ratio_presets_expand_and_center_canvas() {
        for (preset, expected_ratio) in [
            (BeautifyAspectRatio::Ratio16x9, 16.0 / 9.0),
            (BeautifyAspectRatio::Ratio4x3, 4.0 / 3.0),
            (BeautifyAspectRatio::Ratio1x1, 1.0),
            (BeautifyAspectRatio::Ratio9x16, 9.0 / 16.0),
        ] {
            let opt = BeautifyOptions {
                padding: 10,
                radius: 8,
                shadow: false,
                aspect_ratio: preset,
                ..Default::default()
            };
            let geom = layout(100, 100, &opt);
            let actual = geom.output_width as f64 / geom.output_height as f64;
            assert!(
                (actual - expected_ratio).abs() < 0.03,
                "preset {preset:?}: expected {expected_ratio}, got {actual} ({}x{})",
                geom.output_width,
                geom.output_height
            );
            // 卡片保持水平与垂直居中
            assert_eq!(geom.card_x, (geom.output_width - geom.card_width) / 2);
            assert_eq!(geom.card_y, (geom.output_height - geom.card_height) / 2);
        }
    }

    #[test]
    fn local_image_background_loads_blurs_and_falls_back_gracefully_when_missing() {
        let dir = std::env::temp_dir().join(format!("cropmark-beautify-bg-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let bg_path = dir.join("wall.png");
        let wall = solid(32, 32, [20, 180, 90, 255]);
        std::fs::write(&bg_path, encode_png(&wall).unwrap()).unwrap();

        let frame = solid(16, 16, [255, 255, 255, 255]);
        let opt = BeautifyOptions {
            padding: 8,
            radius: 0,
            shadow: false,
            background_mode: BeautifyBackgroundMode::Image {
                path: bg_path.to_string_lossy().into_owned(),
                blur: 4.0,
                fit: BackgroundImageFit::Cover,
            },
            ..Default::default()
        };
        assert!(!background_image_missing(&opt));
        let out = apply(&frame, &opt).unwrap();
        assert_eq!(pixel(&out, 0, 0), [20, 180, 90, 255]);

        // 删除壁纸后应优雅回退至预设色且不报错
        let _ = std::fs::remove_file(&bg_path);
        assert!(background_image_missing(&opt));
        let fallback_out = apply(&frame, &opt).unwrap();
        assert_eq!(pixel(&fallback_out, 0, 0), [0xF4, 0xF1, 0xEA, 255]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn frame_style_inset_border_and_watermark_render_visibly() {
        let frame = solid(120, 80, [240, 240, 240, 255]);
        let opt = BeautifyOptions {
            preset: "ink".into(),
            padding: 24,
            radius: 12,
            shadow: false,
            inset: 8,
            border_width: 2.0,
            border_color: "#38bdf8".into(),
            frame_style: BeautifyFrameStyle::MacTitlebar,
            watermark: WatermarkOptions {
                enabled: true,
                text: "Cropmark".into(),
                position: WatermarkPosition::BottomRight,
                font_size: 16.0,
                opacity: 0.9,
                color: "#ffffff".into(),
            },
            ..Default::default()
        };
        let geom = layout(120, 80, &opt);
        assert!(geom.titlebar_height >= 22);
        assert_eq!(geom.card_width, 120 + 16);
        assert_eq!(geom.card_height, 80 + 16 + geom.titlebar_height);

        let out = apply(&frame, &opt).unwrap();
        // 顶栏应出现红色交通灯圆点
        let has_red_dot = (geom.card_y..geom.card_y + geom.titlebar_height).any(|y| {
            (geom.card_x..geom.card_x + geom.card_width).any(|x| {
                let p = pixel(&out, x, y);
                p[0] > 220 && p[1] < 120 && p[2] < 120
            })
        });
        assert!(has_red_dot, "MacTitlebar should render red traffic-light dot");

        // 有水印与无水印输出不同（在存在可用字体时）
        if crate::annotate::raster::ui_font().is_some() {
            let mut no_wm = opt.clone();
            no_wm.watermark.enabled = false;
            let without = apply(&frame, &no_wm).unwrap();
            assert_ne!(out.rgba, without.rgba, "watermark should render pixels");
        }
    }

    #[test]
    fn large_shadow_blur_with_zero_padding_does_not_clip_hard_at_canvas_edge() {
        let frame = solid(80, 60, [240, 240, 240, 255]);
        let opt = BeautifyOptions {
            padding: 0,
            radius: 12,
            shadow: true,
            shadow_strength: 0.6,
            shadow_blur: 2.0,
            background_mode: BeautifyBackgroundMode::Transparent,
            ..Default::default()
        };
        let geom = layout(frame.width, frame.height, &opt);
        let sigma = shadow_blur_radius(geom.shadow_margin);
        assert!(
            sigma * 3.0 <= geom.shadow_margin as f32 + 1.0,
            "3*sigma ({}) must fit inside shadow_margin ({})",
            sigma * 3.0,
            geom.shadow_margin
        );
        let out = apply(&frame, &opt).unwrap();
        // 顶边与左右边最外圈像素应接近完全透明（未发生阴影硬裁切）
        let max_edge_alpha = (0..out.width)
            .map(|x| pixel(&out, x, 0)[3])
            .chain((0..out.height).map(|y| pixel(&out, 0, y)[3]))
            .chain((0..out.height).map(|y| pixel(&out, out.width - 1, y)[3]))
            .max()
            .unwrap_or(0);
        assert!(
            max_edge_alpha <= 8,
            "outer canvas edge alpha should fade smoothly without hard clipping, got {max_edge_alpha}"
        );
    }
}
