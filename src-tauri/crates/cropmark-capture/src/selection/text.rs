//! 选区合成器用的单行文字绘制。
//!
//! 复用 `annotate::raster` 的 ab_glyph 字体管线(同一 `ui_font`),
//! 但允许任意颜色并支持宽度测量,供徽标/放大镜读数/操作条/菜单使用。
//! 不修改 `annotate` 的行为;系统无可用字体时返回测量失败并跳过绘制。

use ab_glyph::{Font, PxScale, ScaleFont};

#[cfg(windows)]
mod gdi;

const LINE_HEIGHT: f32 = 1.25;

pub(crate) fn ui_font() -> Option<cropmark_imaging::annotate::raster::UiFont> {
    cropmark_imaging::annotate::raster::ui_font()
}

fn fallback_latin_font() -> Option<cropmark_imaging::annotate::raster::UiFont> {
    cropmark_imaging::annotate::raster::fallback_latin_font()
}

/// 测量单行文字宽度(物理像素);无字体时返回 None。
pub fn measure_width(text: &str, size: f32) -> Option<f32> {
    let font = ui_font()?;
    let fallback = fallback_latin_font();
    let prefer_latin = cropmark_core::fonts::system_cjk_font().is_none();
    let scale = PxScale::from(size.round());
    let scaled = font.as_scaled(scale);
    let fb_scaled = fallback.as_ref().map(|f| f.as_scaled(scale));
    let mut width = 0.0f32;
    let mut prev: Option<(bool, ab_glyph::GlyphId)> = None;
    for ch in text.chars() {
        let primary_id = font.glyph_id(ch);
        let (use_fb, active_scaled, glyph_id) =
            if let (Some(fb), Some(fbs)) = (fallback.as_ref(), fb_scaled.as_ref()) {
                let fb_id = fb.glyph_id(ch);
                if (prefer_latin && ch.is_ascii() && fb_id.0 != 0)
                    || (primary_id.0 == 0 && fb_id.0 != 0)
                {
                    (true, fbs, fb_id)
                } else {
                    (false, &scaled, primary_id)
                }
            } else {
                (false, &scaled, primary_id)
            };
        if let Some((prev_fb, prev_id)) = prev {
            if prev_fb == use_fb {
                width += active_scaled.kern(prev_id, glyph_id);
            }
        }
        width += active_scaled.h_advance(glyph_id);
        prev = Some((use_fb, glyph_id));
    }
    Some(width)
}

/// 数字和十六进制字母按其中最宽的一格计宽。
/// 拖选时尺寸徽标、移动光标时放大镜色值不再因 `1` 比 `8` 窄而左右跳。
pub fn measure_stable_width(text: &str, size: f32) -> Option<f32> {
    let font = ui_font()?;
    let fallback = fallback_latin_font();
    let prefer_latin = cropmark_core::fonts::system_cjk_font().is_none();
    let scale = PxScale::from(size.round());
    let scaled = font.as_scaled(scale);
    let fb_scaled = fallback.as_ref().map(|f| f.as_scaled(scale));
    let mut slot = 0.0f32;
    for ch in "0123456789ABCDEF".chars() {
        let id = font.glyph_id(ch);
        let adv = if let (Some(fb), Some(fbs)) = (fallback.as_ref(), fb_scaled.as_ref()) {
            let fb_id = fb.glyph_id(ch);
            if (prefer_latin && fb_id.0 != 0) || (id.0 == 0 && fb_id.0 != 0) {
                fbs.h_advance(fb_id)
            } else {
                scaled.h_advance(id)
            }
        } else {
            scaled.h_advance(id)
        };
        slot = slot.max(adv);
    }
    if slot <= 0.0 {
        return measure_width(text, size);
    }
    let mut width = 0.0f32;
    let mut prev: Option<(bool, ab_glyph::GlyphId)> = None;
    for ch in text.chars() {
        let stable = ch.is_ascii_digit() || matches!(ch, 'A'..='F' | 'a'..='f');
        let primary_id = font.glyph_id(ch);
        let (use_fb, active_scaled, glyph_id) =
            if let (Some(fb), Some(fbs)) = (fallback.as_ref(), fb_scaled.as_ref()) {
                let fb_id = fb.glyph_id(ch);
                if (prefer_latin && ch.is_ascii() && fb_id.0 != 0)
                    || (primary_id.0 == 0 && fb_id.0 != 0)
                {
                    (true, fbs, fb_id)
                } else {
                    (false, &scaled, primary_id)
                }
            } else {
                (false, &scaled, primary_id)
            };
        if let Some((prev_fb, prev_id)) = prev {
            if !stable && prev_fb == use_fb {
                width += active_scaled.kern(prev_id, glyph_id);
            }
        }
        if stable {
            width += slot;
            prev = None;
        } else {
            width += active_scaled.h_advance(glyph_id);
            prev = Some((use_fb, glyph_id));
        }
    }
    Some(width)
}

