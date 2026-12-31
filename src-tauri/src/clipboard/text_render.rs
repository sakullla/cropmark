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
        3 | 4 => {
            if hex.len() == 4 {
                hex_nibble(hex[3])?;
            }
            let mut out = [0u8; 3];
            for index in 0..3 {
                out[index] = hex_nibble(hex[index])? * 17;
            }
            Some(out)
        }
        6 | 8 => {
            if hex.len() == 8 {
                hex_nibble(hex[6])?;
                hex_nibble(hex[7])?;
            }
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
    // 在左下角绘制对比度自适应的十六进制色值标签，中心区域保持纯色不变，便于一眼识别。
    let hex_label = format!("#{:02X}{:02X}{:02X}", rgb[0], rgb[1], rgb[2]);
    let label_size = (13.0 * scale).clamp(11.0, 48.0);
    let pad_x = (10.0 * scale).round();
    let pad_y = (8.0 * scale).round();
    let label_color = if is_light(rgb) {
        [15, 23, 42, 220]
    } else {
        [248, 250, 252, 230]
    };
    let (tw, th) = crate::annotate::raster::measure_text_bounds(&hex_label, label_size);
    let tw = f64::from(tw);
    let th = f64::from(th);
    let lx = pad_x as f64;
    let ly = (f64::from(height) - th - pad_y as f64).max(pad_y as f64);
    let pill_pad_x = (6.0 * scale).round() as i32;
    let pill_pad_y = (3.0 * scale).round() as i32;
    let pill_bg = if is_light(rgb) {
        [255, 255, 255, 145]
    } else {
        [0, 0, 0, 120]
    };
    let x0 = (lx.floor() as i32 - pill_pad_x).max(thickness as i32);
    let y0 = (ly.floor() as i32 - pill_pad_y).max(thickness as i32);
    let x1 = ((lx + tw).ceil() as i32 + pill_pad_x).min((width - thickness) as i32);
    let y1 = ((ly + th).ceil() as i32 + pill_pad_y).min((height - thickness) as i32);
    if x1 > x0 && y1 > y0 {
        for py in y0..y1 {
            for px in x0..x1 {
                let idx = ((py as u32 * width + px as u32) * 4) as usize;
                blend_pixel(&mut rgba, idx, pill_bg, 1.0);
            }
        }
        let hex_str = format!(
            "#{:02x}{:02x}{:02x}{:02x}",
            label_color[0], label_color[1], label_color[2], label_color[3]
        );
        let op = crate::annotate::Annotation::Text {
            x: lx,
            y: ly,
            text: hex_label,
            color: hex_str,
            size: f64::from(label_size),
            background: false,
            stroke: false,
            shadow: false,
        };
        let _ = crate::annotate::raster::apply_annotation(&mut rgba, width, height, 1.0, &op);
    }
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

/// 带深浅主题与字号档位的文本贴图渲染（R5/R10：接通拉丁回退字体与按词边界折行）。
pub fn render_text_styled(
    text: &str,
    scale: f64,
    style: TextRenderStyle,
) -> Result<RenderedText, CaptureError> {
    let fallback = crate::annotate::raster::fallback_latin_font();
    let (primary, fallback, prefer_latin) = match crate::annotate::raster::ui_font() {
        Some(primary) => {
            let prefer_latin = cropmark_core::fonts::system_cjk_font().is_none();
            (primary, fallback, prefer_latin)
        }
        None => match fallback {
            Some(fb) => (fb, None, false),
            None => return Err(CaptureError::api("error.capture.text_font_missing")),
        },
    };
    let (background, text_color) = style.colors();
    let scale = scale.max(0.1) as f32;
    let size = (style.font_size() * scale).max(1.0);
    let px_scale = PxScale::from(size.round());
    let primary_scaled = primary.as_scaled(px_scale);
    let fallback_scaled = fallback.as_ref().map(|font| font.as_scaled(px_scale));

    let resolve_glyph = |ch: char| -> (bool, ab_glyph::GlyphId) {
        let primary_id = primary.glyph_id(ch);
        if let Some(fb) = fallback.as_ref() {
            let fb_id = fb.glyph_id(ch);
            if (prefer_latin && ch.is_ascii() && fb_id.0 != 0)
                || (primary_id.0 == 0 && fb_id.0 != 0)
            {
                return (true, fb_id);
            }
        }
        (false, primary_id)
    };

    let advance = |ch: char| -> f32 {
        let (use_fb, glyph_id) = resolve_glyph(ch);
        if use_fb {
            if let Some(fb_scaled) = fallback_scaled.as_ref() {
                return fb_scaled.h_advance(glyph_id);
            }
        }
        primary_scaled.h_advance(glyph_id)
    };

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
        let mut prev: Option<(bool, ab_glyph::GlyphId)> = None;
        for ch in line.chars() {
            let (use_fb, glyph_id) = resolve_glyph(ch);
            let active_scaled = if use_fb {
                fallback_scaled.as_ref().unwrap_or(&primary_scaled)
            } else {
                &primary_scaled
            };
            if let Some((prev_fb, prev_id)) = prev {
                if prev_fb == use_fb {
                    width += active_scaled.kern(prev_id, glyph_id);
                }
            }
            width += active_scaled.h_advance(glyph_id);
            prev = Some((use_fb, glyph_id));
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

    let baseline = primary_scaled.ascent();
    for (index, line) in lines.iter().enumerate() {
        let mut caret_x = padding.round();
        let caret_y = (padding + index as f32 * line_height + baseline).round();
        let mut prev: Option<(bool, ab_glyph::GlyphId)> = None;
        for ch in line.chars() {
            let (use_fb, glyph_id) = resolve_glyph(ch);
            let active_font = if use_fb {
                fallback.as_ref().unwrap_or(&primary)
            } else {
                &primary
            };
            let active_scaled = if use_fb {
                fallback_scaled.as_ref().unwrap_or(&primary_scaled)
            } else {
                &primary_scaled
            };
            if let Some((prev_fb, prev_id)) = prev {
                if prev_fb == use_fb {
                    caret_x += active_scaled.kern(prev_id, glyph_id);
                }
            }
            let glyph =
                glyph_id.with_scale_and_position(px_scale, ab_glyph::point(caret_x, caret_y));
            if let Some(outlined) = active_font.outline_glyph(glyph) {
                let bounds = outlined.px_bounds();
                outlined.draw(|px, py, cover| {
                    let gx = bounds.min.x as i32 + px as i32;
                    let gy = bounds.min.y as i32 + py as i32;
                    draw_text_pixel(&mut rgba, width, height, gx, gy, text_color, cover);
                });
            }
            caret_x += active_scaled.h_advance(glyph_id);
            prev = Some((use_fb, glyph_id));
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

fn is_cjk_breakable(ch: char) -> bool {
    matches!(
        ch,
        '\u{3000}'..='\u{303F}'
            | '\u{3040}'..='\u{30FF}'
            | '\u{3400}'..='\u{4DBF}'
            | '\u{4E00}'..='\u{9FFF}'
            | '\u{AC00}'..='\u{D7AF}'
            | '\u{F900}'..='\u{FAFF}'
            | '\u{FF00}'..='\u{FFEF}'
    )
}

enum WrapToken<'a> {
    Space(&'a str),
    Cjk(char),
    Word(&'a str),
}

fn tokenize_paragraph(raw: &str) -> Vec<WrapToken<'_>> {
    let mut tokens = Vec::new();
    let mut iter = raw.char_indices().peekable();
    while let Some((start, ch)) = iter.next() {
        if ch.is_whitespace() {
            let mut end = start + ch.len_utf8();
            while let Some(&(next_i, next_ch)) = iter.peek() {
                if next_ch.is_whitespace() {
                    end = next_i + next_ch.len_utf8();
                    iter.next();
                } else {
                    break;
                }
            }
            tokens.push(WrapToken::Space(&raw[start..end]));
        } else if is_cjk_breakable(ch) {
            tokens.push(WrapToken::Cjk(ch));
        } else {
            let mut end = start + ch.len_utf8();
            while let Some(&(next_i, next_ch)) = iter.peek() {
                if !next_ch.is_whitespace() && !is_cjk_breakable(next_ch) {
                    end = next_i + next_ch.len_utf8();
                    iter.next();
                } else {
                    break;
                }
            }
            tokens.push(WrapToken::Word(&raw[start..end]));
        }
    }
    tokens
}

/// 按测量宽度与词边界换行（R10）：
/// - 英文/数字等连续词优先整体移至下一行，避免在行尾截断单词；
/// - 中日韩字符按单字可断行；
/// - 单个超宽词超过 `max_width` 时才降级按字符折行，避免死循环；
/// - 保留显式换行与段落首行缩进；末尾换行不产生多余空行。
fn wrap_lines(text: &str, max_width: f32, advance: impl Fn(char) -> f32) -> Vec<String> {
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    let mut lines = Vec::new();
    let flush_line = |lines: &mut Vec<String>,
                      line: &mut String,
                      width: &mut f32,
                      pushed_in_paragraph: &mut bool| {
        if !line.trim().is_empty() {
            lines.push(std::mem::take(line).trim_end().to_string());
            *pushed_in_paragraph = true;
        } else {
            line.clear();
        }
        *width = 0.0;
    };
    for raw in normalized.split('\n') {
        if raw.is_empty() {
            lines.push(String::new());
            continue;
        }
        let mut line = String::new();
        let mut width = 0.0f32;
        let mut at_paragraph_start = true;
        let mut pushed_in_paragraph = false;
        for token in tokenize_paragraph(raw) {
            match token {
                WrapToken::Space(spaces) => {
                    let token_w: f32 = spaces.chars().map(&advance).sum();
                    if line.is_empty() {
                        if at_paragraph_start {
                            line.push_str(spaces);
                            width += token_w;
                        }
                    } else if width + token_w <= max_width {
                        line.push_str(spaces);
                        width += token_w;
                    } else {
                        flush_line(&mut lines, &mut line, &mut width, &mut pushed_in_paragraph);
                    }
                }
                WrapToken::Cjk(ch) => {
                    let step = advance(ch);
                    if !line.is_empty() && width + step > max_width {
                        flush_line(&mut lines, &mut line, &mut width, &mut pushed_in_paragraph);
                    }
                    line.push(ch);
                    width += step;
                }
                WrapToken::Word(word) => {
                    let token_w: f32 = word.chars().map(&advance).sum();
                    if token_w <= max_width {
                        if !line.is_empty() && width + token_w > max_width {
                            flush_line(&mut lines, &mut line, &mut width, &mut pushed_in_paragraph);
                        }
                        line.push_str(word);
                        width += token_w;
                    } else {
                        // 单个超宽词：先结束当前已有内容，再降级按字符折行。
                        if !line.is_empty() {
                            flush_line(&mut lines, &mut line, &mut width, &mut pushed_in_paragraph);
                        }
                        for ch in word.chars() {
                            let step = advance(ch);
                            if !line.is_empty() && width + step > max_width {
                                lines.push(std::mem::take(&mut line));
                                pushed_in_paragraph = true;
                                width = 0.0;
                            }
                            line.push(ch);
                            width += step;
                        }
                    }
                }
            }
            at_paragraph_start = false;
        }
        if !line.is_empty() || !pushed_in_paragraph {
            lines.push(line);
        }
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

    #[test]
    fn clipboard_text_render_color_wrap_bounds_and_png_metadata() {
        assert_eq!(parse_color("#f00"), Some([255, 0, 0]));
        assert_eq!(parse_color("#f008"), Some([255, 0, 0]));
        assert_eq!(parse_color("#2563EB"), Some([0x25, 0x63, 0xEB]));
        assert_eq!(parse_color("#2563EBCC"), Some([0x25, 0x63, 0xEB]));
        assert_eq!(parse_color("rgba(18, 52, 86, 0.5)"), Some([18, 52, 86]));
        assert_eq!(parse_color("hsl(120, 100%, 50%)"), Some([0, 255, 0]));
        assert_eq!(parse_color("rgb(256, 0, 0)"), None);
        assert_eq!(parse_color("color: #fff"), None);

        assert_eq!(wrap_lines("abcdef\nxy", 35.0, |_| 10.0), vec!["abc", "def", "xy"]);
        assert_eq!(wrap_lines("宽", 5.0, |_| 10.0), vec!["宽"]);
        assert_eq!(wrap_lines("a\n\nb\n", 35.0, |_| 10.0), vec!["a", "", "b"]);
        // R10: 按词边界折行，英文单词不在行尾被截断；中英混排同样保持英文词完整。
        assert_eq!(
            wrap_lines("Hello world test", 105.0, |_| 10.0),
            vec!["Hello", "world test"]
        );
        assert_eq!(
            wrap_lines("这是一段screenshot测试", 120.0, |ch| {
                if is_cjk_breakable(ch) { 20.0 } else { 10.0 }
            }),
            vec!["这是一段", "screenshot测", "试"]
        );
        assert_eq!(
            wrap_lines("hi superlongword", 50.0, |_| 10.0),
            vec!["hi", "super", "longw", "ord"]
        );
        // 尾随超宽空格与超宽首行缩进不产生多余空行；可容纳的首行缩进仍保留。
        assert_eq!(wrap_lines("Hello   ", 50.0, |_| 10.0), vec!["Hello"]);
        assert_eq!(wrap_lines("Hello   \nworld", 50.0, |_| 10.0), vec!["Hello", "world"]);
        assert_eq!(wrap_lines("    Hello", 60.0, |_| 10.0), vec!["Hello"]);
        assert_eq!(wrap_lines("      宽", 60.0, |_| 10.0), vec!["宽"]);
        assert_eq!(wrap_lines("  Hi", 60.0, |_| 10.0), vec!["  Hi"]);
        assert_eq!(wrap_lines("   ", 50.0, |_| 10.0), vec!["   "]);

        let lines: Vec<String> = (0..5).map(|i| format!("line{i}")).collect();
        let (kept, truncated) = truncate_lines(lines, 3);
        assert!(truncated && kept.len() == 3 && kept[2] == "line2…");
        assert_eq!(limit_chars("中文文本", 2), ("中文".to_string(), true));

        let block = render_color_block([37, 99, 235], 1.0);
        assert_eq!((block.width, block.height), (240, 160));
        let center = ((80 * block.width + 120) * 4) as usize;
        assert_eq!(&block.rgba[center..center + 4], &[37, 99, 235, 255]);
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);

        if crate::annotate::raster::ui_font().is_some() {
            let compact = render_text_styled("Hello", 1.0, TextRenderStyle { theme: PinTextTheme::Light, size: PinTextSize::Compact }).unwrap();
            let dark_large = render_text_styled("Hello", 1.0, TextRenderStyle { theme: PinTextTheme::Dark, size: PinTextSize::Large }).unwrap();
            assert_eq!(&compact.frame.rgba[0..4], &LIGHT_BACKGROUND);
            assert_eq!(&dark_large.frame.rgba[0..4], &DARK_BACKGROUND);
            assert!(dark_large.frame.height > compact.frame.height);
        }

        let frame = Frame { width: 2, height: 1, rgba: vec![255, 255, 255, 255, 0, 0, 0, 255], scale: 1.0 };
        let text = "第一行\nsecond line #fff";
        let png = encode_png_with_text(&frame, text).unwrap();
        assert_eq!(extract_text(&png).as_deref(), Some(text));
        assert_eq!(crate::capture::buffer::decode_png(&png).unwrap().rgba, frame.rgba);
        assert_eq!(extract_text(&crate::capture::buffer::encode_png(&frame).unwrap()), None);
    }
}
