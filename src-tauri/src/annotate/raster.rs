use std::sync::Arc;

use ab_glyph::{Font, FontVec, GlyphId, Outline, PxScale, ScaleFont};

use super::blur;
use super::mosaic::pixelate;
use super::{
    exportable, Annotation, Point, ERASE_SAMPLE_RING, HIGHLIGHTER_ALPHA, MAX_MAGNIFIER_ZOOM,
    MIN_MAGNIFIER_ZOOM,
};
use crate::capture::buffer::Frame;
use crate::capture::error::CaptureError;

pub const STROKE: [u8; 4] = [225, 29, 72, 255];

const LINE_HEIGHT: f32 = 1.25;

pub fn rasterize(frame: &Frame, annotations: &[Annotation]) -> Result<Frame, CaptureError> {
    if frame.rgba.is_empty() || frame.width == 0 || frame.height == 0 {
        return Err(CaptureError::invalid_buffer("error.capture.buffer_empty"));
    }
    let expected = frame.width as usize * frame.height as usize * 4;
    if frame.rgba.len() != expected {
        return Err(CaptureError::invalid_buffer("error.capture.buffer_empty"));
    }
    let mut out = frame.clone();
    apply_annotations(&mut out.rgba, out.width, out.height, out.scale, annotations)?;
    Ok(out)
}

/// 宽松合成:逐图元应用,单个图元失败(如系统字体缺失导致文字无法绘制)
/// 时跳过该图元而不是让整次完成失败。选区即时标注的完成路径使用它,
/// 标注失败不得阻断复制/保存/贴图/取字(ADR-14 失败边界)。
pub fn rasterize_lenient(frame: &Frame, annotations: &[Annotation]) -> Frame {
    let mut out = frame.clone();
    for op in exportable(annotations) {
        let _ = apply_one(&mut out.rgba, out.width, out.height, out.scale, &op);
    }
    out
}

/// 把图元列表应用到任意 RGBA 缓冲,过滤退化图元(`exportable`)。
/// 与 `rasterize` 共用同一几何/颜色/字体管线:选区即时标注的合成呈现与
/// 最终输出(`rasterize`)走同一实现,保证所见即所得(ADR-14)。
pub(crate) fn apply_annotations(
    rgba: &mut [u8],
    width: u32,
    height: u32,
    scale: f64,
    annotations: &[Annotation],
) -> Result<(), CaptureError> {
    for op in exportable(annotations) {
        apply_one(rgba, width, height, scale, &op)?;
    }
    Ok(())
}

/// 单个图元,不做 `exportable` 过滤:合成器的拖动草稿需要即时反馈,
/// 即便当前尺寸尚未达到导出下限也要可见。
pub(crate) fn apply_annotation(
    rgba: &mut [u8],
    width: u32,
    height: u32,
    scale: f64,
    op: &Annotation,
) -> Result<(), CaptureError> {
    apply_one(rgba, width, height, scale, op)
}

fn apply_one(
    rgba: &mut [u8],
    buf_w: u32,
    buf_h: u32,
    scale: f64,
    op: &Annotation,
) -> Result<(), CaptureError> {
    match op {
        Annotation::Mosaic {
            x,
            y,
            width,
            height,
            block,
        } => {
            let (x, y, w, h) = clamped_rect(*x, *y, *width, *height, buf_w, buf_h);
            if w > 0 && h > 0 {
                pixelate(rgba, buf_w, buf_h, x, y, w, h, *block);
            }
        }
        Annotation::Rect {
            x,
            y,
            width,
            height,
            color,
            stroke_width,
            filled,
            dashed,
        } => {
            let (x0, y0, w, h) = normalized(*x, *y, *width, *height);
            let rgba_color = resolve_color(color);
            if *filled {
                fill_rect(rgba, buf_w, buf_h, x0, y0, w, h, rgba_color);
            } else if *dashed {
                draw_dashed_rect(
                    rgba,
                    buf_w,
                    buf_h,
                    x0,
                    y0,
                    w,
                    h,
                    resolve_stroke(scale, *stroke_width),
                    rgba_color,
                );
            } else {
                draw_rect(
                    rgba,
                    buf_w,
                    buf_h,
                    x0,
                    y0,
                    w,
                    h,
                    resolve_stroke(scale, *stroke_width),
                    rgba_color,
                );
            }
        }
        Annotation::Arrow {
            from,
            to,
            color,
            stroke_width,
            bidirectional,
            curve_offset,
        } => {
            draw_arrow(
                rgba,
                buf_w,
                buf_h,
                *from,
                *to,
                resolve_stroke(scale, *stroke_width),
                resolve_color(color),
                *bidirectional,
                *curve_offset,
            );
        }
        Annotation::Text {
            x,
            y,
            text,
            size,
            color,
            background,
        } => {
            let px_size = (*size as f32).max(10.0);
            let fg = resolve_color(color);
            if *background && !text.trim().is_empty() {
                let (tw, th) = measure_text_bounds(text, px_size);
                let pad_x = (px_size * 0.32).max(4.0);
                let pad_y = (px_size * 0.18).max(3.0);
                let radius = (px_size * 0.22).clamp(4.0, 12.0);
                let bg = super::text_background_color(fg);
                fill_rounded_rect(
                    rgba,
                    buf_w,
                    buf_h,
                    *x as f32 - pad_x,
                    *y as f32 - pad_y,
                    tw + pad_x * 2.0,
                    th + pad_y * 2.0,
                    radius,
                    bg,
                );
            }
            draw_text(
                rgba,
                buf_w,
                buf_h,
                *x as f32,
                *y as f32,
                text,
                px_size,
                fg,
                None,
            )?;
        }
        Annotation::Ellipse {
            x,
            y,
            width,
            height,
            color,
            stroke_width,
            filled,
            dashed,
        } => {
            let (x0, y0, w, h) = normalized(*x, *y, *width, *height);
            let rgba_color = resolve_color(color);
            if *filled {
                fill_ellipse(rgba, buf_w, buf_h, x0, y0, w, h, rgba_color);
            } else if *dashed {
                draw_dashed_ellipse(
                    rgba,
                    buf_w,
                    buf_h,
                    x0,
                    y0,
                    w,
                    h,
                    resolve_stroke(scale, *stroke_width),
                    rgba_color,
                );
            } else {
                draw_ellipse(
                    rgba,
                    buf_w,
                    buf_h,
                    x0,
                    y0,
                    w,
                    h,
                    resolve_stroke(scale, *stroke_width),
                    rgba_color,
                );
            }
        }
        Annotation::Line {
            from,
            to,
            color,
            stroke_width,
            dashed,
        } => {
            let thickness = resolve_stroke(scale, *stroke_width);
            let rgba_color = resolve_color(color);
            if *dashed {
                draw_dashed_line(
                    rgba,
                    buf_w,
                    buf_h,
                    from.x as f32,
                    from.y as f32,
                    to.x as f32,
                    to.y as f32,
                    thickness,
                    rgba_color,
                );
            } else {
                draw_line(
                    rgba,
                    buf_w,
                    buf_h,
                    from.x as f32,
                    from.y as f32,
                    to.x as f32,
                    to.y as f32,
                    thickness,
                    rgba_color,
                );
            }
        }
        Annotation::Number {
            x,
            y,
            value,
            size,
            color,
        } => {
            draw_number_badge(
                rgba,
                buf_w,
                buf_h,
                *x as f32,
                *y as f32,
                *value,
                *size as f32,
                scale,
                resolve_color(color),
            )?;
        }
        Annotation::Highlighter {
            points,
            color,
            stroke_width,
        } => {
            draw_polyline_translucent(
                rgba,
                buf_w,
                buf_h,
                points,
                resolve_stroke(scale, *stroke_width) * 2.4,
                resolve_color(color),
                HIGHLIGHTER_ALPHA,
            );
        }
        Annotation::Pen {
            points,
            color,
            stroke_width,
        } => {
            draw_polyline(
                rgba,
                buf_w,
                buf_h,
                points,
                resolve_stroke(scale, *stroke_width),
                resolve_color(color),
            );
        }
        Annotation::Blur {
            x,
            y,
            width,
            height,
            sigma,
        } => {
            let (x, y, w, h) = clamped_rect(*x, *y, *width, *height, buf_w, buf_h);
            if w >= 2 && h >= 2 {
                blur::gaussian(rgba, buf_w, buf_h, x, y, w, h, *sigma);
            }
        }
        Annotation::Spotlight {
            x,
            y,
            width,
            height,
            dim,
        } => {
            let (x, y, w, h) = normalized(*x, *y, *width, *height);
            draw_spotlight(
                rgba,
                buf_w,
                buf_h,
                x,
                y,
                w,
                h,
                (*dim).clamp(0.0, 1.0) as f32,
            );
        }
        Annotation::Magnifier {
            x,
            y,
            width,
            height,
            zoom,
            color,
        } => {
            let (x, y, w, h) = clamped_rect(*x, *y, *width, *height, buf_w, buf_h);
            if w >= 2 && h >= 2 {
                magnify(
                    rgba,
                    buf_w,
                    buf_h,
                    x,
                    y,
                    w,
                    h,
                    (*zoom).clamp(MIN_MAGNIFIER_ZOOM, MAX_MAGNIFIER_ZOOM),
                );
                draw_rect(
                    rgba,
                    buf_w,
                    buf_h,
                    x as f32,
                    y as f32,
                    w as f32,
                    h as f32,
                    resolve_stroke(scale, None),
                    resolve_color(color),
                );
            }
        }
        Annotation::Bubble {
            x,
            y,
            width,
            height,
            text,
            size,
            color,
            tail,
        } => {
            draw_bubble(
                rgba,
                buf_w,
                buf_h,
                *x,
                *y,
                *width,
                *height,
                *tail,
                text,
                (*size as f32).max(10.0),
                resolve_color(color),
                resolve_stroke(scale, None),
            )?;
        }
        Annotation::Sticker {
            x,
            y,
            width,
            height,
            sticker,
        } => {
            let (x, y, w, h) = clamped_rect(*x, *y, *width, *height, buf_w, buf_h);
            if w > 0 && h > 0 {
                draw_sticker(rgba, buf_w, buf_h, x, y, w, h, sticker);
            }
        }
        Annotation::Erase {
            x,
            y,
            width,
            height,
            color,
        } => {
            let (x, y, w, h) = clamped_rect(*x, *y, *width, *height, buf_w, buf_h);
            if w > 0 && h > 0 {
                erase_region(rgba, buf_w, buf_h, x, y, w, h, color.as_deref());
            }
        }
        Annotation::Ruler {
            x1,
            y1,
            x2,
            y2,
            color,
            scale_factor,
        } => {
            draw_ruler(
                rgba,
                buf_w,
                buf_h,
                *x1 as f32,
                *y1 as f32,
                *x2 as f32,
                *y2 as f32,
                *scale_factor,
                scale,
                resolve_color(color),
            );
        }
    }
    Ok(())
}

/// 聚光灯:保持矩形内像素,圈外整体压暗 `dim`(0–1)。
#[allow(clippy::too_many_arguments)]
fn draw_spotlight(
    rgba: &mut [u8],
    width: u32,
    height: u32,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    dim: f32,
) {
    if dim <= 0.0 || w < 1.0 || h < 1.0 {
        return;
    }
    let x1 = x + w;
    let y1 = y + h;
    // 坐标或明暗含非有限值时保持逐像素混合路径,行为与历史实现一致。
    if ![x, y, x1, y1, dim].iter().all(|value| value.is_finite()) {
        for py in 0..height {
            let cy = py as f32 + 0.5;
            for px in 0..width {
                let cx = px as f32 + 0.5;
                if cx >= x && cx < x1 && cy >= y && cy < y1 {
                    continue;
                }
                blend_pixel(
                    rgba,
                    width,
                    height,
                    px as i32,
                    py as i32,
                    [0, 0, 0, 255],
                    dim,
                );
            }
        }
        return;
    }
    // 黑源按 dim 混合等价于每通道乘 (1-dim) 后四舍五入(与 blend_pixel 的
    // f32 表达式逐字节一致,含 alpha 置 255)。像素中心 cx=px+0.5 落在
    // [x,x1) 的整数区间是 [ceil(x-0.5), ceil(x1-0.5)),每行算一次边界,
    // 行内按段压暗,替代整帧逐像素 blend_pixel 调用。
    let keep = 1.0 - dim.clamp(0.0, 1.0);
    let dim_row = |row: &mut [u8]| {
        for pixel in row.chunks_exact_mut(4) {
            for channel in &mut pixel[..3] {
                *channel = (f32::from(*channel) * keep).round() as u8;
            }
            pixel[3] = 255;
        }
    };
    let width = width as usize;
    let height = height as usize;
    let left = ((x - 0.5).ceil().max(0.0) as usize).min(width);
    let right = ((x1 - 0.5).ceil().max(0.0) as usize).min(width);
    for py in 0..height {
        let row_start = py * width * 4;
        let row = &mut rgba[row_start..row_start + width * 4];
        let cy = py as f32 + 0.5;
        if cy >= y && cy < y1 {
            dim_row(&mut row[..left * 4]);
            dim_row(&mut row[right * 4..]);
        } else {
            dim_row(row);
        }
    }
}