pub fn line_height(size: f32) -> f32 {
    size * LINE_HEIGHT
}

/// 测量多行文本包围盒 `(max_width, total_height)`（按 `\n` 折行，物理像素）；
/// 无字体时返回 None。
pub fn measure_multiline(text: &str, size: f32) -> Option<(f32, f32)> {
    let mut max_w = 0.0f32;
    let mut count = 0usize;
    for line in text.split('\n') {
        let cleaned = line.trim_end_matches('\r');
        max_w = max_w.max(measure_width(cleaned, size)?);
        count += 1;
    }
    let lines = count.max(1) as f32;
    Some((max_w, lines * line_height(size)))
}

/// 计算多行文本中光标前缀末尾相对文本左上角的 `(dx, dy)` 物理像素偏移。
pub fn caret_offset_in_multiline(prefix: &str, size: f32) -> (f32, f32) {
    let line_idx = prefix.bytes().filter(|&b| b == b'\n').count();
    let current_line = prefix
        .rsplit_once('\n')
        .map_or(prefix, |(_, tail)| tail)
        .trim_end_matches('\r');
    let dx = measure_width(current_line, size).unwrap_or(0.0);
    let dy = line_idx as f32 * line_height(size);
    (dx, dy)
}

/// 在 `(x, y)` 按 `\n` 逐行绘制多行标注文字；无字体时返回 false 且不落笔。
#[allow(clippy::too_many_arguments)]
pub fn draw_multiline_text(
    rgba: &mut [u8],
    width: u32,
    height: u32,
    x: f32,
    y: f32,
    text: &str,
    size: f32,
    color: [u8; 4],
) -> bool {
    let step = line_height(size);
    let mut drawn = false;
    for (idx, line) in text.split('\n').enumerate() {
        let cleaned = line.trim_end_matches('\r');
        if draw_text(
            rgba,
            width,
            height,
            x,
            y + idx as f32 * step,
            cleaned,
            size,
            color,
        ) {
            drawn = true;
        }
    }
    drawn
}

/// 光标参考字形:优先方块字,光标与汉字墨迹同高,避免行框高于字面显得过大。
const CARET_REFERENCE_GLYPHS: [char; 3] = ['国', '中', 'M'];

/// 文本光标相对绘制 y(em 顶)的垂直范围:(顶偏移, 高度),物理像素。
/// 取参考字形的墨迹框;无字体或参考字形缺失时回退到 em 盒。
pub fn caret_span(size: f32) -> (f32, f32) {
    let size = size.max(1.0);
    let Some(font) = ui_font() else {
        return (0.0, size);
    };
    let scale = PxScale::from(size.round());
    let scaled = font.as_scaled(scale);
    let baseline = scaled.ascent();
    for reference in CARET_REFERENCE_GLYPHS {
        let glyph_id = font.glyph_id(reference);
        if glyph_id.0 == 0 {
            continue;
        }
        let glyph = glyph_id.with_scale_and_position(scale, ab_glyph::point(0.0, baseline));
        if let Some(outlined) = font.outline_glyph(glyph) {
            let bounds = outlined.px_bounds();
            let height = (bounds.max.y - bounds.min.y).max(1.0);
            if height >= size * 0.5 {
                return (bounds.min.y, height);
            }
        }
    }
    (baseline - size, size)
}

/// 使单行文字的 em 盒垂直中心落在 `center_y` 时的绘制 y(em 顶,即 baseline - ascent)。
/// `draw_text` 把 y 当成 em 顶。descent 为负,em 高是 ascent - descent;
/// 用 ascent + descent 会把中文墨迹压到行框下半。无字体时回退行高居中。
pub fn y_for_center(center_y: f32, size: f32) -> f32 {
    let Some(font) = ui_font() else {
        return center_y - line_height(size) / 2.0;
    };
    let scaled = font.as_scaled(PxScale::from(size.round()));
    center_y - (scaled.ascent() - scaled.descent()) / 2.0
}

