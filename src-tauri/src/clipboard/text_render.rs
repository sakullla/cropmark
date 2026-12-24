//! R8 剪贴板文本贴图:纯文本排版渲染、颜色块渲染与原文元数据(ADR-9)。
//!
//! - 文本复用 `annotate::raster` 的系统字体管线,按最大宽度换行、按最大行数
//!   截断;截断只影响显示,`RenderedText::text` 始终是完整原文,复制回剪贴板
//!   用原文而不是渲染后的像素;
//! - `#RGB`/`#RRGGBB` 整段匹配时渲染为色块;
//! - 文本贴图的原文以 PNG `iTXt` 元数据随内容文件持久化,重启恢复后仍可复制
//!   回原文;图片/色块不含该元数据,复制为图像。

use ab_glyph::{Font, PxScale, ScaleFont};

use crate::capture::buffer::{encode_png, Frame};
use crate::capture::error::CaptureError;
use crate::settings::{PinTextSize, PinTextTheme};

/// 逻辑像素下的字号与行距;渲染时按目标显示器缩放因子放大保持清晰。
pub const FONT_SIZE: f32 = 20.0;
pub const LINE_HEIGHT: f32 = 1.35;
pub const PADDING: f32 = 18.0;
/// 逻辑像素下的最大文本宽度与最大行数(超出按上限截断并提示)。
pub const MAX_WIDTH: f32 = 520.0;
pub const MAX_LINES: usize = 40;
/// 参与排版的字符上限:只限制布局开销,复制仍回完整原文。
pub const MAX_LAYOUT_CHARS: usize = 8192;
/// 单行短文本的最小卡片宽度。
pub const MIN_WIDTH: f32 = 160.0;
/// 色块逻辑尺寸。
pub const COLOR_BLOCK_WIDTH: f32 = 240.0;
pub const COLOR_BLOCK_HEIGHT: f32 = 160.0;

const LIGHT_BACKGROUND: [u8; 4] = [255, 255, 255, 255];
const LIGHT_TEXT_COLOR: [u8; 4] = [31, 35, 40, 255];
const DARK_BACKGROUND: [u8; 4] = [28, 32, 38, 255];
const DARK_TEXT_COLOR: [u8; 4] = [236, 240, 246, 255];

/// 文本贴图卡片渲染样式（R5：深浅主题 + 紧凑/标准/大号字号）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TextRenderStyle {
    pub theme: PinTextTheme,
    pub size: PinTextSize,
}

impl TextRenderStyle {
    pub fn font_size(self) -> f32 {
        match self.size {
            PinTextSize::Compact => 15.0,
            PinTextSize::Normal => FONT_SIZE,
            PinTextSize::Large => 26.0,
        }
    }

    pub fn colors(self) -> ([u8; 4], [u8; 4]) {
        match self.theme {
            PinTextTheme::Light => (LIGHT_BACKGROUND, LIGHT_TEXT_COLOR),
            PinTextTheme::Dark => (DARK_BACKGROUND, DARK_TEXT_COLOR),
        }
    }
}
/// PNG iTXt 关键词(1–79 个 Latin-1 字符)。
const TEXT_KEYWORD: &str = "cropmark-text";
const PNG_SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];

/// 文本贴图渲染结果;`text` 为完整原文(可能长于显示内容)。
#[derive(Debug, Clone)]
pub struct RenderedText {
    pub frame: Frame,
    pub text: String,
    pub truncated: bool,
}

/// 整段文本匹配 `#RGB` / `#RRGGBB` / `rgb(...)` / `rgba(...)` / `hsl(...)` / `hsla(...)`
/// (大小写不敏感)时返回 RGB;混入其它字符、范围越界或格式非法返回 None。
pub fn parse_color(text: &str) -> Option<[u8; 3]> {
    let trimmed = text.trim();
    if let Some(hex) = trimmed.strip_prefix('#') {
        return parse_hex_rgb(hex);
    }
    let lower = trimmed.to_ascii_lowercase();
    if let Some(inner) = strip_func(&lower, "rgb") {
        return parse_rgb_args(inner, false);
    }
    if let Some(inner) = strip_func(&lower, "rgba") {
        return parse_rgb_args(inner, true);
    }
    if let Some(inner) = strip_func(&lower, "hsl") {
        return parse_hsl_args(inner, false);
    }
    if let Some(inner) = strip_func(&lower, "hsla") {
        return parse_hsl_args(inner, true);
    }
    None
}