/// 放大镜:以区域中心为锚,按 `zoom` 倍率就近采样原像素就地放大;
/// 先快照整块区域,避免边写边读互相污染。
#[allow(clippy::too_many_arguments)]
fn magnify(rgba: &mut [u8], buf_w: u32, _buf_h: u32, x: u32, y: u32, w: u32, h: u32, zoom: f64) {
    if w < 2 || h < 2 || !zoom.is_finite() || zoom <= 1.0 {
        return;
    }
    let row_bytes = w as usize * 4;
    let mut region = Vec::with_capacity(row_bytes * h as usize);
    for py in y..y + h {
        let start = ((py * buf_w + x) * 4) as usize;
        region.extend_from_slice(&rgba[start..start + row_bytes]);
    }
    let cx = w as f64 / 2.0;
    let cy = h as f64 / 2.0;
    let inv = 1.0 / zoom;
    for dy in 0..h {
        let sy = (cy + (dy as f64 + 0.5 - cy) * inv)
            .floor()
            .clamp(0.0, h as f64 - 1.0) as u32;
        for dx in 0..w {
            let sx = (cx + (dx as f64 + 0.5 - cx) * inv)
                .floor()
                .clamp(0.0, w as f64 - 1.0) as u32;
            let si = ((sy * w + sx) * 4) as usize;
            let di = (((y + dy) * buf_w + x + dx) * 4) as usize;
            rgba[di..di + 4].copy_from_slice(&region[si..si + 4]);
        }
    }
}

/// 贴纸:按区域尺寸最近邻缩放随包素材,透明像素保留底图。
#[allow(clippy::too_many_arguments)]
fn draw_sticker(
    rgba: &mut [u8],
    buf_w: u32,
    _buf_h: u32,
    x: u32,
    y: u32,
    w: u32,
    h: u32,
    id: &str,
) {
    let Some(image) = super::stickers::image(id) else {
        return;
    };
    let iw = image.width();
    let ih = image.height();
    if iw == 0 || ih == 0 {
        return;
    }
    for dy in 0..h {
        let sy = ((dy as u64 * ih as u64) / h as u64).min(ih as u64 - 1) as u32;
        for dx in 0..w {
            let sx = ((dx as u64 * iw as u64) / w as u64).min(iw as u64 - 1) as u32;
            let src = image.get_pixel(sx, sy).0;
            let di = (((y + dy) * buf_w + x + dx) * 4) as usize;
            blend_rgba(&mut rgba[di..di + 4], src);
        }
    }
}

/// 内容擦除:选定颜色填充;未选颜色时用区域周边（`ERASE_SAMPLE_RING` 环带）
/// 像素均值填充,区域外像素不动。
#[allow(clippy::too_many_arguments)]
fn erase_region(
    rgba: &mut [u8],
    buf_w: u32,
    buf_h: u32,
    x: u32,
    y: u32,
    w: u32,
    h: u32,
    color: Option<&str>,
) {
    let explicit = color
        .and_then(parse_hex_color)
        .map(|c| [c[0], c[1], c[2], 255]);
    let fill = explicit.unwrap_or_else(|| surrounding_average(rgba, buf_w, buf_h, x, y, w, h));
    for py in y..y + h {
        for px in x..x + w {
            let i = ((py * buf_w + px) * 4) as usize;
            if i + 3 < rgba.len() {
                rgba[i..i + 4].copy_from_slice(&fill);
            }
        }
    }
}

/// 区域周边环带（或区域自身，当区域覆盖整幅图）的平均颜色。
fn surrounding_average(
    rgba: &[u8],
    buf_w: u32,
    buf_h: u32,
    x: u32,
    y: u32,
    w: u32,
    h: u32,
) -> [u8; 4] {
    let x1 = x + w;
    let y1 = y + h;
    let ex0 = x.saturating_sub(ERASE_SAMPLE_RING);
    let ey0 = y.saturating_sub(ERASE_SAMPLE_RING);
    let ex1 = (x1 + ERASE_SAMPLE_RING).min(buf_w);
    let ey1 = (y1 + ERASE_SAMPLE_RING).min(buf_h);
    let mut sum = [0u64; 3];
    let mut count = 0u64;
    for py in ey0..ey1 {
        for px in ex0..ex1 {
            if px >= x && px < x1 && py >= y && py < y1 {
                continue;
            }
            let i = ((py * buf_w + px) * 4) as usize;
            if i + 3 >= rgba.len() {
                continue;
            }
            sum[0] += u64::from(rgba[i]);
            sum[1] += u64::from(rgba[i + 1]);
            sum[2] += u64::from(rgba[i + 2]);
            count += 1;
        }
    }
    if count == 0 {
        // 区域覆盖整幅图:没有周边像素,退化为区域自身均值。
        for py in y..y1 {
            for px in x..x1 {
                let i = ((py * buf_w + px) * 4) as usize;
                if i + 3 >= rgba.len() {
                    continue;
                }
                sum[0] += u64::from(rgba[i]);
                sum[1] += u64::from(rgba[i + 1]);
                sum[2] += u64::from(rgba[i + 2]);
                count += 1;
            }
        }
    }
    if count == 0 {
        return [255, 255, 255, 255];
    }
    [
        (sum[0] / count) as u8,
        (sum[1] / count) as u8,
        (sum[2] / count) as u8,
        255,
    ]
}

/// 单像素 alpha over 合成（贴纸等带透明通道的源）。
fn blend_rgba(dst: &mut [u8], src: [u8; 4]) {
    if dst.len() < 4 {
        return;
    }
    let a = f32::from(src[3]) / 255.0;
    if a <= 0.0 {
        return;
    }
    if a >= 1.0 {
        dst[..4].copy_from_slice(&src);
        return;
    }
    for c in 0..3 {
        let dst_v = f32::from(dst[c]);
        dst[c] = (dst_v * (1.0 - a) + f32::from(src[c]) * a).round() as u8;
    }
    dst[3] = 255;
}

/// 序号步骤徽章：与 `ui::annotation::ui` 统一视觉（柔和投影 + 实心圆底 + 对比描边 + 居中数字），
/// 保证导出与像素烘焙时完全所见即所得、坐标不漂移不变形。
#[allow(clippy::too_many_arguments)]
fn draw_number_badge(
    rgba: &mut [u8],
    width: u32,
    height: u32,
    cx: f32,
    cy: f32,
    value: u32,
    size: f32,
    scale: f64,
    fill: [u8; 4],
) -> Result<(), CaptureError> {
    let dpi = scale.max(1.0) as f32;
    let radius = (size * 0.5).clamp(7.0, 64.0);
    let fg = if fill[0] >= 245 && fill[1] >= 245 && fill[2] >= 245 {
        [0x11, 0x18, 0x27, 255]
    } else {
        [255, 255, 255, 255]
    };
    // 1. 底部柔和投影
    stamp_disk(
        rgba,
        width,
        height,
        cx,
        cy + 1.5 * dpi,
        radius + 0.5 * dpi,
        [0, 0, 0, 64],
    );
    // 2. 实心圆底
    stamp_disk(rgba, width, height, cx, cy, radius, fill);
    // 3. 对比外描边圆环
    let ring_thickness = (1.5 * dpi).clamp(1.2, 6.0);
    let ring_color = [fg[0], fg[1], fg[2], 220];
    stroke_circle(rgba, width, height, cx, cy, radius, ring_thickness, ring_color);
    // 4. 居中数字（根据实际字形外框对齐圆心）
    let label = value.to_string();
    let font_size = (radius * 1.1).max(8.0);
    draw_centered_text(rgba, width, height, cx, cy, &label, font_size, fg)
}