/// 在 (x, y)(首字符左上角)绘制单行文字;无字体时返回 false 且不落笔。
#[allow(clippy::too_many_arguments)]
pub fn draw_text(
    rgba: &mut [u8],
    width: u32,
    height: u32,
    x: f32,
    y: f32,
    text: &str,
    size: f32,
    color: [u8; 4],
) -> bool {
    let Some(font) = ui_font() else {
        return false;
    };
    let fallback = fallback_latin_font();
    let prefer_latin = cropmark_core::fonts::system_cjk_font().is_none();
    let scale = PxScale::from(size.round());
    let scaled = font.as_scaled(scale);
    let fb_scaled = fallback.as_ref().map(|f| f.as_scaled(scale));
    // 基线钉在整数像素上。落在半像素上时,汉字的横画会铺成两行灰边。
    let mut caret_x = x;
    let caret_y = (y + scaled.ascent()).round();
    let mut prev: Option<(bool, ab_glyph::GlyphId)> = None;
    for ch in text.chars() {
        if ch == '\r' || ch == '\n' {
            continue;
        }
        let primary_id = font.glyph_id(ch);
        let (use_fb, active_font, active_scaled, glyph_id) =
            if let (Some(fb), Some(fbs)) = (fallback.as_ref(), fb_scaled.as_ref()) {
                let fb_id = fb.glyph_id(ch);
                if (prefer_latin && ch.is_ascii() && fb_id.0 != 0)
                    || (primary_id.0 == 0 && fb_id.0 != 0)
                {
                    (true, fb, fbs, fb_id)
                } else {
                    (false, &font, &scaled, primary_id)
                }
            } else {
                (false, &font, &scaled, primary_id)
            };
        if let Some((prev_fb, prev_id)) = prev {
            if prev_fb == use_fb {
                caret_x += active_scaled.kern(prev_id, glyph_id);
            }
        }
        let glyph =
            glyph_id.with_scale_and_position(scale, ab_glyph::point(caret_x.round(), caret_y));
        if let Some(outlined) = active_font.outline_glyph(glyph) {
            let bounds = outlined.px_bounds();
            outlined.draw(|px, py, cover| {
                let gx = bounds.min.x as i32 + px as i32;
                let gy = bounds.min.y as i32 + py as i32;
                blend_pixel(rgba, width, height, gx, gy, color, cover);
            });
        }
        caret_x += active_scaled.h_advance(glyph_id);
        prev = Some((use_fb, glyph_id));
    }
    true
}

/// 菜单文字只画一遍。再偏 1 像素描第二遍会让汉字横画变成双影。
#[allow(clippy::too_many_arguments)]
pub fn draw_text_bold(
    rgba: &mut [u8],
    width: u32,
    height: u32,
    x: f32,
    y: f32,
    text: &str,
    size: f32,
    color: [u8; 4],
) -> bool {
    draw_ui_text(rgba, width, height, x.round(), y, text, size, color)
}

// ---- chrome 文字(工具条名称、菜单、徽标、提示、放大镜读数) ----
// Windows 走 GDI hinting 光栅化，笔画对齐像素网格；其它平台和 GDI 失败时回退
// ab_glyph。测量与绘制必须走同一后端，版面宽度才和画出来的字一致。
// 标注文字不走这里：它要和导出时的 ab_glyph 栅格化保持一致。

/// chrome 文字宽度(物理像素)。
pub fn measure_ui_width(text: &str, size: f32) -> Option<f32> {
    #[cfg(windows)]
    if let Some(width) = gdi::measure_width(text, size) {
        return Some(width);
    }
    measure_width(text, size)
}