fn parse_hex_rgb(hex: &str) -> Option<[u8; 3]> {
    let hex = hex.as_bytes();
    match hex.len() {
        3 => {
            let mut out = [0u8; 3];
            for (index, byte) in hex.iter().enumerate() {
                out[index] = hex_nibble(*byte)? * 17;
            }
            Some(out)
        }
        6 => {
            let mut out = [0u8; 3];
            for index in 0..3 {
                out[index] = (hex_nibble(hex[index * 2])? << 4) | hex_nibble(hex[index * 2 + 1])?;
            }
            Some(out)
        }
        _ => None,
    }
}

fn strip_func<'a>(lower: &'a str, name: &str) -> Option<&'a str> {
    let rest = lower.strip_prefix(name)?;
    let rest = rest.strip_prefix('(')?.strip_suffix(')')?;
    Some(rest.trim())
}

/// 拆分 CSS 颜色参数：支持逗号分隔 `a, b, c` 或空格分隔 `a b c`（以及可选 `/ alpha`）。
fn split_color_args(inner: &str) -> Option<(Vec<&str>, Option<&str>)> {
    if inner.is_empty() {
        return None;
    }
    if inner.contains(',') {
        if inner.contains('/') {
            return None;
        }
        let parts: Vec<&str> = inner.split(',').map(str::trim).collect();
        if parts.iter().any(|p| p.is_empty()) {
            return None;
        }
        return Some((parts, None));
    }
    let (main, alpha) = match inner.split_once('/') {
        Some((left, right)) => {
            let a = right.trim();
            if a.is_empty() || a.contains('/') {
                return None;
            }
            (left.trim(), Some(a))
        }
        None => (inner, None),
    };
    let parts: Vec<&str> = main.split_whitespace().collect();
    if parts.is_empty() {
        return None;
    }
    Some((parts, alpha))
}

fn parse_alpha_arg(token: &str) -> Option<f32> {
    if let Some(pct) = token.strip_suffix('%') {
        let value: f32 = pct.trim().parse().ok()?;
        if value.is_finite() && (0.0..=100.0).contains(&value) {
            return Some(value / 100.0);
        }
        return None;
    }
    let value: f32 = token.parse().ok()?;
    if value.is_finite() && (0.0..=1.0).contains(&value) {
        Some(value)
    } else {
        None
    }
}

fn parse_rgb_channel(token: &str) -> Option<u8> {
    if let Some(pct) = token.strip_suffix('%') {
        let value: f32 = pct.trim().parse().ok()?;
        if value.is_finite() && (0.0..=100.0).contains(&value) {
            return Some((value * 2.55).round().clamp(0.0, 255.0) as u8);
        }
        return None;
    }
    let value: f32 = token.parse().ok()?;
    if value.is_finite() && (0.0..=255.0).contains(&value) {
        Some(value.round() as u8)
    } else {
        None
    }
}

fn parse_rgb_args(inner: &str, allow_fourth_comma: bool) -> Option<[u8; 3]> {
    let (parts, slash_alpha) = split_color_args(inner)?;
    if let Some(alpha) = slash_alpha {
        parse_alpha_arg(alpha)?;
    }
    let channels = match parts.len() {
        3 => &parts[..3],
        4 if (allow_fourth_comma || inner.contains(',')) && slash_alpha.is_none() => {
            parse_alpha_arg(parts[3])?;
            &parts[..3]
        }
        _ => return None,
    };
    Some([
        parse_rgb_channel(channels[0])?,
        parse_rgb_channel(channels[1])?,
        parse_rgb_channel(channels[2])?,
    ])
}

fn parse_percent_unit(token: &str) -> Option<f32> {
    let pct = token.strip_suffix('%')?;
    let value: f32 = pct.trim().parse().ok()?;
    if value.is_finite() && (0.0..=100.0).contains(&value) {
        Some(value / 100.0)
    } else {
        None
    }
}

fn parse_hue_degrees(token: &str) -> Option<f32> {
    let raw = token.strip_suffix("deg").unwrap_or(token).trim();
    let value: f32 = raw.parse().ok()?;
    if value.is_finite() && (-360.0..=360.0).contains(&value) {
        Some(value.rem_euclid(360.0))
    } else {
        None
    }
}