#[allow(clippy::too_many_arguments)]
fn stroke_circle(
    rgba: &mut [u8],
    width: u32,
    height: u32,
    cx: f32,
    cy: f32,
    radius: f32,
    thickness: f32,
    color: [u8; 4],
) {
    let half = (thickness * 0.5).max(0.6);
    let outer = radius + half;
    let inner = (radius - half).max(0.0);
    let min_x = (cx - outer - 1.0).floor().max(0.0) as i32;
    let max_x = (cx + outer + 1.0)
        .ceil()
        .min(width.saturating_sub(1) as f32) as i32;
    let min_y = (cy - outer - 1.0).floor().max(0.0) as i32;
    let max_y = (cy + outer + 1.0)
        .ceil()
        .min(height.saturating_sub(1) as f32) as i32;
    for py in min_y..=max_y {
        for px in min_x..=max_x {
            let d = (px as f32 + 0.5 - cx).hypot(py as f32 + 0.5 - cy);
            let outer_cov = (outer + 0.5 - d).clamp(0.0, 1.0);
            let inner_cov = (d - (inner - 0.5)).clamp(0.0, 1.0);
            let cover = outer_cov.min(inner_cov);
            if cover > 0.0 {
                blend_pixel(rgba, width, height, px, py, color, cover);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_centered_text(
    rgba: &mut [u8],
    width: u32,
    height: u32,
    cx: f32,
    cy: f32,
    text: &str,
    size: f32,
    color: [u8; 4],
) -> Result<(), CaptureError> {
    let Some(primary) = ui_font() else {
        return Err(CaptureError::api("error.capture.text_font_missing"));
    };
    let fallback = fallback_latin_font();
    let prefer_latin = crate::ui::fonts::system_cjk_font().is_none();
    let px_scale = PxScale::from(size);
    let primary_scaled = primary.as_scaled(px_scale);
    let fallback_scaled = fallback.as_ref().map(|font| font.as_scaled(px_scale));

    // 先以 (0, 0) 为基准计算整段文字实际字形包围盒，确保垂直与水平都严格居中。
    let mut caret_x = 0.0f32;
    let baseline_y = primary_scaled.ascent();
    let mut prev: Option<(bool, GlyphId)> = None;
    let mut min_x = f32::MAX;
    let mut min_y = f32::MAX;
    let mut max_x = f32::MIN;
    let mut max_y = f32::MIN;
    for ch in text.chars() {
        let primary_id = primary.glyph_id(ch);
        let (use_fb, active_font, active_scaled, glyph_id) =
            if let (Some(fb), Some(fb_scaled)) = (fallback.as_ref(), fallback_scaled.as_ref()) {
                let fb_id = fb.glyph_id(ch);
                if (prefer_latin && ch.is_ascii() && fb_id.0 != 0)
                    || (primary_id.0 == 0 && fb_id.0 != 0)
                {
                    (true, fb, fb_scaled, fb_id)
                } else {
                    (false, &primary, &primary_scaled, primary_id)
                }
            } else {
                (false, &primary, &primary_scaled, primary_id)
            };
        if let Some((prev_fb, prev_id)) = prev {
            if prev_fb == use_fb {
                caret_x += active_scaled.kern(prev_id, glyph_id);
            }
        }
        let glyph = glyph_id.with_scale_and_position(px_scale, ab_glyph::point(caret_x, baseline_y));
        if let Some(outlined) = active_font.outline_glyph(glyph) {
            let b = outlined.px_bounds();
            min_x = min_x.min(b.min.x);
            min_y = min_y.min(b.min.y);
            max_x = max_x.max(b.max.x);
            max_y = max_y.max(b.max.y);
        }
        caret_x += active_scaled.h_advance(glyph_id);
        prev = Some((use_fb, glyph_id));
    }
    let (origin_x, origin_y) = if min_x <= max_x && min_y <= max_y {
        (cx - (min_x + max_x) * 0.5, cy - (min_y + max_y) * 0.5)
    } else {
        let (tw, th) = measure_text_bounds(text, size);
        (cx - tw * 0.5, cy - th * 0.5)
    };
    draw_text_with_fonts(
        rgba,
        width,
        height,
        origin_x,
        origin_y,
        text,
        size,
        color,
        None,
        &primary,
        fallback.as_ref(),
        prefer_latin,
    );
    Ok(())
}

/// 像素标尺标注：主测距线 + 两端垂直刻度线 + 居中高对比读数胶囊。
#[allow(clippy::too_many_arguments)]
fn draw_ruler(
    rgba: &mut [u8],
    width: u32,
    height: u32,
    x1: f32,
    y1: f32,
    x2: f32,
    y2: f32,
    scale_factor: f64,
    frame_scale: f64,
    color: [u8; 4],
) {
    let dx = x2 - x1;
    let dy = y2 - y1;
    let len = dx.hypot(dy);
    if len < 1.0 {
        return;
    }
    let dpi = frame_scale.max(1.0) as f32;
    let thickness = (2.0 * dpi).clamp(1.5, 8.0);
    let nx = -dy / len;
    let ny = dx / len;
    let tick = (6.0 * dpi).clamp(5.0, 20.0);
    draw_line(rgba, width, height, x1, y1, x2, y2, thickness, color);
    draw_line(
        rgba,
        width,
        height,
        x1 - nx * tick,
        y1 - ny * tick,
        x1 + nx * tick,
        y1 + ny * tick,
        thickness,
        color,
    );
    draw_line(
        rgba,
        width,
        height,
        x2 - nx * tick,
        y2 - ny * tick,
        x2 + nx * tick,
        y2 + ny * tick,
        thickness,
        color,
    );
    let label = super::format_ruler_label(f64::from(dx), f64::from(dy), scale_factor);
    let font_size = (12.0 * dpi).clamp(11.0, 32.0);
    let (tw, th) = measure_text_bounds(&label, font_size);
    let pad_x = (6.0 * dpi).max(4.0);
    let pad_y = (3.0 * dpi).max(2.0);
    let pill_w = tw + pad_x * 2.0;
    let pill_h = th + pad_y * 2.0;
    let mid_x = (x1 + x2) * 0.5;
    let mid_y = (y1 + y2) * 0.5;
    let px = (mid_x - pill_w * 0.5).clamp(2.0, (width as f32 - pill_w - 2.0).max(2.0));
    let py = (mid_y - pill_h * 0.5).clamp(2.0, (height as f32 - pill_h - 2.0).max(2.0));
    let radius = (pill_h * 0.45).clamp(4.0, 14.0);
    let text_color = if color[0] >= 240 && color[1] >= 240 && color[2] >= 240 {
        [0x11, 0x18, 0x27, 255]
    } else {
        [255, 255, 255, 255]
    };
    fill_rounded_rect(rgba, width, height, px, py, pill_w, pill_h, radius, color);
    let _ = draw_centered_text(
        rgba,
        width,
        height,
        px + pill_w * 0.5,
        py + pill_h * 0.5,
        &label,
        font_size,
        text_color,
    );
}

/// 对话气泡:圆角矩形主体 + 可调指向尾（边线避开尾尖开口）+ 按框宽换行的文本。
#[allow(clippy::too_many_arguments)]
fn draw_bubble(
    rgba: &mut [u8],
    width: u32,
    height: u32,
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    tail: Option<(f64, f64)>,
    text: &str,
    size: f32,
    color: [u8; 4],
    thickness: f32,
) -> Result<(), CaptureError> {
    let geom = super::bubble_geometry(x, y, w, h, tail);
    let (x, y, w, h) = (
        geom.x as f32,
        geom.y as f32,
        geom.width as f32,
        geom.height as f32,
    );
    if w < 2.0 || h < 2.0 {
        return Ok(());
    }
    let radius = geom.radius as f32;
    let base_a = (geom.base_a.0 as f32, geom.base_a.1 as f32);
    let base_b = (geom.base_b.0 as f32, geom.base_b.1 as f32);
    let apex = (geom.apex.0 as f32, geom.apex.1 as f32);
    let white = [255, 255, 255, 255];
    fill_triangle(rgba, width, height, apex, base_a, base_b, white);
    fill_rounded_rect(rgba, width, height, x, y, w, h, radius, white);
    if !text.trim().is_empty() {
        let padding = (size * 0.6).max(8.0);
        let max_width = (w - padding * 2.0).max(8.0);
        let wrapped = wrap_text(size, text, max_width);
        draw_text(
            rgba,
            width,
            height,
            x + padding,
            y + padding,
            &wrapped,
            size,
            color,
            Some((x, y, w, h)),
        )?;
    }
    stroke_rounded_rect_with_gap(
        rgba,
        width,
        height,
        x,
        y,
        w,
        h,
        radius,
        thickness,
        color,
        geom.edge,
        base_a,
        base_b,
    );
    draw_line(
        rgba, width, height, base_a.0, base_a.1, apex.0, apex.1, thickness, color,
    );
    draw_line(
        rgba, width, height, apex.0, apex.1, base_b.0, base_b.1, thickness, color,
    );
    Ok(())
}

/// 按框宽换行:忽略字距微调（换行位置允许与绘制有亚像素差异），
/// 显式换行符保留;单个字符超宽时仍然成行,避免死循环。
fn wrap_text(size: f32, text: &str, max_width: f32) -> String {
    let Some(font) = ui_font() else {
        return text.to_string();
    };
    let scaled = font.as_scaled(PxScale::from(size));
    let mut lines: Vec<String> = Vec::new();
    for raw in text.split('\n') {
        if raw.is_empty() {
            lines.push(String::new());
            continue;
        }
        let mut line = String::new();
        let mut width = 0.0f32;
        for ch in raw.chars() {
            let advance = scaled.h_advance(font.glyph_id(ch));
            if !line.is_empty() && width + advance > max_width {
                lines.push(std::mem::take(&mut line));
                width = 0.0;
            }
            line.push(ch);
            width += advance;
        }
        lines.push(line);
    }
    lines.join("\n")
}

#[allow(clippy::too_many_arguments)]
fn fill_rounded_rect(
    rgba: &mut [u8],
    width: u32,
    height: u32,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    radius: f32,
    color: [u8; 4],
) {
    let radius = radius.min(w * 0.5).min(h * 0.5).max(0.0);
    let min_x = x.floor().max(0.0) as i32;
    let max_x = (x + w).ceil().min(width as f32) as i32;
    let min_y = y.floor().max(0.0) as i32;
    let max_y = (y + h).ceil().min(height as f32) as i32;
    for py in min_y..max_y {
        for px in min_x..max_x {
            let fx = px as f32 + 0.5;
            let fy = py as f32 + 0.5;
            let nx = fx.clamp(x + radius, x + w - radius);
            let ny = fy.clamp(y + radius, y + h - radius);
            let dx = fx - nx;
            let dy = fy - ny;
            if dx * dx + dy * dy <= radius * radius {
                blend_pixel(rgba, width, height, px, py, color, 1.0);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn stroke_rounded_rect_with_gap(
    rgba: &mut [u8],
    width: u32,
    height: u32,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    radius: f32,
    thickness: f32,
    color: [u8; 4],
    edge: super::BubbleEdge,
    base_a: (f32, f32),
    base_b: (f32, f32),
) {
    let radius = radius.min(w * 0.5).min(h * 0.5).max(0.0);
    let line_radius = (thickness * 0.5).max(0.8);
    // 顶边
    if edge == super::BubbleEdge::Top {
        let ga = base_a.0.min(base_b.0).clamp(x + radius, x + w - radius);
        let gb = base_a.0.max(base_b.0).clamp(ga, x + w - radius);
        if ga > x + radius {
            draw_line(rgba, width, height, x + radius, y, ga, y, thickness, color);
        }
        if x + w - radius > gb {
            draw_line(
                rgba,
                width,
                height,
                gb,
                y,
                x + w - radius,
                y,
                thickness,
                color,
            );
        }
    } else {
        draw_line(
            rgba,
            width,
            height,
            x + radius,
            y,
            x + w - radius,
            y,
            thickness,
            color,
        );
    }
    // 右边
    if edge == super::BubbleEdge::Right {
        let ga = base_a.1.min(base_b.1).clamp(y + radius, y + h - radius);
        let gb = base_a.1.max(base_b.1).clamp(ga, y + h - radius);
        if ga > y + radius {
            draw_line(
                rgba,
                width,
                height,
                x + w,
                y + radius,
                x + w,
                ga,
                thickness,
                color,
            );
        }
        if y + h - radius > gb {
            draw_line(
                rgba,
                width,
                height,
                x + w,
                gb,
                x + w,
                y + h - radius,
                thickness,
                color,
            );
        }
    } else {
        draw_line(
            rgba,
            width,
            height,
            x + w,
            y + radius,
            x + w,
            y + h - radius,
            thickness,
            color,
        );
    }
    // 底边（避开尾尖开口）
    if edge == super::BubbleEdge::Bottom {
        let ga = base_a.0.min(base_b.0).clamp(x + radius, x + w - radius);
        let gb = base_a.0.max(base_b.0).clamp(ga, x + w - radius);
        if ga > x + radius {
            draw_line(
                rgba,
                width,
                height,
                x + radius,
                y + h,
                ga,
                y + h,
                thickness,
                color,
            );
        }
        if x + w - radius > gb {
            draw_line(
                rgba,
                width,
                height,
                gb,
                y + h,
                x + w - radius,
                y + h,
                thickness,
                color,
            );
        }
    } else {
        draw_line(
            rgba,
            width,
            height,
            x + w - radius,
            y + h,
            x + radius,
            y + h,
            thickness,
            color,
        );
    }
    // 左边
    if edge == super::BubbleEdge::Left {
        let ga = base_a.1.min(base_b.1).clamp(y + radius, y + h - radius);
        let gb = base_a.1.max(base_b.1).clamp(ga, y + h - radius);
        if ga > y + radius {
            draw_line(rgba, width, height, x, y + radius, x, ga, thickness, color);
        }
        if y + h - radius > gb {
            draw_line(
                rgba,
                width,
                height,
                x,
                gb,
                x,
                y + h - radius,
                thickness,
                color,
            );
        }
    } else {
        draw_line(
            rgba,
            width,
            height,
            x,
            y + h - radius,
            x,
            y + radius,
            thickness,
            color,
        );
    }
    let steps = ((radius * std::f32::consts::FRAC_PI_2).ceil() as i32).clamp(6, 256);
    let corners = [
        (
            x + radius,
            y + radius,
            std::f32::consts::PI,
            std::f32::consts::PI * 1.5,
        ),
        (
            x + w - radius,
            y + radius,
            std::f32::consts::PI * 1.5,
            std::f32::consts::TAU,
        ),
        (
            x + w - radius,
            y + h - radius,
            0.0,
            std::f32::consts::FRAC_PI_2,
        ),
        (
            x + radius,
            y + h - radius,
            std::f32::consts::FRAC_PI_2,
            std::f32::consts::PI,
        ),
    ];
    for (ccx, ccy, start, end) in corners {
        for i in 0..=steps {
            let t = start + (end - start) * (i as f32 / steps as f32);
            stamp_disk(
                rgba,
                width,
                height,
                ccx + radius * t.cos(),
                ccy + radius * t.sin(),
                line_radius,
                color,
            );
        }
    }
}

/// 半透明折线（荧光笔）：先在区域覆盖掩码上取每像素最大覆盖，
/// 再一次性按固定 alpha 合成，避免逐段盖章叠加后 Alpha 累积变不透明。
#[allow(clippy::too_many_arguments)]
fn draw_polyline_translucent(
    rgba: &mut [u8],
    width: u32,
    height: u32,
    points: &[Point],
    thickness: f32,
    color: [u8; 4],
    alpha: f32,
) {
    if points.len() < 2 || alpha <= 0.0 {
        return;
    }
    let radius = (thickness * 0.5).max(0.8);
    let (mut min_x, mut min_y, mut max_x, mut max_y) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
    for point in points {
        let (x, y) = (point.x as f32, point.y as f32);
        min_x = min_x.min(x);
        min_y = min_y.min(y);
        max_x = max_x.max(x);
        max_y = max_y.max(y);
    }
    let bx0 = (min_x - radius - 1.0).floor().max(0.0) as u32;
    let by0 = (min_y - radius - 1.0).floor().max(0.0) as u32;
    let bx1 = (max_x + radius + 1.0).ceil().min(width as f32).max(0.0) as u32;
    let by1 = (max_y + radius + 1.0).ceil().min(height as f32).max(0.0) as u32;
    if bx1 <= bx0 || by1 <= by0 {
        return;
    }
    let mw = bx1 - bx0;
    let mh = by1 - by0;
    let mut mask = vec![0u8; mw as usize * mh as usize];
    for pair in points.windows(2) {
        stamp_line_mask(
            &mut mask,
            mw,
            mh,
            pair[0].x as f32 - bx0 as f32,
            pair[0].y as f32 - by0 as f32,
            pair[1].x as f32 - bx0 as f32,
            pair[1].y as f32 - by0 as f32,
            radius,
        );
    }
    for my in 0..mh {
        for mx in 0..mw {
            let cover = f32::from(mask[(my * mw + mx) as usize]) / 255.0;
            if cover <= 0.0 {
                continue;
            }
            blend_pixel(
                rgba,
                width,
                height,
                (bx0 + mx) as i32,
                (by0 + my) as i32,
                color,
                cover * alpha,
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn stamp_line_mask(
    mask: &mut [u8],
    mw: u32,
    mh: u32,
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    radius: f32,
) {
    let dx = x1 - x0;
    let dy = y1 - y0;
    let len = dx.hypot(dy).max(1.0);
    let steps = (len * 2.0).ceil() as i32;
    for i in 0..=steps {
        let t = i as f32 / steps as f32;
        stamp_disk_mask(mask, mw, mh, x0 + dx * t, y0 + dy * t, radius);
    }
}

fn stamp_disk_mask(mask: &mut [u8], mw: u32, mh: u32, cx: f32, cy: f32, radius: f32) {
    let min_x = (cx - radius - 1.0).floor().max(0.0) as i32;
    let max_x = (cx + radius + 1.0).ceil().min(mw.saturating_sub(1) as f32) as i32;
    let min_y = (cy - radius - 1.0).floor().max(0.0) as i32;
    let max_y = (cy + radius + 1.0).ceil().min(mh.saturating_sub(1) as f32) as i32;
    for y in min_y..=max_y {
        for x in min_x..=max_x {
            let dx = x as f32 + 0.5 - cx;
            let dy = y as f32 + 0.5 - cy;
            let cover = (radius + 0.5 - dx.hypot(dy)).clamp(0.0, 1.0);
            if cover > 0.0 {
                let value = (cover * 255.0).round() as u8;
                let slot = &mut mask[(y as u32 * mw + x as u32) as usize];
                if value > *slot {
                    *slot = value;
                }
            }
        }
    }
}

fn stroke_width(scale: f64) -> f32 {
    (3.0 * scale.max(1.0) as f32).clamp(2.0, 24.0)
}

/// 线宽档位优先取标注自带值（乘 scale 后 clamp 2..24，保证 3x HiDPI 下 2/3/5 三档严格可分），
/// None/非法值沿用既有推导。
pub(crate) fn resolve_stroke(scale: f64, width: Option<f64>) -> f32 {
    match width {
        Some(width) if width.is_finite() && width > 0.0 => {
            (width as f32 * scale.max(1.0) as f32).clamp(2.0, 24.0)
        }
        _ => stroke_width(scale),
    }
}

/// 箭头头部长度（物理像素）：按物理线宽同比例缩放并匹配 24px 线宽上限，
/// 与 `ui/annotation/ui.rs` 共享同一公式，确保任意 DPI 与画布缩放下预览与导出严格一致。
pub(crate) fn resolve_arrow_head(thickness_phys: f32) -> f32 {
    (14.0 * (thickness_phys / 3.0)).clamp(10.0, 84.0)
}

/// 颜色解析非法串回退默认玫红。
fn resolve_color(input: &str) -> [u8; 4] {
    parse_hex_color(input).unwrap_or(STROKE)
}

/// 解析 `#rgb` / `#rrggbb` / `#rrggbbaa`，其余形式返回 None。
pub(crate) fn parse_hex_color(input: &str) -> Option<[u8; 4]> {
    let hex = input.strip_prefix('#')?;
    let channel = |range: std::ops::Range<usize>| u8::from_str_radix(hex.get(range)?, 16).ok();
    let expand = |i: usize| {
        let digit = hex.get(i..i + 1)?;
        u8::from_str_radix(&format!("{digit}{digit}"), 16).ok()
    };
    match hex.len() {
        3 => Some([expand(0)?, expand(1)?, expand(2)?, 255]),
        6 => Some([channel(0..2)?, channel(2..4)?, channel(4..6)?, 255]),
        8 => Some([
            channel(0..2)?,
            channel(2..4)?,
            channel(4..6)?,
            channel(6..8)?,
        ]),
        _ => None,
    }
}

fn normalized(x: f64, y: f64, width: f64, height: f64) -> (f32, f32, f32, f32) {
    let (x, width) = if width < 0.0 {
        (x + width, -width)
    } else {
        (x, width)
    };
    let (y, height) = if height < 0.0 {
        (y + height, -height)
    } else {
        (y, height)
    };
    (x as f32, y as f32, width as f32, height as f32)
}

fn clamped_rect(x: f64, y: f64, width: f64, height: f64, iw: u32, ih: u32) -> (u32, u32, u32, u32) {
    let (x, y, width, height) = {
        let (x, w) = if width < 0.0 {
            (x + width, -width)
        } else {
            (x, width)
        };
        let (y, h) = if height < 0.0 {
            (y + height, -height)
        } else {
            (y, height)
        };
        (x, y, w, h)
    };
    let x0 = x.max(0.0).min(iw as f64) as u32;
    let y0 = y.max(0.0).min(ih as f64) as u32;
    let x1 = (x + width).max(0.0).min(iw as f64) as u32;
    let y1 = (y + height).max(0.0).min(ih as f64) as u32;
    (x0, y0, x1.saturating_sub(x0), y1.saturating_sub(y0))
}

#[allow(clippy::too_many_arguments)]
fn fill_rect(
    rgba: &mut [u8],
    width: u32,
    height: u32,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    color: [u8; 4],
) {
    if w < 1.0 || h < 1.0 {
        return;
    }
    let min_x = x.floor().max(0.0) as i32;
    let max_x = (x + w).ceil().min(width as f32) as i32;
    let min_y = y.floor().max(0.0) as i32;
    let max_y = (y + h).ceil().min(height as f32) as i32;
    for py in min_y..max_y {
        for px in min_x..max_x {
            let fx = px as f32 + 0.5;
            let fy = py as f32 + 0.5;
            if fx >= x && fx <= x + w && fy >= y && fy <= y + h {
                blend_pixel(rgba, width, height, px, py, color, 1.0);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_rect(
    rgba: &mut [u8],
    width: u32,
    height: u32,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    thickness: f32,
    color: [u8; 4],
) {
    if w < 1.0 || h < 1.0 {
        return;
    }
    draw_line(rgba, width, height, x, y, x + w, y, thickness, color);
    draw_line(
        rgba,
        width,
        height,
        x + w,
        y,
        x + w,
        y + h,
        thickness,
        color,
    );
    draw_line(
        rgba,
        width,
        height,
        x + w,
        y + h,
        x,
        y + h,
        thickness,
        color,
    );
    draw_line(rgba, width, height, x, y + h, x, y, thickness, color);
}

#[allow(clippy::too_many_arguments)]
fn fill_ellipse(
    rgba: &mut [u8],
    width: u32,
    height: u32,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    color: [u8; 4],
) {
    if w < 1.0 || h < 1.0 {
        return;
    }
    let cx = x + w * 0.5;
    let cy = y + h * 0.5;
    let rx = (w * 0.5).max(0.5);
    let ry = (h * 0.5).max(0.5);
    let min_x = x.floor().max(0.0) as i32;
    let max_x = (x + w).ceil().min(width as f32) as i32;
    let min_y = y.floor().max(0.0) as i32;
    let max_y = (y + h).ceil().min(height as f32) as i32;
    let inv_rx = 1.0 / rx;
    let inv_ry = 1.0 / ry;
    for py in min_y..max_y {
        for px in min_x..max_x {
            let nx = (px as f32 + 0.5 - cx) * inv_rx;
            let ny = (py as f32 + 0.5 - cy) * inv_ry;
            let dist = (nx * nx + ny * ny).sqrt();
            let edge_px = 1.0 / rx.min(ry);
            let cover = ((1.0 + edge_px * 0.5 - dist) / edge_px).clamp(0.0, 1.0);
            if cover > 0.0 {
                blend_pixel(rgba, width, height, px, py, color, cover);
            }
        }
    }
}

/// 椭圆描边：按半径和周长估算采样步数，沿参数曲线盖章圆盘，
/// 保证任意宽高比下的线宽与箭头/矩形一致。
#[allow(clippy::too_many_arguments)]
fn draw_ellipse(
    rgba: &mut [u8],
    width: u32,
    height: u32,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    thickness: f32,
    color: [u8; 4],
) {
    if w < 1.0 || h < 1.0 {
        return;
    }
    let cx = x + w * 0.5;
    let cy = y + h * 0.5;
    let rx = w * 0.5;
    let ry = h * 0.5;
    let radius = (thickness * 0.5).max(0.8);
    let steps = (((rx + ry) * std::f32::consts::PI * 2.0).ceil() as i32).clamp(24, 8192);
    for i in 0..=steps {
        let t = i as f32 / steps as f32 * std::f32::consts::TAU;
        stamp_disk(
            rgba,
            width,
            height,
            cx + rx * t.cos(),
            cy + ry * t.sin(),
            radius,
            color,
        );
    }
}

/// 折线描边：逐段调用 draw_line，圆盘端点重叠使拐角连续。
fn draw_polyline(
    rgba: &mut [u8],
    width: u32,
    height: u32,
    points: &[Point],
    thickness: f32,
    color: [u8; 4],
) {
    for pair in points.windows(2) {
        draw_line(
            rgba,
            width,
            height,
            pair[0].x as f32,
            pair[0].y as f32,
            pair[1].x as f32,
            pair[1].y as f32,
            thickness,
            color,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_dashed_rect(
    rgba: &mut [u8],
    width: u32,
    height: u32,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    thickness: f32,
    color: [u8; 4],
) {
    if w < 1.0 || h < 1.0 {
        return;
    }
    draw_dashed_line(rgba, width, height, x, y, x + w, y, thickness, color);
    draw_dashed_line(rgba, width, height, x + w, y, x + w, y + h, thickness, color);
    draw_dashed_line(rgba, width, height, x + w, y + h, x, y + h, thickness, color);
    draw_dashed_line(rgba, width, height, x, y + h, x, y, thickness, color);
}

#[allow(clippy::too_many_arguments)]
fn draw_dashed_ellipse(
    rgba: &mut [u8],
    width: u32,
    height: u32,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    thickness: f32,
    color: [u8; 4],
) {
    if w < 1.0 || h < 1.0 {
        return;
    }
    let cx = x + w * 0.5;
    let cy = y + h * 0.5;
    let rx = w * 0.5;
    let ry = h * 0.5;
    let radius = (thickness * 0.5).max(0.8);
    let dash = (thickness * 3.2).max(6.0);
    let gap = (thickness * 2.2).max(4.0);
    let period = dash + gap;
    let steps = (((rx + ry) * std::f32::consts::PI * 2.0).ceil() as i32).clamp(48, 8192);
    let mut dist = 0.0f32;
    let mut prev = (cx + rx, cy);
    for i in 0..=steps {
        let t = i as f32 / steps as f32 * std::f32::consts::TAU;
        let cur = (cx + rx * t.cos(), cy + ry * t.sin());
        if i > 0 {
            dist += (cur.0 - prev.0).hypot(cur.1 - prev.1);
        }
        if (dist % period) <= dash {
            stamp_disk(rgba, width, height, cur.0, cur.1, radius, color);
        }
        prev = cur;
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_dashed_line(
    rgba: &mut [u8],
    width: u32,
    height: u32,
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    thickness: f32,
    color: [u8; 4],
) {
    let dx = x1 - x0;
    let dy = y1 - y0;
    let len = dx.hypot(dy);
    if len < 0.5 {
        return;
    }
    let dash = (thickness * 3.2).max(6.0);
    let gap = (thickness * 2.2).max(4.0);
    let ux = dx / len;
    let uy = dy / len;
    let mut pos = 0.0f32;
    while pos < len {
        let end = (pos + dash).min(len);
        draw_line(
            rgba,
            width,
            height,
            x0 + ux * pos,
            y0 + uy * pos,
            x0 + ux * end,
            y0 + uy * end,
            thickness,
            color,
        );
        pos += dash + gap;
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_arrow_head(
    rgba: &mut [u8],
    width: u32,
    height: u32,
    tip_x: f32,
    tip_y: f32,
    ux: f32,
    uy: f32,
    head: f32,
    color: [u8; 4],
) {
    let back_x = tip_x - ux * head;
    let back_y = tip_y - uy * head;
    let px = -uy;
    let py = ux;
    let spread = head * 0.42;
    fill_triangle(
        rgba,
        width,
        height,
        (tip_x, tip_y),
        (back_x + px * spread, back_y + py * spread),
        (back_x - px * spread, back_y - py * spread),
        color,
    );
}

#[allow(clippy::too_many_arguments)]
fn draw_arrow(
    rgba: &mut [u8],
    width: u32,
    height: u32,
    from: Point,
    to: Point,
    thickness: f32,
    color: [u8; 4],
    bidirectional: bool,
    curve_offset: Option<(f64, f64)>,
) {
    let x0 = from.x as f32;
    let y0 = from.y as f32;
    let x1 = to.x as f32;
    let y1 = to.y as f32;
    let chord_len = (x1 - x0).hypot(y1 - y0);
    if chord_len < 2.0 {
        return;
    }
    let head = resolve_arrow_head(thickness);
    if let Some(ctrl) = super::arrow_control_point(from, to, curve_offset) {
        let samples = super::sample_arrow_points(from, to, curve_offset, 32);
        let trim = (head - thickness * 0.5).max(0.0);
        let trimmed = trim_polyline(&samples, if bidirectional { trim } else { 0.0 }, trim);
        if trimmed.len() >= 2 {
            draw_polyline(rgba, width, height, &trimmed, thickness, color);
        }
        let (ex, ey) = ((to.x - ctrl.x) as f32, (to.y - ctrl.y) as f32);
        let elen = ex.hypot(ey).max(1e-4);
        draw_arrow_head(rgba, width, height, x1, y1, ex / elen, ey / elen, head, color);
        if bidirectional {
            let (sx, sy) = ((from.x - ctrl.x) as f32, (from.y - ctrl.y) as f32);
            let slen = sx.hypot(sy).max(1e-4);
            draw_arrow_head(rgba, width, height, x0, y0, sx / slen, sy / slen, head, color);
        }
        return;
    }
    let ux = (x1 - x0) / chord_len;
    let uy = (y1 - y0) / chord_len;
    let trim = (head - thickness * 0.5).max(0.0);
    let start_trim = if bidirectional { trim } else { 0.0 };
    if chord_len > start_trim + trim {
        draw_line(
            rgba,
            width,
            height,
            x0 + ux * start_trim,
            y0 + uy * start_trim,
            x1 - ux * trim,
            y1 - uy * trim,
            thickness,
            color,
        );
    }
    draw_arrow_head(rgba, width, height, x1, y1, ux, uy, head, color);
    if bidirectional {
        draw_arrow_head(rgba, width, height, x0, y0, -ux, -uy, head, color);
    }
}

/// 沿折线两端裁剪指定弧长，用于弯曲箭头杆身与箭头三角无缝衔接。
fn trim_polyline(points: &[Point], trim_start: f32, trim_end: f32) -> Vec<Point> {
    if points.len() < 2 {
        return Vec::new();
    }
    let mut cumulative = Vec::with_capacity(points.len());
    cumulative.push(0.0f64);
    for pair in points.windows(2) {
        let seg = (pair[1].x - pair[0].x).hypot(pair[1].y - pair[0].y);
        cumulative.push(cumulative.last().copied().unwrap_or(0.0) + seg);
    }
    let total = *cumulative.last().unwrap_or(&0.0);
    let start_d = f64::from(trim_start).max(0.0);
    let end_d = (total - f64::from(trim_end).max(0.0)).max(0.0);
    if end_d <= start_d + 0.5 {
        return Vec::new();
    }
    let sample_at = |target: f64| -> Point {
        for i in 0..points.len() - 1 {
            let d0 = cumulative[i];
            let d1 = cumulative[i + 1];
            if target <= d1 || i + 2 == points.len() {
                let seg = (d1 - d0).max(1e-6);
                let t = ((target - d0) / seg).clamp(0.0, 1.0);
                return Point {
                    x: points[i].x + (points[i + 1].x - points[i].x) * t,
                    y: points[i].y + (points[i + 1].y - points[i].y) * t,
                };
            }
        }
        *points.last().unwrap()
    };
    let mut out = vec![sample_at(start_d)];
    for (i, pt) in points.iter().enumerate() {
        let d = cumulative[i];
        if d > start_d && d < end_d {
            out.push(*pt);
        }
    }
    out.push(sample_at(end_d));
    out
}

#[allow(clippy::too_many_arguments)]
fn draw_line(
    rgba: &mut [u8],
    width: u32,
    height: u32,
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    thickness: f32,
    color: [u8; 4],
) {
    let dx = x1 - x0;
    let dy = y1 - y0;
    let len = dx.hypot(dy).max(1.0);
    let radius = (thickness * 0.5).max(0.8);
    let steps = (len * 2.0).ceil() as i32;
    for i in 0..=steps {
        let t = i as f32 / steps as f32;
        stamp_disk(rgba, width, height, x0 + dx * t, y0 + dy * t, radius, color);
    }
}

fn fill_triangle(
    rgba: &mut [u8],
    width: u32,
    height: u32,
    a: (f32, f32),
    b: (f32, f32),
    c: (f32, f32),
    color: [u8; 4],
) {
    let min_x = a.0.min(b.0).min(c.0).floor().max(0.0) as i32;
    let max_x =
        a.0.max(b.0)
            .max(c.0)
            .ceil()
            .min(width.saturating_sub(1) as f32) as i32;
    let min_y = a.1.min(b.1).min(c.1).floor().max(0.0) as i32;
    let max_y =
        a.1.max(b.1)
            .max(c.1)
            .ceil()
            .min(height.saturating_sub(1) as f32) as i32;
    let area = (b.0 - a.0) * (c.1 - a.1) - (c.0 - a.0) * (b.1 - a.1);
    if area.abs() < 0.5 {
        return;
    }
    for y in min_y..=max_y {
        for x in min_x..=max_x {
            let px = x as f32 + 0.5;
            let py = y as f32 + 0.5;
            let w0 = (b.0 - px) * (c.1 - py) - (c.0 - px) * (b.1 - py);
            let w1 = (c.0 - px) * (a.1 - py) - (a.0 - px) * (c.1 - py);
            let w2 = (a.0 - px) * (b.1 - py) - (b.0 - px) * (a.1 - py);
            if (w0 >= 0.0 && w1 >= 0.0 && w2 >= 0.0) || (w0 <= 0.0 && w1 <= 0.0 && w2 <= 0.0) {
                blend_pixel(rgba, width, height, x, y, color, 1.0);
            }
        }
    }
}

fn stamp_disk(
    rgba: &mut [u8],
    width: u32,
    height: u32,
    cx: f32,
    cy: f32,
    radius: f32,
    color: [u8; 4],
) {
    let min_x = (cx - radius - 1.0).floor().max(0.0) as i32;
    let max_x = (cx + radius + 1.0)
        .ceil()
        .min(width.saturating_sub(1) as f32) as i32;
    let min_y = (cy - radius - 1.0).floor().max(0.0) as i32;
    let max_y = (cy + radius + 1.0)
        .ceil()
        .min(height.saturating_sub(1) as f32) as i32;
    for y in min_y..=max_y {
        for x in min_x..=max_x {
            let dx = x as f32 + 0.5 - cx;
            let dy = y as f32 + 0.5 - cy;
            let cover = (radius + 0.5 - dx.hypot(dy)).clamp(0.0, 1.0);
            if cover > 0.0 {
                blend_pixel(rgba, width, height, x, y, color, cover);
            }
        }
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

/// Porter-Duff over 透明通道混合，用于透明画布上的文字水印绘制，避免写死不透明底块。
fn blend_pixel_over(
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
    let src_a = (f32::from(color[3]) / 255.0) * cover.clamp(0.0, 1.0);
    if src_a <= 0.0 {
        return;
    }
    let dst_a = f32::from(rgba[i + 3]) / 255.0;
    let out_a = src_a + dst_a * (1.0 - src_a);
    if out_a <= 0.0 {
        return;
    }
    for c in 0..3 {
        let s = f32::from(color[c]) * src_a;
        let d = f32::from(rgba[i + c]) * dst_a * (1.0 - src_a);
        rgba[i + c] = ((s + d) / out_a).round().clamp(0.0, 255.0) as u8;
    }
    rgba[i + 3] = (out_a * 255.0).round().clamp(0.0, 255.0) as u8;
}

pub(crate) fn measure_text_bounds(text: &str, size: f32) -> (f32, f32) {
    let lines: Vec<&str> = text.split('\n').collect();
    let line_count = lines.len().max(1);
    let Some(primary) = ui_font() else {
        let max_chars = lines.iter().map(|l| l.chars().count()).max().unwrap_or(1) as f32;
        return ((max_chars * size * 0.65).max(size * 0.6), line_count as f32 * size * LINE_HEIGHT);
    };
    let fallback = fallback_latin_font();
    let prefer_latin = crate::ui::fonts::system_cjk_font().is_none();
    let scale = PxScale::from(size);
    let primary_scaled = primary.as_scaled(scale);
    let fallback_scaled = fallback.as_ref().map(|font| font.as_scaled(scale));
    let mut max_width = 0.0f32;
    for line in &lines {
        let mut width = 0.0f32;
        let mut prev: Option<(bool, GlyphId)> = None;
        for ch in line.chars() {
            if ch == '\r' {
                continue;
            }
            let primary_id = primary.glyph_id(ch);
            let (use_fb, active_scaled, glyph_id) =
                if let (Some(fb), Some(fb_scaled)) = (fallback.as_ref(), fallback_scaled.as_ref()) {
                    let fb_id = fb.glyph_id(ch);
                    if (prefer_latin && ch.is_ascii() && fb_id.0 != 0)
                        || (primary_id.0 == 0 && fb_id.0 != 0)
                    {
                        (true, fb_scaled, fb_id)
                    } else {
                        (false, &primary_scaled, primary_id)
                    }
                } else {
                    (false, &primary_scaled, primary_id)
                };
            if let Some((prev_fb, prev_id)) = prev {
                if prev_fb == use_fb {
                    width += active_scaled.kern(prev_id, glyph_id);
                }
            }
            width += active_scaled.h_advance(glyph_id);
            prev = Some((use_fb, glyph_id));
        }
        max_width = max_width.max(width);
    }
    let height = if line_count == 1 {
        (primary_scaled.ascent() - primary_scaled.descent()).max(size * 1.1)
    } else {
        (line_count - 1) as f32 * size * LINE_HEIGHT
            + (primary_scaled.ascent() - primary_scaled.descent()).max(size * 1.1)
    };
    (max_width.max(size * 0.5), height)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_text(
    rgba: &mut [u8],
    width: u32,
    height: u32,
    x: f32,
    y: f32,
    text: &str,
    size: f32,
    color: [u8; 4],
    clip: Option<(f32, f32, f32, f32)>,
) -> Result<(), CaptureError> {
    let Some(font) = ui_font() else {
        return Err(CaptureError::api("error.capture.text_font_missing"));
    };
    let prefer_latin = crate::ui::fonts::system_cjk_font().is_none();
    draw_text_with_fonts(
        rgba,
        width,
        height,
        x,
        y,
        text,
        size,
        color,
        clip,
        &font,
        fallback_latin_font().as_ref(),
        prefer_latin,
    );
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_text_alpha(
    rgba: &mut [u8],
    width: u32,
    height: u32,
    x: f32,
    y: f32,
    text: &str,
    size: f32,
    color: [u8; 4],
    clip: Option<(f32, f32, f32, f32)>,
) -> Result<(), CaptureError> {
    let Some(font) = ui_font() else {
        return Err(CaptureError::api("error.capture.text_font_missing"));
    };
    let prefer_latin = crate::ui::fonts::system_cjk_font().is_none();
    draw_text_with_fonts_ex(
        rgba,
        width,
        height,
        x,
        y,
        text,
        size,
        color,
        clip,
        &font,
        fallback_latin_font().as_ref(),
        prefer_latin,
        true,
    );
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn draw_text_with_fonts(
    rgba: &mut [u8],
    width: u32,
    height: u32,
    x: f32,
    y: f32,
    text: &str,
    size: f32,
    color: [u8; 4],
    clip: Option<(f32, f32, f32, f32)>,
    primary: &UiFont,
    fallback: Option<&UiFont>,
    prefer_fallback_for_ascii: bool,
) {
    draw_text_with_fonts_ex(
        rgba,
        width,
        height,
        x,
        y,
        text,
        size,
        color,
        clip,
        primary,
        fallback,
        prefer_fallback_for_ascii,
        false,
    );
}

#[allow(clippy::too_many_arguments)]
fn draw_text_with_fonts_ex(
    rgba: &mut [u8],
    width: u32,
    height: u32,
    x: f32,
    y: f32,
    text: &str,
    size: f32,
    color: [u8; 4],
    clip: Option<(f32, f32, f32, f32)>,
    primary: &UiFont,
    fallback: Option<&UiFont>,
    prefer_fallback_for_ascii: bool,
    preserve_alpha: bool,
) {
    let scale = PxScale::from(size);
    let primary_scaled = primary.as_scaled(scale);
    let fallback_scaled = fallback.map(|font| font.as_scaled(scale));
    let mut caret_x = x;
    let mut caret_y = y + primary_scaled.ascent();
    let mut prev: Option<(bool, GlyphId)> = None;
    for ch in text.chars() {
        if ch == '\r' {
            continue;
        }
        if ch == '\n' {
            caret_x = x;
            caret_y += size * LINE_HEIGHT;
            prev = None;
            continue;
        }
        let primary_id = primary.glyph_id(ch);
        let (use_fallback, active_font, active_scaled, glyph_id) =
            if let (Some(fb), Some(fb_scaled)) = (fallback, fallback_scaled.as_ref()) {
                let fb_id = fb.glyph_id(ch);
                if (prefer_fallback_for_ascii && ch.is_ascii() && fb_id.0 != 0)
                    || (primary_id.0 == 0 && fb_id.0 != 0)
                {
                    (true, fb, fb_scaled, fb_id)
                } else {
                    (false, primary, &primary_scaled, primary_id)
                }
            } else {
                (false, primary, &primary_scaled, primary_id)
            };
        if let Some((prev_fb, prev_id)) = prev {
            if prev_fb == use_fallback {
                caret_x += active_scaled.kern(prev_id, glyph_id);
            }
        }
        let glyph = glyph_id.with_scale_and_position(scale, ab_glyph::point(caret_x, caret_y));
        if let Some(outlined) = active_font.outline_glyph(glyph) {
            let bounds = outlined.px_bounds();
            outlined.draw(|px, py, cover| {
                let gx = bounds.min.x as i32 + px as i32;
                let gy = bounds.min.y as i32 + py as i32;
                if let Some((cx, cy, cw, ch)) = clip {
                    let fx = gx as f32 + 0.5;
                    let fy = gy as f32 + 0.5;
                    if fx < cx || fx >= cx + cw || fy < cy || fy >= cy + ch {
                        return;
                    }
                }
                if preserve_alpha {
                    blend_pixel_over(rgba, width, height, gx, gy, color, cover);
                } else {
                    blend_pixel(rgba, width, height, gx, gy, color, cover);
                }
            });
        }
        caret_x += active_scaled.h_advance(glyph_id);
        prev = Some((use_fallback, glyph_id));
    }
}

/// 与 `crate::ui::fonts` 共享同一份 `Arc<SharedFontVec>` 系统字体实例的可回收句柄，
/// 避免与 UI 字体各自常驻一份 20+ MB 系统 CJK 字体，且保留预解析子表零开销访问。
#[derive(Clone)]
pub(crate) struct UiFont(Arc<crate::ui::fonts::SharedFontVec>);

impl std::ops::Deref for UiFont {
    type Target = FontVec;

    fn deref(&self) -> &Self::Target {
        self.0.font()
    }
}

impl Font for UiFont {
    fn units_per_em(&self) -> Option<f32> {
        self.0.font().units_per_em()
    }

    fn ascent_unscaled(&self) -> f32 {
        self.0.font().ascent_unscaled()
    }

    fn descent_unscaled(&self) -> f32 {
        self.0.font().descent_unscaled()
    }

    fn line_gap_unscaled(&self) -> f32 {
        self.0.font().line_gap_unscaled()
    }

    fn italic_angle(&self) -> f32 {
        self.0.font().italic_angle()
    }

    fn glyph_id(&self, c: char) -> GlyphId {
        self.0.font().glyph_id(c)
    }

    fn h_advance_unscaled(&self, id: GlyphId) -> f32 {
        self.0.font().h_advance_unscaled(id)
    }

    fn h_side_bearing_unscaled(&self, id: GlyphId) -> f32 {
        self.0.font().h_side_bearing_unscaled(id)
    }

    fn v_advance_unscaled(&self, id: GlyphId) -> f32 {
        self.0.font().v_advance_unscaled(id)
    }

    fn v_side_bearing_unscaled(&self, id: GlyphId) -> f32 {
        self.0.font().v_side_bearing_unscaled(id)
    }

    fn kern_unscaled(&self, first: GlyphId, second: GlyphId) -> f32 {
        self.0.font().kern_unscaled(first, second)
    }

    fn outline(&self, id: GlyphId) -> Option<Outline> {
        self.0.font().outline(id)
    }

    fn glyph_count(&self) -> usize {
        self.0.font().glyph_count()
    }

    fn codepoint_ids(&self) -> ab_glyph::CodepointIdIter<'_> {
        self.0.font().codepoint_ids()
    }

    fn glyph_raster_image2(
        &self,
        id: GlyphId,
        pixel_size: u16,
    ) -> Option<ab_glyph::v2::GlyphImage<'_>> {
        self.0.font().glyph_raster_image2(id, pixel_size)
    }
}

pub(crate) fn ui_font() -> Option<UiFont> {
    ui_font_with_fallback(crate::ui::fonts::system_cjk_font())
}

pub(crate) fn fallback_latin_font() -> Option<UiFont> {
    crate::ui::fonts::bundled_latin_font().map(UiFont)
}

fn ui_font_with_fallback(system: Option<Arc<crate::ui::fonts::SharedFontVec>>) -> Option<UiFont> {
    system
        .or_else(crate::ui::fonts::bundled_cjk_font)
        .map(UiFont)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capture::buffer::Frame;

    fn solid(width: u32, height: u32, color: [u8; 4], scale: f64) -> Frame {
        let mut rgba = Vec::with_capacity((width * height * 4) as usize);
        for _ in 0..width * height {
            rgba.extend_from_slice(&color);
        }
        Frame {
            width,
            height,
            rgba,
            scale,
        }
    }

    fn styled_rect(color: &str) -> Annotation {
        Annotation::Rect {
            x: 4.0,
            y: 4.0,
            width: 20.0,
            height: 12.0,
            color: color.into(),
            stroke_width: None,
            filled: false,
            dashed: false,
        }
    }

    fn count_matching(frame: &Frame, pred: impl Fn(&[u8]) -> bool) -> usize {
        frame.rgba.chunks_exact(4).filter(|px| pred(px)).count()
    }

    #[test]
    fn parse_hex_color_accepts_known_shapes_and_rejects_others() {
        assert_eq!(parse_hex_color("#e11d48"), Some([225, 29, 72, 255]));
        assert_eq!(parse_hex_color("#FFF"), Some([255, 255, 255, 255]));
        assert_eq!(parse_hex_color("#2563eb80"), Some([0x25, 0x63, 0xeb, 0x80]));
        assert_eq!(parse_hex_color("#e11d4"), None);
        assert_eq!(parse_hex_color("e11d48"), None);
        assert_eq!(parse_hex_color("not-a-color"), None);
        assert_eq!(parse_hex_color("#zzzzzz"), None);
    }

    #[test]
    fn custom_color_reaches_pixels_for_rect_and_arrow() {
        let frame = solid(32, 32, [0, 0, 0, 255], 1.0);
        let rect = styled_rect("#2563eb");
        let rendered = rasterize(&frame, &[rect]).unwrap();
        assert!(
            count_matching(&rendered, |px| px[2] > 180 && px[0] < 90) > 0,
            "rect stroke should be blue"
        );
        assert_eq!(count_matching(&rendered, |px| px[0] > 180 && px[1] < 90), 0);

        let arrow = Annotation::Arrow {
            from: crate::annotate::Point { x: 4.0, y: 28.0 },
            to: crate::annotate::Point { x: 28.0, y: 4.0 },
            color: "#10b981".into(),
            stroke_width: None,
            bidirectional: false,
            curve_offset: None,
        };
        let rendered = rasterize(&frame, &[arrow]).unwrap();
        assert!(count_matching(&rendered, |px| px[1] > 150 && px[2] > 120) > 0);
    }

    #[test]
    fn invalid_color_falls_back_to_default_stroke() {
        let frame = solid(32, 32, [0, 0, 0, 255], 1.0);
        let rect = styled_rect("not-a-color");
        let rendered = rasterize(&frame, &[rect]).unwrap();
        assert!(count_matching(&rendered, |px| px[0] > 180 && px[1] < 90 && px[2] < 110) > 0);
    }

    #[test]
    fn stroke_width_option_thickens_and_clamps() {
        let frame = solid(80, 80, [0, 0, 0, 255], 1.0);
        let arrow_with = |width: Option<f64>| Annotation::Arrow {
            from: crate::annotate::Point { x: 8.0, y: 40.0 },
            to: crate::annotate::Point { x: 72.0, y: 40.0 },
            color: super::super::DEFAULT_COLOR.into(),
            stroke_width: width,
            bidirectional: false,
            curve_offset: None,
        };
        let thin = count_matching(&rasterize(&frame, &[arrow_with(None)]).unwrap(), |px| {
            px[0] > 180
        });
        let medium = count_matching(
            &rasterize(&frame, &[arrow_with(Some(5.0))]).unwrap(),
            |px| px[0] > 180,
        );
        let huge = count_matching(
            &rasterize(&frame, &[arrow_with(Some(50.0))]).unwrap(),
            |px| px[0] > 180,
        );
        let clamped = count_matching(
            &rasterize(&frame, &[arrow_with(Some(24.0))]).unwrap(),
            |px| px[0] > 180,
        );
        assert!(
            medium > thin,
            "width 5 should paint more pixels than default 3"
        );
        assert_eq!(huge, clamped, "width 50 should clamp to 24");

        // 3x HiDPI 下 2/3/5 三档必须严格区分（6 / 9 / 15），不再被 8px 上限截成相同宽度。
        let s2 = resolve_stroke(3.0, Some(2.0));
        let s3 = resolve_stroke(3.0, Some(3.0));
        let s5 = resolve_stroke(3.0, Some(5.0));
        assert!((s2 - 6.0).abs() < 1e-4 && (s3 - 9.0).abs() < 1e-4 && (s5 - 15.0).abs() < 1e-4);
        assert!(s2 < s3 && s3 < s5);
    }

    #[test]
    fn stroke_width_option_scales_with_frame_scale() {
        let frame = solid(64, 64, [0, 0, 0, 255], 2.0);
        let arrow = Annotation::Arrow {
            from: crate::annotate::Point { x: 8.0, y: 32.0 },
            to: crate::annotate::Point { x: 56.0, y: 32.0 },
            color: super::super::DEFAULT_COLOR.into(),
            stroke_width: Some(5.0),
            bidirectional: false,
            curve_offset: None,
        };
        let rendered = rasterize(&frame, std::slice::from_ref(&arrow)).unwrap();
        let wide = count_matching(&rendered, |px| px[0] > 180);
        let frame_scale1 = solid(64, 64, [0, 0, 0, 255], 1.0);
        let rendered_scale1 = rasterize(&frame_scale1, &[arrow]).unwrap();
        let narrow = count_matching(&rendered_scale1, |px| px[0] > 180);
        assert!(
            wide > narrow,
            "5.0 at scale 2 should render as 10px, thicker than 5 at scale 1"
        );
    }

    #[test]
    fn mosaic_ignores_style_and_keeps_existing_behavior() {
        let mut checker = vec![0u8; 16 * 16 * 4];
        for y in 0..16u32 {
            for x in 0..16u32 {
                let i = ((y * 16 + x) * 4) as usize;
                if (x + y) % 2 == 0 {
                    checker[i..i + 4].copy_from_slice(&[255, 255, 255, 255]);
                }
            }
        }
        let frame = Frame {
            width: 16,
            height: 16,
            rgba: checker,
            scale: 1.0,
        };
        let ops = vec![Annotation::Mosaic {
            x: 0.0,
            y: 0.0,
            width: 16.0,
            height: 16.0,
            block: 4,
        }];
        let rendered = rasterize(&frame, &ops).unwrap();
        assert_eq!(&rendered.rgba[0..4], &rendered.rgba[4..8]);
    }

    #[test]
    fn text_color_reaches_pixels_when_font_exists() {
        if ui_font().is_none() {
            return;
        }
        let frame = solid(80, 40, [0, 0, 0, 255], 1.0);
        let ops = vec![Annotation::Text {
            x: 6.0,
            y: 4.0,
            text: "Hi".into(),
            size: 22.0,
            color: "#2563eb".into(),
            background: false,
        }];
        let rendered = rasterize(&frame, &ops).unwrap();
        assert!(count_matching(&rendered, |px| px[2] > 180 && px[0] < 90) > 0);
        assert_eq!(count_matching(&rendered, |px| px[0] > 180 && px[1] < 90), 0);
    }

    #[test]
    fn bundled_cjk_with_latin_fallback_paints_ascii_digits_and_cjk() {
        let primary = ui_font_with_fallback(None).expect("bundled CJK fallback");
        let fallback = fallback_latin_font().expect("bundled Latin fallback");
        for (sample, min_blue) in [("Hi", 180u8), ("7", 180u8), ("中文", 80u8)] {
            let mut frame = solid(96, 40, [0, 0, 0, 255], 1.0);
            draw_text_with_fonts(
                &mut frame.rgba,
                frame.width,
                frame.height,
                6.0,
                4.0,
                sample,
                22.0,
                [37, 99, 235, 255],
                None,
                &primary,
                Some(&fallback),
                true,
            );
            assert!(
                count_matching(&frame, |px| px[2] > min_blue && px[0] < 90) > 0,
                "bundled CJK + Latin fallback must paint {sample:?}"
            );
        }
    }

    #[test]
    fn ellipse_paints_outline_only() {
        let frame = solid(40, 40, [0, 0, 0, 255], 1.0);
        let op = Annotation::Ellipse {
            x: 4.0,
            y: 4.0,
            width: 32.0,
            height: 32.0,
            color: "#e11d48".into(),
            stroke_width: None,
            filled: false,
            dashed: false,
        };
        let rendered = rasterize(&frame, &[op]).unwrap();
        let px = |x: u32, y: u32| {
            let i = ((y * 40 + x) * 4) as usize;
            [
                rendered.rgba[i],
                rendered.rgba[i + 1],
                rendered.rgba[i + 2],
                rendered.rgba[i + 3],
            ]
        };
        assert!(px(20, 4)[0] > 180, "top of ring should be painted");
        assert!(px(4, 20)[0] > 180, "left of ring should be painted");
        assert_eq!(px(20, 20), [0, 0, 0, 255], "center stays untouched");
        assert_eq!(
            px(5, 5),
            [0, 0, 0, 255],
            "box corner outside ring stays untouched"
        );
    }

    #[test]
    fn line_paints_between_endpoints_only() {
        let frame = solid(40, 40, [0, 0, 0, 255], 1.0);
        let op = Annotation::Line {
            from: crate::annotate::Point { x: 4.0, y: 20.0 },
            to: crate::annotate::Point { x: 36.0, y: 20.0 },
            color: "#2563eb".into(),
            stroke_width: Some(3.0),
            dashed: false,
        };
        let rendered = rasterize(&frame, &[op]).unwrap();
        let px = |x: u32, y: u32| {
            let i = ((y * 40 + x) * 4) as usize;
            [
                rendered.rgba[i],
                rendered.rgba[i + 1],
                rendered.rgba[i + 2],
                rendered.rgba[i + 3],
            ]
        };
        assert!(
            px(20, 20)[2] > 180 && px(20, 20)[0] < 90,
            "line body painted"
        );
        assert_eq!(px(20, 4), [0, 0, 0, 255], "unrelated row untouched");
    }

    #[test]
    fn highlighter_blends_flat_semi_transparent_tint_not_stacked_opacity() {
        let frame = solid(40, 40, [0, 0, 0, 255], 1.0);
        let points = vec![
            crate::annotate::Point { x: 4.0, y: 20.0 },
            crate::annotate::Point { x: 36.0, y: 20.0 },
        ];
        let highlighter = Annotation::Highlighter {
            points: points.clone(),
            color: "#e11d48".into(),
            stroke_width: Some(5.0),
        };
        let rendered = rasterize(&frame, &[highlighter]).unwrap();
        let i = ((20 * 40 + 20) * 4) as usize;
        let red = rendered.rgba[i];
        // 0.38 阿尔法叠加在纯黑上应约为 0.38×225≈86，而不是逐段盖章逼近 225。
        assert!(
            (60..=120).contains(&red),
            "highlighter center should stay semi-transparent, got {red}"
        );
        assert_eq!(rendered.rgba[i + 3], 255);

        let pen = Annotation::Pen {
            points,
            color: "#e11d48".into(),
            stroke_width: Some(5.0),
        };
        let opaque = rasterize(&frame, &[pen]).unwrap();
        assert!(
            opaque.rgba[i] > 200,
            "pen stroke should be fully opaque, got {}",
            opaque.rgba[i]
        );
        // 荧光笔导出宽度为 2.4x，覆盖像素数必须明显大于同档位画笔。
        let hi_pixels = count_matching(&rendered, |px| px[0] > 20);
        let pen_pixels = count_matching(&opaque, |px| px[0] > 20);
        assert!(
            hi_pixels > pen_pixels * 2,
            "highlighter (2.4x) must cover >2x pixels of pen: hi={hi_pixels} pen={pen_pixels}"
        );
    }

    #[test]
    fn pen_paints_through_intermediate_points() {
        let frame = solid(40, 40, [0, 0, 0, 255], 1.0);
        let op = Annotation::Pen {
            points: vec![
                crate::annotate::Point { x: 4.0, y: 4.0 },
                crate::annotate::Point { x: 20.0, y: 20.0 },
                crate::annotate::Point { x: 36.0, y: 4.0 },
            ],
            color: "#10b981".into(),
            stroke_width: None,
        };
        let rendered = rasterize(&frame, &[op]).unwrap();
        let painted = |x: u32, y: u32| {
            let i = ((y * 40 + x) * 4) as usize;
            rendered.rgba[i + 1] > 140
        };
        assert!(painted(12, 12), "first segment painted");
        assert!(painted(28, 12), "second segment painted");
        assert!(!painted(20, 36), "outside polyline untouched");
    }

    #[test]
    fn number_paints_circular_badge_with_stroke_and_centered_digit() {
        if ui_font().is_none() {
            return;
        }
        let frame = solid(80, 80, [0, 0, 0, 255], 1.0);
        let op = Annotation::Number {
            x: 40.0,
            y: 40.0,
            value: 7,
            size: 28.0,
            color: "#2563eb".into(),
        };
        let rendered = rasterize(&frame, &[op]).unwrap();
        // 圆形蓝色底盘 + 白色外描边 + 白色居中数字
        assert!(
            count_matching(&rendered, |px| px[2] > 180 && px[0] < 90) > 150,
            "number badge should paint a solid colored circle"
        );
        assert!(
            count_matching(&rendered, |px| px[0] > 200 && px[1] > 200 && px[2] > 200) > 20,
            "number badge should paint contrasting white ring and centered digit"
        );
        // 远离徽章中心的角落保持纯黑
        assert_eq!(pixel_at(&rendered, 4, 4), [0, 0, 0, 255]);
    }

    #[test]
    fn blur_region_loses_original_contrast_and_tiny_region_is_skipped() {
        let mut checker = vec![0u8; 16 * 16 * 4];
        for y in 0..16u32 {
            for x in 0..16u32 {
                let i = ((y * 16 + x) * 4) as usize;
                let value = if (x + y) % 2 == 0 { 255 } else { 0 };
                checker[i..i + 4].copy_from_slice(&[value, value, value, 255]);
            }
        }
        let frame = Frame {
            width: 16,
            height: 16,
            rgba: checker,
            scale: 1.0,
        };
        let luma = |data: &[u8], x: u32, y: u32| data[((y * 16 + x) * 4) as usize];
        let ops = vec![Annotation::Blur {
            x: 0.0,
            y: 0.0,
            width: 16.0,
            height: 16.0,
            sigma: 2.0,
        }];
        let rendered = rasterize(&frame, &ops).unwrap();
        let mut max_delta = 0i32;
        for y in 2..14u32 {
            for x in 2..14u32 {
                let delta = i32::from(luma(&rendered.rgba, x, y))
                    - i32::from(luma(&rendered.rgba, x + 1, y));
                max_delta = max_delta.max(delta.abs());
            }
        }
        assert!(
            max_delta < 60,
            "blurred region should not keep checker contrast, got {max_delta}"
        );

        let tiny = vec![Annotation::Blur {
            x: 4.0,
            y: 4.0,
            width: 1.0,
            height: 1.0,
            sigma: 2.0,
        }];
        let unchanged = rasterize(&frame, &tiny).unwrap();
        assert_eq!(
            unchanged.rgba, frame.rgba,
            "1px blur must not change pixels"
        );
    }

    #[test]
    fn frontend_payload_with_nulls_and_points_parses_and_renders() {
        let json = r##"[
          {"type":"ellipse","x":4,"y":4,"width":20,"height":12,"color":"#2563eb","strokeWidth":5},
          {"type":"line","from":{"x":0,"y":0},"to":{"x":12,"y":12},"color":"#e11d48","strokeWidth":null},
          {"type":"number","x":2,"y":2,"value":3,"size":22,"color":"#e11d48"},
          {"type":"highlighter","points":[{"x":0,"y":0},{"x":10,"y":10}],"color":"#f59e0b","strokeWidth":null},
          {"type":"pen","points":[{"x":0,"y":0},{"x":10,"y":0}],"color":"#e11d48","strokeWidth":2},
          {"type":"blur","x":2,"y":2,"width":10,"height":10,"sigma":4}
        ]"##;
        let ops: Vec<Annotation> = serde_json::from_str(json).unwrap();
        assert_eq!(ops.len(), 6);
        // number 变体需要系统字体;无字体环境只验证解析路径。
        if ui_font().is_none() {
            return;
        }
        let frame = solid(32, 32, [255, 255, 255, 255], 1.0);
        let rendered = rasterize(&frame, &ops).unwrap();
        assert_eq!(rendered.rgba.len(), frame.rgba.len());
    }

    #[test]
    fn blur_region_does_not_retain_original_pixels() {
        // 1px 白线叠在纯黑上:模糊后区域内不得再出现原始 255 像素,
        // 且至少有像素被晕开(白线能量扩散),满足"遮盖区域无原始像素残留"。
        let mut rgba = vec![0u8; 24 * 24 * 4];
        for y in 0..24u32 {
            let i = ((y * 24 + 12) * 4) as usize;
            rgba[i..i + 4].copy_from_slice(&[255, 255, 255, 255]);
        }
        let frame = Frame {
            width: 24,
            height: 24,
            rgba,
            scale: 1.0,
        };
        let ops = vec![Annotation::Blur {
            x: 4.0,
            y: 4.0,
            width: 16.0,
            height: 16.0,
            sigma: 3.0,
        }];
        let rendered = rasterize(&frame, &ops).unwrap();
        let mut spread = 0;
        for y in 4..20u32 {
            for x in 4..20u32 {
                let value = rendered.rgba[((y * 24 + x) * 4) as usize];
                assert!(value < 255, "original pixel kept at {x},{y}");
                if value > 0 {
                    spread += 1;
                }
            }
        }
        assert!(spread > 16, "blur should spread the line, got {spread}");
        // 区域外的白线像素保持原样。
        assert_eq!(rendered.rgba[((2 * 24 + 12) * 4) as usize], 255);
    }

    #[test]
    fn masking_ops_compose_and_keep_frame_shape() {
        let mut checker = vec![0u8; 24 * 24 * 4];
        for y in 0..24u32 {
            for x in 0..24u32 {
                let i = ((y * 24 + x) * 4) as usize;
                let value = if (x + y) % 2 == 0 { 255 } else { 0 };
                checker[i..i + 4].copy_from_slice(&[value, value, value, 255]);
            }
        }
        let frame = Frame {
            width: 24,
            height: 24,
            rgba: checker,
            scale: 1.0,
        };
        let ops = vec![
            Annotation::Blur {
                x: 2.0,
                y: 2.0,
                width: 20.0,
                height: 10.0,
                sigma: 3.0,
            },
            Annotation::Mosaic {
                x: 2.0,
                y: 12.0,
                width: 20.0,
                height: 10.0,
                block: 5,
            },
        ];
        let rendered = rasterize(&frame, &ops).unwrap();
        assert_eq!(rendered.width, 24);
        assert_eq!(rendered.height, 24);
        assert_eq!(rendered.rgba.len(), frame.rgba.len());
        // 两片遮盖区域内相邻行不再保留原始棋盘对比。
        let luma = |x: u32, y: u32| rendered.rgba[((y * 24 + x) * 4) as usize];
        assert!((i32::from(luma(3, 3)) - i32::from(luma(3, 4))).abs() < 80);
        assert!((i32::from(luma(3, 14)) - i32::from(luma(3, 15))).abs() < 120);
    }

    fn pixel_at(frame: &Frame, x: u32, y: u32) -> [u8; 4] {
        let i = ((y * frame.width + x) * 4) as usize;
        [
            frame.rgba[i],
            frame.rgba[i + 1],
            frame.rgba[i + 2],
            frame.rgba[i + 3],
        ]
    }

    #[test]
    fn spotlight_darkens_outside_region_only() {
        let frame = solid(24, 24, [200, 200, 200, 255], 1.0);
        let op = Annotation::Spotlight {
            x: 6.0,
            y: 6.0,
            width: 12.0,
            height: 12.0,
            dim: 0.5,
        };
        let rendered = rasterize(&frame, &[op]).unwrap();
        assert_eq!(
            pixel_at(&rendered, 12, 12),
            [200, 200, 200, 255],
            "inside stays untouched"
        );
        let outside = pixel_at(&rendered, 2, 2)[0];
        assert!(
            (80..=130).contains(&outside),
            "outside should be half darkened, got {outside}"
        );
        // 边界外侧紧邻像素已变暗,但区域边缘内像素保持原值。
        assert!(pixel_at(&rendered, 5, 5)[0] < 200);
        assert_eq!(pixel_at(&rendered, 6, 6), [200, 200, 200, 255]);
    }

    /// 行级压暗实现必须与逐像素 blend_pixel 参考路径逐字节一致
    /// (含非整数边界与矩形部分越界时内外像素的归属)。
    #[test]
    fn spotlight_rowwise_matches_per_pixel_reference() {
        let (width, height) = (10u32, 8u32);
        let mut base = vec![0u8; (width * height * 4) as usize];
        for y in 0..height {
            for x in 0..width {
                let i = ((y * width + x) * 4) as usize;
                let value = (x * 13 + y * 29) as u8;
                base[i..i + 4].copy_from_slice(&[value, 255 - value, value / 2 + 7, 200]);
            }
        }
        for (x, y, w, h, dim) in [
            (2.3f32, 1.7f32, 4.6f32, 3.2f32, 0.37f32),
            (-2.5f32, -1.5f32, 6.0f32, 5.0f32, 0.5f32),
            (7.9f32, 6.9f32, 4.0f32, 4.0f32, 0.9f32),
        ] {
            let mut rowwise = base.clone();
            draw_spotlight(&mut rowwise, width, height, x, y, w, h, dim);
            let mut reference = base.clone();
            for py in 0..height {
                let cy = py as f32 + 0.5;
                for px in 0..width {
                    let cx = px as f32 + 0.5;
                    if cx >= x && cx < x + w && cy >= y && cy < y + h {
                        continue;
                    }
                    blend_pixel(
                        &mut reference,
                        width,
                        height,
                        px as i32,
                        py as i32,
                        [0, 0, 0, 255],
                        dim,
                    );
                }
            }
            assert_eq!(rowwise, reference, "mismatch at x={x} y={y} w={w} h={h}");
        }
    }

    #[test]
    fn magnifier_scales_center_content_and_draws_border() {
        let mut rgba = vec![0u8; 40 * 40 * 4];
        for y in 0..40u32 {
            for x in 0..40u32 {
                let i = ((y * 40 + x) * 4) as usize;
                let value = x as u8;
                rgba[i..i + 4].copy_from_slice(&[value, value, value, 255]);
            }
        }
        let frame = Frame {
            width: 40,
            height: 40,
            rgba,
            scale: 1.0,
        };
        let op = Annotation::Magnifier {
            x: 4.0,
            y: 4.0,
            width: 16.0,
            height: 16.0,
            zoom: 2.0,
            color: "#2563eb".into(),
        };
        let rendered = rasterize(&frame, &[op]).unwrap();
        // 2 倍就近放大:以区域中心为锚,相邻目的像素成对同源。
        let a = pixel_at(&rendered, 8, 12)[0];
        let b = pixel_at(&rendered, 9, 12)[0];
        assert_eq!(a, b, "2x nearest-neighbor should duplicate pixels");
        assert_eq!(pixel_at(&rendered, 12, 12)[0], 12, "center stays in place");
        assert_eq!(a, 10, "left of center samples the inner source pixel");
        // 区域外其余像素不受影响。
        assert_eq!(pixel_at(&rendered, 30, 30)[0], 30);
        // 边框用标注色绘制在区域边缘。
        assert!(count_matching(&rendered, |px| px[2] > 180 && px[0] < 90) > 0);
    }

    #[test]
    fn sticker_paints_bundled_asset_inside_region_only() {
        let frame = solid(64, 64, [0, 0, 0, 255], 1.0);
        let op = Annotation::Sticker {
            x: 8.0,
            y: 8.0,
            width: 48.0,
            height: 48.0,
            sticker: "star".into(),
        };
        let rendered = rasterize(&frame, &[op]).unwrap();
        assert_eq!(
            pixel_at(&rendered, 2, 2),
            [0, 0, 0, 255],
            "outside sticker region must stay untouched"
        );
        let painted = rendered
            .rgba
            .chunks_exact(4)
            .filter(|px| px[0] > 40 || px[1] > 30)
            .count();
        assert!(
            painted > 100,
            "sticker should paint visible pixels, got {painted}"
        );

        let unknown = rasterize(
            &frame,
            &[Annotation::Sticker {
                x: 8.0,
                y: 8.0,
                width: 48.0,
                height: 48.0,
                sticker: "not-a-sticker".into(),
            }],
        )
        .unwrap();
        assert_eq!(unknown.rgba, frame.rgba, "unknown sticker is a no-op");
    }

    #[test]
    fn bubble_paints_body_tail_border_and_clipped_text() {
        let frame = solid(80, 64, [0, 0, 0, 255], 1.0);
        let op = Annotation::Bubble {
            x: 16.0,
            y: 12.0,
            width: 48.0,
            height: 28.0,
            text: String::new(),
            size: 18.0,
            color: "#e11d48".into(),
            tail: None,
        };
        let rendered = rasterize(&frame, &[op]).unwrap();
        let body = pixel_at(&rendered, 40, 24);
        assert!(
            body[0] > 220 && body[1] > 220 && body[2] > 220,
            "bubble body should be filled white, got {body:?}"
        );
        assert_eq!(pixel_at(&rendered, 2, 2), [0, 0, 0, 255]);
        assert!(
            count_matching(&rendered, |px| px[0] > 150 && px[1] < 100) > 0,
            "bubble border should use the annotation color"
        );
        // 尾尖开口处底边（x = 16 + 48*0.28 ≈ 29, y = 40）必须保持白色，不能被红色底边描边穿透。
        let mouth = pixel_at(&rendered, 29, 40);
        assert!(
            mouth[0] > 220 && mouth[1] > 220 && mouth[2] > 220,
            "bubble bottom stroke must leave tail mouth open, got {mouth:?}"
        );
        // 指向尾从主体下缘伸向左下(取三角内部且避开描边线的位置)。
        let tail = pixel_at(&rendered, 24, 42);
        assert!(
            tail[0] > 200 && tail[1] > 200,
            "tail should connect below the body, got {tail:?}"
        );
    }

    #[test]
    fn bubble_text_wraps_inside_bubble_when_font_exists() {
        if ui_font().is_none() {
            return;
        }
        let frame = solid(120, 80, [0, 0, 0, 255], 1.0);
        let bubble = |text: &str| Annotation::Bubble {
            x: 10.0,
            y: 10.0,
            width: 90.0,
            height: 46.0,
            text: text.to_string(),
            size: 18.0,
            color: "#2563eb".into(),
            tail: None,
        };
        let baseline = rasterize(&frame, &[bubble("")]).unwrap();
        let rendered = rasterize(
            &frame,
            &[bubble("one two three four five six seven eight nine")],
        )
        .unwrap();
        // 有文字与无文字的差异必须全部落在气泡裁剪框内:文字不越界。
        let mut changed = 0;
        for y in 0..80u32 {
            for x in 0..120u32 {
                if pixel_at(&baseline, x, y) == pixel_at(&rendered, x, y) {
                    continue;
                }
                assert!(
                    (10..100).contains(&x) && (10..56).contains(&y),
                    "text changed pixels outside bubble at {x},{y}"
                );
                changed += 1;
            }
        }
        assert!(
            changed > 10,
            "wrapped text should be visible, got {changed}"
        );
    }

    #[test]
    fn erase_fills_with_selected_color_or_surrounding_average() {
        let frame = solid(32, 32, [10, 20, 30, 255], 1.0);
        let colored = rasterize(
            &frame,
            &[Annotation::Erase {
                x: 8.0,
                y: 8.0,
                width: 16.0,
                height: 16.0,
                color: Some("#2563eb".into()),
            }],
        )
        .unwrap();
        assert_eq!(pixel_at(&colored, 16, 16), [0x25, 0x63, 0xeb, 255]);
        assert_eq!(pixel_at(&colored, 2, 2), [10, 20, 30, 255]);

        // 区域用周边均值填充:黑色区域被浅灰周边覆盖。
        let mut rgba = vec![0u8; 32 * 32 * 4];
        for y in 0..32u32 {
            for x in 0..32u32 {
                let i = ((y * 32 + x) * 4) as usize;
                let value = if (8..16).contains(&x) && (8..16).contains(&y) {
                    0
                } else {
                    200
                };
                rgba[i..i + 4].copy_from_slice(&[value, value, value, 255]);
            }
        }
        let framed = Frame {
            width: 32,
            height: 32,
            rgba,
            scale: 1.0,
        };
        let averaged = rasterize(
            &framed,
            &[Annotation::Erase {
                x: 8.0,
                y: 8.0,
                width: 8.0,
                height: 8.0,
                color: None,
            }],
        )
        .unwrap();
        assert_eq!(
            pixel_at(&averaged, 12, 12),
            [200, 200, 200, 255],
            "auto erase should fill with surrounding average"
        );
        assert_eq!(pixel_at(&averaged, 2, 2), [200, 200, 200, 255]);
    }

    #[test]
    fn bubble_with_negative_extent_is_normalized_not_panicking() {
        let frame = solid(64, 64, [0, 0, 0, 255], 1.0);
        let op = Annotation::Bubble {
            x: 50.0,
            y: 50.0,
            width: -30.0,
            height: -20.0,
            text: String::new(),
            size: 18.0,
            color: "#e11d48".into(),
            tail: None,
        };
        let rendered = rasterize(&frame, &[op]).unwrap();
        // 归一化后区域为(20,30)-(50,50),主体中心应为白色。
        let body = pixel_at(&rendered, 35, 40);
        assert!(
            body[0] > 220 && body[1] > 220 && body[2] > 220,
            "normalized bubble body should be white, got {body:?}"
        );
        assert_eq!(pixel_at(&rendered, 2, 2), [0, 0, 0, 255]);
    }

    #[test]
    fn r5_frontend_payload_parses_and_renders() {
        let json = r##"[
          {"type":"spotlight","x":2,"y":2,"width":20,"height":12,"dim":0.5},
          {"type":"magnifier","x":2,"y":2,"width":16,"height":16,"zoom":3,"color":"#2563eb"},
          {"type":"bubble","x":2,"y":2,"width":60,"height":30,"text":"嗨","size":18,"color":"#e11d48"},
          {"type":"sticker","x":4,"y":4,"width":20,"height":20,"sticker":"check"},
          {"type":"erase","x":0,"y":0,"width":8,"height":8,"color":null},
          {"type":"erase","x":8,"y":0,"width":8,"height":8,"color":"#111827"}
        ]"##;
        let ops: Vec<Annotation> = serde_json::from_str(json).unwrap();
        assert_eq!(ops.len(), 6);
        // bubble 文本需要系统字体;无字体环境只验证解析路径。
        if ui_font().is_none() {
            return;
        }
        let frame = solid(32, 32, [255, 255, 255, 255], 1.0);
        let rendered = rasterize(&frame, &ops).unwrap();
        assert_eq!(rendered.rgba.len(), frame.rgba.len());
    }

    #[test]
    fn r5_tools_compose_and_keep_frame_shape() {
        let frame = solid(64, 64, [128, 128, 128, 255], 1.0);
        let ops = vec![
            Annotation::Spotlight {
                x: 4.0,
                y: 4.0,
                width: 56.0,
                height: 56.0,
                dim: 0.3,
            },
            Annotation::Magnifier {
                x: 20.0,
                y: 20.0,
                width: 20.0,
                height: 20.0,
                zoom: 2.0,
                color: "#2563eb".into(),
            },
            Annotation::Bubble {
                x: 6.0,
                y: 6.0,
                width: 40.0,
                height: 24.0,
                text: String::new(),
                size: 18.0,
                color: "#e11d48".into(),
                tail: None,
            },
            Annotation::Sticker {
                x: 40.0,
                y: 40.0,
                width: 16.0,
                height: 16.0,
                sticker: "star".into(),
            },
            Annotation::Erase {
                x: 2.0,
                y: 50.0,
                width: 10.0,
                height: 10.0,
                color: None,
            },
        ];
        let rendered = rasterize(&frame, &ops).unwrap();
        assert_eq!(rendered.width, 64);
        assert_eq!(rendered.height, 64);
        assert_eq!(rendered.rgba.len(), frame.rgba.len());
        // 全图整体变暗(聚光灯 dim),但未被任何图元覆盖的角落在被压暗后仍保留色相。
        let corner = pixel_at(&rendered, 63, 0);
        assert!(corner[0] < 128 && corner[0] > 0);
    }

    #[test]
    fn ui_font_shares_reclaimable_backing_with_ui_fonts() {
        let Some(shared) = crate::ui::fonts::system_cjk_font() else {
            let fallback = ui_font().expect("bundled cjk fallback");
            let bundled = crate::ui::fonts::bundled_cjk_font().expect("bundled cjk");
            assert!(Arc::ptr_eq(&fallback.0, &bundled));
            return;
        };
        let raster_font = ui_font().expect("raster ui font");
        assert!(
            Arc::ptr_eq(&raster_font.0, &shared),
            "raster and ui::fonts must share one system font Arc"
        );
    }

    #[test]
    fn ui_font_falls_back_to_bundled_cjk_when_system_font_missing() {
        let fallback = ui_font_with_fallback(None).expect("bundled cjk fallback");
        let bundled = crate::ui::fonts::bundled_cjk_font().expect("bundled cjk");
        assert!(Arc::ptr_eq(&fallback.0, &bundled));
        assert_ne!(fallback.glyph_id('中').0, 0);
        assert_ne!(fallback.glyph_id('窗').0, 0);
        assert!(fallback
            .outline_glyph(fallback.glyph_id('中').with_scale(20.0))
            .is_some());
    }

    #[test]
    fn filled_rect_and_ellipse_paint_interior_pixels() {
        let frame = solid(40, 40, [0, 0, 0, 255], 1.0);
        let filled_rect = Annotation::Rect {
            x: 8.0,
            y: 8.0,
            width: 24.0,
            height: 24.0,
            color: "#2563eb".into(),
            stroke_width: None,
            filled: true,
            dashed: false,
        };
        let rendered_rect = rasterize(&frame, &[filled_rect]).unwrap();
        let center = pixel_at(&rendered_rect, 20, 20);
        assert_eq!(center, [0x25, 0x63, 0xeb, 255]);
        assert_eq!(pixel_at(&rendered_rect, 2, 2), [0, 0, 0, 255]);

        let filled_ellipse = Annotation::Ellipse {
            x: 4.0,
            y: 4.0,
            width: 32.0,
            height: 32.0,
            color: "#e11d48".into(),
            stroke_width: None,
            filled: true,
            dashed: false,
        };
        let rendered_ellipse = rasterize(&frame, &[filled_ellipse]).unwrap();
        let center = pixel_at(&rendered_ellipse, 20, 20);
        assert_eq!(center, [0xe1, 0x1d, 0x48, 255]);
        assert_eq!(pixel_at(&rendered_ellipse, 5, 5), [0, 0, 0, 255]);
    }

    #[test]
    fn text_with_background_paints_contrasting_pill_behind_glyphs() {
        let frame = solid(120, 50, [10, 10, 10, 255], 1.0);
        let op = Annotation::Text {
            x: 16.0,
            y: 12.0,
            text: "Hi".into(),
            size: 20.0,
            color: "#111827".into(),
            background: true,
        };
        let rendered = rasterize(&frame, &[op]).unwrap();
        // Dark text gets a light pill background; padding pixel left of text must turn light.
        let pad_pixel = pixel_at(&rendered, 13, 20);
        assert!(
            pad_pixel[0] > 200 && pad_pixel[1] > 200 && pad_pixel[2] > 200,
            "expected light pill behind dark text, got {pad_pixel:?}"
        );
    }

    #[test]
    fn bidirectional_curved_arrow_dashed_shapes_and_ruler_rasterize() {
        let frame = solid(120, 80, [0, 0, 0, 255], 1.0);
        let straight = Annotation::Arrow {
            from: Point { x: 10.0, y: 40.0 },
            to: Point { x: 110.0, y: 40.0 },
            color: "#e11d48".into(),
            stroke_width: Some(3.0),
            bidirectional: false,
            curve_offset: None,
        };
        let curved_bi = Annotation::Arrow {
            from: Point { x: 10.0, y: 40.0 },
            to: Point { x: 110.0, y: 40.0 },
            color: "#e11d48".into(),
            stroke_width: Some(3.0),
            bidirectional: true,
            curve_offset: Some((0.0, -32.0)),
        };
        let r_straight = rasterize(&frame, &[straight]).unwrap();
        let r_curved = rasterize(&frame, &[curved_bi]).unwrap();
        // 弯曲箭头中点上移至 y ≈ 24，此处应被绘制而直线在此处为黑。
        assert_eq!(pixel_at(&r_straight, 60, 24), [0, 0, 0, 255]);
        assert!(pixel_at(&r_curved, 60, 24)[0] > 180);

        let solid_rect = Annotation::Rect {
            x: 10.0,
            y: 10.0,
            width: 100.0,
            height: 60.0,
            color: "#2563eb".into(),
            stroke_width: Some(2.0),
            filled: false,
            dashed: false,
        };
        let dashed_rect = Annotation::Rect {
            x: 10.0,
            y: 10.0,
            width: 100.0,
            height: 60.0,
            color: "#2563eb".into(),
            stroke_width: Some(2.0),
            filled: false,
            dashed: true,
        };
        let solid_px = count_matching(&rasterize(&frame, &[solid_rect]).unwrap(), |p| p[2] > 180);
        let dashed_px = count_matching(&rasterize(&frame, &[dashed_rect]).unwrap(), |p| p[2] > 180);
        assert!(dashed_px > 20 && dashed_px < solid_px);

        let ruler = Annotation::Ruler {
            x1: 12.0,
            y1: 40.0,
            x2: 108.0,
            y2: 40.0,
            color: "#10b981".into(),
            scale_factor: 2.0,
        };
        let r_ruler = rasterize(&frame, &[ruler]).unwrap();
        assert!(count_matching(&r_ruler, |p| p[1] > 140) > 100);
    }

    #[test]
    fn resolve_arrow_head_scales_proportionally_under_hidpi() {
        // 3x HiDPI 下细/中/粗三档线宽（6/9/15 物理像素）对应的箭头头部严格递增且不再被 28px 截断。
        let h2 = resolve_arrow_head(resolve_stroke(3.0, Some(2.0)));
        let h3 = resolve_arrow_head(resolve_stroke(3.0, Some(3.0)));
        let h5 = resolve_arrow_head(resolve_stroke(3.0, Some(5.0)));
        assert!((h2 - 28.0).abs() < 0.01);
        assert!((h3 - 42.0).abs() < 0.01);
        assert!((h5 - 70.0).abs() < 0.01);
        assert!(h2 < h3 && h3 < h5);

        // 在 3x HiDPI 画面上实际光栅化粗箭头，确认箭头翅翼纵向跨度超过旧 28px 上限。
        let frame = solid(240, 160, [0, 0, 0, 255], 3.0);
        let op = Annotation::Arrow {
            from: Point { x: 20.0, y: 80.0 },
            to: Point { x: 200.0, y: 80.0 },
            color: "#e11d48".into(),
            stroke_width: Some(5.0),
            bidirectional: false,
            curve_offset: None,
        };
        let out = rasterize(&frame, &[op]).unwrap();
        // head = 70, spread = 70 * 0.42 = 29.4 -> 在 x = 200 - 65 = 135 处，y = 80 ± 24 应仍处于箭头三角形内。
        assert!(pixel_at(&out, 135, 56)[0] > 180);
        assert!(pixel_at(&out, 135, 104)[0] > 180);
    }
}