/// 将单行 chrome 文字按目标最大物理宽度截断并在尾部追加 `…`。
/// 超出宽度时按字符边界二分截断，确保返回值测量宽度不超过 `max_width`；
/// 当 `max_width` 甚至容不下省略号时返回空串，绝不在 UTF-8 多字节中间切分。
pub fn truncate_with_ellipsis(text: &str, size: f32, max_width: f32) -> String {
    if text.is_empty() || !max_width.is_finite() || max_width <= 0.0 {
        return String::new();
    }
    let measure = |sample: &str| {
        measure_ui_width(sample, size)
            .unwrap_or_else(|| sample.chars().count() as f32 * size * 0.65)
    };
    if measure(text) <= max_width {
        return text.to_string();
    }
    const ELLIPSIS: &str = "…";
    if measure(ELLIPSIS) > max_width {
        return String::new();
    }
    let boundaries: Vec<usize> = text
        .char_indices()
        .map(|(idx, _)| idx)
        .chain(std::iter::once(text.len()))
        .collect();
    let mut low = 0usize;
    let mut high = boundaries.len().saturating_sub(1);
    while low < high {
        let mid = low + (high - low).div_ceil(2);
        let candidate = format!("{}{}", &text[..boundaries[mid]], ELLIPSIS);
        if measure(&candidate) <= max_width {
            low = mid;
        } else {
            high = mid - 1;
        }
    }
    let prefix = text[..boundaries[low]].trim_end();
    if prefix.is_empty() {
        ELLIPSIS.to_string()
    } else {
        format!("{prefix}{ELLIPSIS}")
    }
}

/// chrome 文字的稳定宽度：数字和十六进制字母按最宽的一格计宽。
pub fn measure_ui_stable_width(text: &str, size: f32) -> Option<f32> {
    #[cfg(windows)]
    if let (Some(chars), Some(slots)) = (
        gdi::char_widths(text, size),
        gdi::char_widths("0123456789ABCDEF", size),
    ) {
        let slot = slots.iter().fold(0.0f32, |acc, (_, w)| acc.max(*w));
        if slot > 0.0 {
            return Some(
                chars
                    .iter()
                    .map(|(ch, w)| {
                        if ch.is_ascii_digit() || matches!(ch, 'A'..='F' | 'a'..='f') {
                            slot
                        } else {
                            *w
                        }
                    })
                    .sum(),
            );
        }
    }
    measure_stable_width(text, size)
}

/// 在 (x, y)(字符单元左上角)绘制一行 chrome 文字;无可用后端时返回 false。
#[allow(clippy::too_many_arguments)]
pub fn draw_ui_text(
    rgba: &mut [u8],
    width: u32,
    height: u32,
    x: f32,
    y: f32,
    text: &str,
    size: f32,
    color: [u8; 4],
) -> bool {
    #[cfg(windows)]
    if let Some((run, pad)) = gdi::render(text, size) {
        let left = x.round() as i32 - pad;
        // A negative GDI font height specifies em size. Center the larger
        // Windows character cell on the same baseline as the portable backend.
        let top = (y + (size - (run.height - 2 * pad) as f32) * 0.5).round() as i32 - pad;
        for row in 0..run.height {
            for col in 0..run.width {
                let cover = run.coverage[(row * run.width + col) as usize];
                if cover == 0 {
                    continue;
                }
                blend_linear(
                    rgba,
                    width,
                    height,
                    left + col,
                    top + row,
                    color,
                    f32::from(cover) / 255.0,
                );
            }
        }
        return true;
    }
    draw_text(rgba, width, height, x, y, text, size, color)
}

/// hinting 后的覆盖度已经是像素对齐的实际笔画，按原值混合，不再加深中间调。
#[cfg(windows)]
fn blend_linear(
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
    let i = ((y as u32 * width + x as u32) * 4) as usize;
    if i + 3 >= rgba.len() {
        return;
    }
    let a = (f32::from(color[3]) / 255.0) * cover.clamp(0.0, 1.0);
    if a <= 0.0 {
        return;
    }
    for c in 0..3 {
        let src = f32::from(color[c]);
        let dst = f32::from(rgba[i + c]);
        rgba[i + c] = (dst * (1.0 - a) + src * a).round() as u8;
    }
    rgba[i + 3] = 255;
}

/// 无 hinting 的 16px 汉字会把 1px 横画铺成两行浅灰。
/// 把中间覆盖度拉向实色,只留一圈细边,避免再叠一遍造成双影。
fn ink_coverage(cover: f32) -> f32 {
    let c = cover.clamp(0.0, 1.0);
    if c < 0.04 {
        0.0
    } else {
        c.powf(0.55)
    }
}

fn blend_pixel(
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
    let i = ((y as u32 * width + x as u32) * 4) as usize;
    if i + 3 >= rgba.len() {
        return;
    }
    let a = (f32::from(color[3]) / 255.0) * ink_coverage(cover);
    if a <= 0.0 {
        return;
    }
    for c in 0..3 {
        let src = f32::from(color[c]);
        let dst = f32::from(rgba[i + c]);
        rgba[i + c] = (dst * (1.0 - a) + src * a).round() as u8;
    }
    rgba[i + 3] = 255;
}