fn parse_hsl_args(inner: &str, allow_fourth_comma: bool) -> Option<[u8; 3]> {
    let (parts, slash_alpha) = split_color_args(inner)?;
    if let Some(alpha) = slash_alpha {
        parse_alpha_arg(alpha)?;
    }
    let channels = match parts.len() {
        3 => &parts[..3],
        4 if (allow_fourth_comma || inner.contains(',')) && slash_alpha.is_none() => {
            parse_alpha_arg(parts[3])?;
            &parts[..3]
        }
        _ => return None,
    };
    let h = parse_hue_degrees(channels[0])?;
    let s = parse_percent_unit(channels[1])?;
    let l = parse_percent_unit(channels[2])?;
    Some(hsl_to_rgb(h, s, l))
}

fn hsl_to_rgb(h: f32, s: f32, l: f32) -> [u8; 3] {
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let x = c * (1.0 - ((h / 60.0) % 2.0 - 1.0).abs());
    let m = l - c / 2.0;
    let (r1, g1, b1) = match h {
        h if h < 60.0 => (c, x, 0.0),
        h if h < 120.0 => (x, c, 0.0),
        h if h < 180.0 => (0.0, c, x),
        h if h < 240.0 => (0.0, x, c),
        h if h < 300.0 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    [
        ((r1 + m) * 255.0).round().clamp(0.0, 255.0) as u8,
        ((g1 + m) * 255.0).round().clamp(0.0, 255.0) as u8,
        ((b1 + m) * 255.0).round().clamp(0.0, 255.0) as u8,
    ]
}

fn hex_nibble(byte: u8) -> Option<u8> {
    (byte as char).to_digit(16).map(|value| value as u8)
}

/// 色块贴图:整块纯色 + 一圈对比边框(浅色配深边、深色配浅边),便于贴到任意背景。
pub fn render_color_block(rgb: [u8; 3], scale: f64) -> Frame {
    let scale = scale.max(0.1) as f32;
    let width = (COLOR_BLOCK_WIDTH * scale).round().max(1.0) as u32;
    let height = (COLOR_BLOCK_HEIGHT * scale).round().max(1.0) as u32;
    let mut rgba = Vec::with_capacity((width * height * 4) as usize);
    for _ in 0..width * height {
        rgba.extend_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
    }
    let border = if is_light(rgb) {
        [0, 0, 0, 64]
    } else {
        [255, 255, 255, 96]
    };
    let thickness = (scale.round().max(1.0) as u32)
        .min(width / 2)
        .min(height / 2)
        .max(1);
    stroke_border(&mut rgba, width, height, thickness, border);
    Frame {
        width,
        height,
        rgba,
        scale: f64::from(scale),
    }
}

fn is_light(rgb: [u8; 3]) -> bool {
    (u32::from(rgb[0]) * 299 + u32::from(rgb[1]) * 587 + u32::from(rgb[2]) * 114) / 1000 > 150
}

fn stroke_border(rgba: &mut [u8], width: u32, height: u32, thickness: u32, color: [u8; 4]) {
    for y in 0..height {
        for x in 0..width {
            if x < thickness || y < thickness || x + thickness >= width || y + thickness >= height {
                let index = ((y * width + x) * 4) as usize;
                blend_pixel(rgba, index, color, 1.0);
            }
        }
    }
}

/// 文本贴图:默认浅色标准字号,按宽度换行、按行数上限截断。
/// 无可用系统字体时返回现有字体缺失错误,由调用方提示。
pub fn render_text(text: &str, scale: f64) -> Result<RenderedText, CaptureError> {
    render_text_styled(text, scale, TextRenderStyle::default())
}

/// 带深浅主题与字号档位的文本贴图渲染（R5）。
pub fn render_text_styled(
    text: &str,
    scale: f64,
    style: TextRenderStyle,
) -> Result<RenderedText, CaptureError> {
    let Some(font) = crate::annotate::raster::ui_font() else {
        return Err(CaptureError::api("error.capture.text_font_missing"));
    };
    let (background, text_color) = style.colors();
    let scale = scale.max(0.1) as f32;
    let size = (style.font_size() * scale).max(1.0);
    let px_scale = PxScale::from(size.round());
    let scaled = font.as_scaled(px_scale);
    let advance = |ch: char| scaled.h_advance(font.glyph_id(ch));
    let normalized = text.replace('\t', "    ");
    let (layout_text, char_capped) = limit_chars(&normalized, MAX_LAYOUT_CHARS);
    let wrapped = wrap_lines(&layout_text, MAX_WIDTH * scale, advance);
    let (mut lines, line_capped) = truncate_lines(wrapped, MAX_LINES);
    if char_capped && !line_capped {
        mark_ellipsis(&mut lines);
    }
    let truncated = char_capped || line_capped;

    let line_height = LINE_HEIGHT * size;
    let padding = (PADDING * scale).max(4.0);
    let mut max_line_width = 0.0f32;
    for line in &lines {
        let mut width = 0.0f32;
        let mut prev: Option<ab_glyph::GlyphId> = None;
        for ch in line.chars() {
            let glyph_id = font.glyph_id(ch);
            if let Some(prev_id) = prev {
                width += scaled.kern(prev_id, glyph_id);
            }
            width += scaled.h_advance(glyph_id);
            prev = Some(glyph_id);
        }
        max_line_width = max_line_width.max(width);
    }
    let width = (max_line_width.min(MAX_WIDTH * scale) + padding * 2.0)
        .max(MIN_WIDTH * scale)
        .ceil() as u32;
    let height = (line_height * lines.len() as f32 + padding * 2.0).ceil() as u32;
    let mut rgba = vec![0u8; width as usize * height as usize * 4];
    for pixel in rgba.chunks_exact_mut(4) {
        pixel.copy_from_slice(&background);
    }

    let baseline = scaled.ascent();
    for (index, line) in lines.iter().enumerate() {
        let mut caret_x = padding.round();
        let caret_y = (padding + index as f32 * line_height + baseline).round();
        let mut prev: Option<ab_glyph::GlyphId> = None;
        for ch in line.chars() {
            let glyph_id = font.glyph_id(ch);
            if let Some(prev_id) = prev {
                caret_x += scaled.kern(prev_id, glyph_id);
            }
            let glyph =
                glyph_id.with_scale_and_position(px_scale, ab_glyph::point(caret_x, caret_y));
            if let Some(outlined) = font.outline_glyph(glyph) {
                let bounds = outlined.px_bounds();
                outlined.draw(|px, py, cover| {
                    let gx = bounds.min.x as i32 + px as i32;
                    let gy = bounds.min.y as i32 + py as i32;
                    draw_text_pixel(&mut rgba, width, height, gx, gy, text_color, cover);
                });
            }
            caret_x += scaled.h_advance(glyph_id);
            prev = Some(glyph_id);
        }
    }

    Ok(RenderedText {
        frame: Frame {
            width,
            height,
            rgba,
            scale: f64::from(scale),
        },
        text: text.to_string(),
        truncated,
    })
}

/// 按测量宽度换行:保留显式换行;单字符超宽时仍单独成行,避免死循环;
/// 末尾换行不产生多余空行。
fn wrap_lines(text: &str, max_width: f32, advance: impl Fn(char) -> f32) -> Vec<String> {
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    let mut lines = Vec::new();
    for raw in normalized.split('\n') {
        if raw.is_empty() {
            lines.push(String::new());
            continue;
        }
        let mut line = String::new();
        let mut width = 0.0f32;
        for ch in raw.chars() {
            let step = advance(ch);
            if !line.is_empty() && width + step > max_width {
                lines.push(std::mem::take(&mut line));
                width = 0.0;
            }
            line.push(ch);
            width += step;
        }
        lines.push(line);
    }
    if normalized.ends_with('\n') && lines.len() > 1 {
        lines.pop();
    }
    if lines.is_empty() {
        lines.push(String::new());
    }
    lines
}

/// 按最大行数截断;截断属实时在最后一行补省略号,提示显示不完整。
fn truncate_lines(mut lines: Vec<String>, max_lines: usize) -> (Vec<String>, bool) {
    let max_lines = max_lines.max(1);
    if lines.len() <= max_lines {
        return (lines, false);
    }
    lines.truncate(max_lines);
    mark_ellipsis(&mut lines);
    (lines, true)
}

fn mark_ellipsis(lines: &mut [String]) {
    if let Some(last) = lines.last_mut() {
        if !last.ends_with('…') {
            last.push('…');
        }
    }
}

/// 布局输入上限:按字符截断并报告是否截断(零宽字符也不会拖垮排版)。
fn limit_chars(text: &str, max_chars: usize) -> (String, bool) {
    if text.chars().count() <= max_chars {
        return (text.to_string(), false);
    }
    (text.chars().take(max_chars).collect(), true)
}

fn draw_text_pixel(
    rgba: &mut [u8],
    width: u32,
    height: u32,
    x: i32,
    y: i32,
    color: [u8; 4],
    cover: f32,
) {
    if x < 0 || y < 0 || x >= width as i32 || y >= height as i32 {
        return;
    }
    let index = ((y as u32 * width + x as u32) * 4) as usize;
    blend_pixel(rgba, index, color, cover);
}

fn blend_pixel(rgba: &mut [u8], index: usize, color: [u8; 4], cover: f32) {
    if index + 3 >= rgba.len() {
        return;
    }
    let alpha = (f32::from(color[3]) / 255.0) * cover.clamp(0.0, 1.0);
    if alpha <= 0.0 {
        return;
    }
    for channel in 0..3 {
        let src = f32::from(color[channel]);
        let dst = f32::from(rgba[index + channel]);
        rgba[index + channel] = (dst * (1.0 - alpha) + src * alpha).round() as u8;
    }
    // 卡片底不透明:文字覆盖后保持不透明,避免 PNG 上出现半透明污点。
    rgba[index + 3] = 255;
}

/// 用 PNG `iTXt` 元数据携带原文编码贴图;元数据写入失败时返回编码错误。
pub fn encode_png_with_text(frame: &Frame, text: &str) -> Result<Vec<u8>, CaptureError> {
    let png = encode_png(frame)?;
    let chunk = itxt_chunk(TEXT_KEYWORD, text);
    insert_before_iend(&png, &chunk).ok_or_else(|| CaptureError::api("error.capture.encode_png"))
}

/// 读取 `cropmark-text` 原文;非本应用写入的 PNG 返回 None。
pub fn extract_text(png: &[u8]) -> Option<String> {
    if png.len() < 8 || png[..8] != PNG_SIGNATURE {
        return None;
    }
    let mut cursor = 8;
    while cursor + 12 <= png.len() {
        let length = u32::from_be_bytes(png.get(cursor..cursor + 4)?.try_into().ok()?) as usize;
        let end = cursor.checked_add(12 + length)?;
        if end > png.len() {
            return None;
        }
        let kind = png.get(cursor + 4..cursor + 8)?;
        if kind == b"iTXt" {
            let payload = png.get(cursor + 8..cursor + 8 + length)?;
            if let Some((keyword, text)) = parse_itxt(payload) {
                if keyword == TEXT_KEYWORD {
                    return Some(text);
                }
            }
        }
        if kind == b"IEND" {
            return None;
        }
        cursor = end;
    }
    None
}

/// 构造 PNG iTXt 块(长度 + 类型 + 数据 + CRC);原文按 UTF-8 原样存放。
fn itxt_chunk(keyword: &str, text: &str) -> Vec<u8> {
    let mut payload = Vec::with_capacity(keyword.len() + text.len() + 5);
    payload.extend_from_slice(keyword.as_bytes());
    payload.push(0);
    payload.push(0); // compression flag:未压缩
    payload.push(0); // compression method
    payload.push(0); // language tag
    payload.push(0); // translated keyword
    payload.extend_from_slice(text.as_bytes());
    let mut chunk = Vec::with_capacity(payload.len() + 12);
    chunk.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    chunk.extend_from_slice(b"iTXt");
    chunk.extend_from_slice(&payload);
    let crc = crc32(&chunk[4..]);
    chunk.extend_from_slice(&crc.to_be_bytes());
    chunk
}

fn parse_itxt(payload: &[u8]) -> Option<(String, String)> {
    let (keyword, rest) = split_nul(payload)?;
    if rest.len() < 2 {
        return None;
    }
    if rest[0] != 0 {
        return None; // 压缩 iTXt 不支持
    }
    let rest = &rest[2..];
    let (_language, rest) = split_nul(rest)?;
    let (_translated, text) = split_nul(rest)?;
    Some((
        String::from_utf8_lossy(keyword).into_owned(),
        String::from_utf8_lossy(text).into_owned(),
    ))
}

fn split_nul(bytes: &[u8]) -> Option<(&[u8], &[u8])> {
    let index = bytes.iter().position(|byte| *byte == 0)?;
    Some((&bytes[..index], &bytes[index + 1..]))
}

/// 把新块放到 IEND 之前,保持 PNG 结构合法。
fn insert_before_iend(png: &[u8], chunk: &[u8]) -> Option<Vec<u8>> {
    if png.len() < 8 || png[..8] != PNG_SIGNATURE {
        return None;
    }
    let mut cursor = 8;
    while cursor + 12 <= png.len() {
        let length = u32::from_be_bytes(png.get(cursor..cursor + 4)?.try_into().ok()?) as usize;
        let end = cursor.checked_add(12 + length)?;
        if end > png.len() {
            return None;
        }
        if png.get(cursor + 4..cursor + 8)? == b"IEND" {
            let mut out = Vec::with_capacity(png.len() + chunk.len());
            out.extend_from_slice(&png[..cursor]);
            out.extend_from_slice(chunk);
            out.extend_from_slice(&png[cursor..]);
            return Some(out);
        }
        cursor = end;
    }
    None
}

/// PNG 块 CRC32(IEEE 多项式,逐位实现,避免引入新依赖)。
fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for byte in bytes {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

#[cfg(test)]
mod tests {
    use super::*;

    fn advance_by(chars: usize) -> impl Fn(char) -> f32 {
        move |_| chars as f32
    }

    #[test]
    fn color_matches_hex_rgb_and_hsl_only() {
        assert_eq!(parse_color("#f00"), Some([255, 0, 0]));
        assert_eq!(parse_color(" #0F0 "), Some([0, 255, 0]));
        assert_eq!(parse_color("#00ff00"), Some([0, 255, 0]));
        assert_eq!(parse_color("#2563EB"), Some([0x25, 0x63, 0xEB]));
        assert_eq!(parse_color("rgb(18, 52, 86)"), Some([18, 52, 86]));
        assert_eq!(parse_color("RGB( 255, 0, 128 )"), Some([255, 0, 128]));
        assert_eq!(parse_color("rgb(18 52 86)"), Some([18, 52, 86]));
        assert_eq!(parse_color("rgba(18, 52, 86, 0.5)"), Some([18, 52, 86]));
        assert_eq!(parse_color("rgb(100%, 0%, 50%)"), Some([255, 0, 128]));
        assert_eq!(parse_color("hsl(0, 100%, 50%)"), Some([255, 0, 0]));
        assert_eq!(parse_color("hsl(120, 100%, 50%)"), Some([0, 255, 0]));
        assert_eq!(parse_color("hsl(240deg, 100%, 50%)"), Some([0, 0, 255]));
        assert_eq!(parse_color("hsl(180, 50%, 40%)"), Some([51, 153, 153]));
        assert_eq!(parse_color("hsl(210, 65%, 20%)"), Some([18, 51, 84]));
        assert_eq!(parse_color("hsla(210, 65%, 20%, 0.8)"), Some([18, 51, 84]));
        assert_eq!(parse_color("#12345"), None);
        assert_eq!(parse_color("#1234567"), None);
        assert_eq!(parse_color("color: #fff"), None);
        assert_eq!(parse_color("fff"), None);
        assert_eq!(parse_color("#ggg"), None);
        assert_eq!(parse_color("rgb(256, 0, 0)"), None);
        assert_eq!(parse_color("rgb(-1, 0, 0)"), None);
        assert_eq!(parse_color("hsl(210, 120%, 20%)"), None);
        assert_eq!(parse_color("hsl(210, 65, 20%)"), None);
        assert_eq!(parse_color(""), None);
    }

    #[test]
    fn render_text_styled_applies_dark_theme_and_font_size_variants() {
        if crate::annotate::raster::ui_font().is_none() {
            return;
        }
        let compact = render_text_styled(
            "Hello",
            1.0,
            TextRenderStyle {
                theme: PinTextTheme::Light,
                size: PinTextSize::Compact,
            },
        )
        .unwrap();
        let dark_large = render_text_styled(
            "Hello",
            1.0,
            TextRenderStyle {
                theme: PinTextTheme::Dark,
                size: PinTextSize::Large,
            },
        )
        .unwrap();
        assert_eq!(&compact.frame.rgba[0..4], &LIGHT_BACKGROUND);
        assert_eq!(&dark_large.frame.rgba[0..4], &DARK_BACKGROUND);
        assert!(dark_large.frame.height > compact.frame.height);
    }

    #[test]
    fn wrap_breaks_long_lines_and_keeps_explicit_breaks() {
        // 每字符宽 10:宽 35 时每行 3 个字符。
        let lines = wrap_lines("abcdef\nxy", 35.0, advance_by(10));
        assert_eq!(lines, vec!["abc", "def", "xy"]);
        // 单个超宽字符仍单独成行,不与下一行死循环。
        let lines = wrap_lines("宽", 5.0, advance_by(10));
        assert_eq!(lines, vec!["宽"]);
        // 末尾换行不产生多余空行;显式空行保留。
        let lines = wrap_lines("a\n\nb\n", 35.0, advance_by(10));
        assert_eq!(lines, vec!["a", "", "b"]);
    }

    #[test]
    fn truncate_caps_lines_and_marks_ellipsis() {
        let lines: Vec<String> = (0..5).map(|index| format!("line{index}")).collect();
        let (kept, truncated) = truncate_lines(lines.clone(), 3);
        assert!(truncated);
        assert_eq!(kept.len(), 3);
        assert_eq!(kept[2], "line2…");
        let (kept, truncated) = truncate_lines(lines, 5);
        assert!(!truncated);
        assert_eq!(kept.len(), 5);
    }

    #[test]
    fn limit_chars_caps_layout_input_but_keeps_short_text_intact() {
        let (text, capped) = limit_chars("abcdef", 6);
        assert_eq!(text, "abcdef");
        assert!(!capped);
        let (text, capped) = limit_chars("abcdef", 3);
        assert_eq!(text, "abc");
        assert!(capped);
        // 多字节字符按字符计数,不按字节截断。
        let (text, capped) = limit_chars("中文文本", 2);
        assert_eq!(text, "中文");
        assert!(capped);
    }

    #[test]
    fn render_text_reports_full_original_and_truncation() {
        if crate::annotate::raster::ui_font().is_none() {
            return; // 无字体环境(部分 CI 容器)仅验证不 panic 的分支。
        }
        let long = "行".repeat(MAX_LINES * 60);
        let rendered = render_text(&long, 1.0).expect("font available");
        assert!(rendered.truncated, "long text must be truncated");
        assert_eq!(rendered.text, long, "copy source keeps the full original");
        assert!(rendered.frame.width > 0 && rendered.frame.height > 0);
        assert_eq!(rendered.frame.scale, 1.0);
    }

    #[test]
    fn render_text_without_font_reports_missing_font() {
        if crate::annotate::raster::ui_font().is_some() {
            return; // 有字体环境走正常渲染分支。
        }
        let error = render_text("hello", 1.0).expect_err("no font");
        assert!(error.message.contains("字体"), "{}", error.message);
    }

    #[test]
    fn color_block_center_keeps_color_and_border_is_visible() {
        let frame = render_color_block([37, 99, 235], 1.0);
        assert_eq!((frame.width, frame.height), (240, 160));
        assert_eq!(frame.scale, 1.0);
        let center = ((80 * frame.width + 120) * 4) as usize;
        assert_eq!(&frame.rgba[center..center + 4], &[37, 99, 235, 255]);
        // 深色块配浅色边框:白色 96/255 叠加在底色上的预览值。
        assert_eq!(&frame.rgba[0..4], &[119, 158, 243, 255]);
        // 缩放后保持等比放大,颜色不变。
        let scaled = render_color_block([240, 240, 240], 2.0);
        assert_eq!((scaled.width, scaled.height), (480, 320));
        let center = ((160 * scaled.width + 240) * 4) as usize;
        assert_eq!(&scaled.rgba[center..center + 4], &[240, 240, 240, 255]);
        // 浅色块配深色边框。
        assert_eq!(&scaled.rgba[0..4], &[180, 180, 180, 255]);
    }

    #[test]
    fn text_metadata_round_trips_through_png() {
        let frame = Frame {
            width: 2,
            height: 1,
            rgba: vec![255, 255, 255, 255, 0, 0, 0, 255],
            scale: 1.0,
        };
        let text = "第一行\nsecond line #fff";
        let png = encode_png_with_text(&frame, text).unwrap();
        assert_eq!(extract_text(&png).as_deref(), Some(text));
        // 元数据不影响像素解码。
        let decoded = crate::capture::buffer::decode_png(&png).unwrap();
        assert_eq!(decoded.rgba, frame.rgba);
        // 普通 PNG 不含元数据。
        let plain = crate::capture::buffer::encode_png(&frame).unwrap();
        assert_eq!(extract_text(&plain), None);
        assert_eq!(extract_text(b"not a png"), None);
        assert_eq!(extract_text(&png[..20]), None);
    }

    #[test]
    fn crc32_matches_the_standard_check_value() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
    }
}
