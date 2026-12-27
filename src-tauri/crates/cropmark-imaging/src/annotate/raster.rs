use std::sync::Arc;

use ab_glyph::{Font, FontVec, GlyphId, Outline, PxScale, ScaleFont};

use super::blur;
use super::mosaic::{pixelate, pixelate_masked};
use super::{
    exportable, Annotation, Point, ERASE_SAMPLE_RING, HIGHLIGHTER_ALPHA, MAX_MAGNIFIER_ZOOM,
    MIN_MAGNIFIER_ZOOM,
};
use cropmark_core::buffer::Frame;
use cropmark_core::error::CaptureError;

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
/// 多个 `Spotlight` 按并集镂空渲染且互不压暗（R3）。
pub fn rasterize_lenient(frame: &Frame, annotations: &[Annotation]) -> Frame {
    let mut out = frame.clone();
    let ops = exportable(annotations);
    let (spotlights, max_dim) = collect_spotlights(&ops);
    let mut spotlights_applied = false;
    for op in &ops {
        if matches!(op, Annotation::Spotlight { .. }) {
            if !spotlights_applied && !spotlights.is_empty() && max_dim > 0.0 {
                draw_spotlights_union(&mut out.rgba, out.width, out.height, &spotlights, max_dim);
                spotlights_applied = true;
            }
            continue;
        }
        let _ = apply_one(&mut out.rgba, out.width, out.height, out.scale, op);
    }
    out
}

/// 把图元列表应用到任意 RGBA 缓冲,过滤退化图元(`exportable`)。
/// 与 `rasterize` 共用同一几何/颜色/字体管线:选区即时标注的合成呈现与
/// 最终输出(`rasterize`)走同一实现,保证所见即所得(ADR-14)。
/// 多个 `Spotlight` 按并集镂空渲染且互不压暗（R3）。
pub fn apply_annotations(
    rgba: &mut [u8],
    width: u32,
    height: u32,
    scale: f64,
    annotations: &[Annotation],
) -> Result<(), CaptureError> {
    let ops = exportable(annotations);
    let (spotlights, max_dim) = collect_spotlights(&ops);
    let mut spotlights_applied = false;
    for op in &ops {
        if matches!(op, Annotation::Spotlight { .. }) {
            if !spotlights_applied && !spotlights.is_empty() && max_dim > 0.0 {
                draw_spotlights_union(rgba, width, height, &spotlights, max_dim);
                spotlights_applied = true;
            }
            continue;
        }
        apply_one(rgba, width, height, scale, op)?;
    }
    Ok(())
}

fn collect_spotlights(ops: &[Annotation]) -> (Vec<(f32, f32, f32, f32)>, f32) {
    let mut rects = Vec::new();
    let mut max_dim = 0.0f32;
    for op in ops {
        if let Annotation::Spotlight {
            x,
            y,
            width,
            height,
            dim,
        } = op
        {
            let (nx, ny, nw, nh) = normalized(*x, *y, *width, *height);
            let clamped_dim = (*dim).clamp(0.0, 1.0) as f32;
            if nw >= 1.0 && nh >= 1.0 && clamped_dim > 0.0 {
                rects.push((nx, ny, nx + nw, ny + nh));
                max_dim = max_dim.max(clamped_dim);
            }
        }
    }
    (rects, max_dim)
}

/// 单个图元,不做 `exportable` 过滤:合成器的拖动草稿需要即时反馈,
/// 即便当前尺寸尚未达到导出下限也要可见。
pub fn apply_annotation(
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
        Annotation::MosaicBrush {
            points,
            radius,
            block,
        } => {
            if let Some((bx0, by0, mw, mh, mask)) = build_brush_mask(points, *radius, buf_w, buf_h)
            {
                pixelate_masked(rgba, buf_w, buf_h, bx0, by0, mw, mh, &mask, *block);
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
            corner_radius,
        } => {
            let (x0, y0, w, h) = normalized(*x, *y, *width, *height);
            let rgba_color = resolve_color(color);
            let r = if corner_radius.is_finite() && *corner_radius > 0.0 {
                (*corner_radius as f32).min(w * 0.5).min(h * 0.5)
            } else {
                0.0
            };
            if *filled {
                if r > 0.5 {
                    fill_rounded_rect_aa(rgba, buf_w, buf_h, x0, y0, w, h, r, rgba_color);
                } else {
                    fill_rect(rgba, buf_w, buf_h, x0, y0, w, h, rgba_color);
                }
            } else if *dashed {
                let thickness = resolve_stroke(scale, *stroke_width);
                if r > 0.5 || rgba_color[3] < 255 {
                    draw_dashed_rounded_rect(
                        rgba, buf_w, buf_h, x0, y0, w, h, r, thickness, rgba_color,
                    );
                } else {
                    draw_dashed_rect(rgba, buf_w, buf_h, x0, y0, w, h, thickness, rgba_color);
                }
            } else {
                let thickness = resolve_stroke(scale, *stroke_width);
                if r > 0.5 || rgba_color[3] < 255 {
                    draw_rounded_rect_sdf(
                        rgba, buf_w, buf_h, x0, y0, w, h, r, thickness, rgba_color,
                    );
                } else {
                    draw_rect(rgba, buf_w, buf_h, x0, y0, w, h, thickness, rgba_color);
                }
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
            stroke,
            shadow,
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
            if *shadow && !text.trim().is_empty() {
                let dx = (px_size * 0.06).clamp(1.5, 4.0);
                let dy = (px_size * 0.08).clamp(2.0, 5.0);
                let shadow_alpha = ((f32::from(fg[3]) / 255.0) * 150.0).round().clamp(1.0, 255.0) as u8;
                let _ = draw_text(
                    rgba,
                    buf_w,
                    buf_h,
                    *x as f32 + dx,
                    *y as f32 + dy,
                    text,
                    px_size,
                    [0, 0, 0, shadow_alpha],
                    None,
                );
            }
            if *stroke && !text.trim().is_empty() {
                let stroke_r = (px_size * 0.075).clamp(1.2, 3.5);
                let stroke_col = super::text_stroke_color(fg);
                let _ = draw_text_outline(
                    rgba,
                    buf_w,
                    buf_h,
                    *x as f32,
                    *y as f32,
                    text,
                    px_size,
                    stroke_r,
                    stroke_col,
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
            } else if rgba_color[3] < 255 {
                draw_polyline_translucent(
                    rgba,
                    buf_w,
                    buf_h,
                    &[*from, *to],
                    thickness,
                    [rgba_color[0], rgba_color[1], rgba_color[2], 255],
                    f32::from(rgba_color[3]) / 255.0,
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
            let rgba_color = resolve_color(color);
            let thickness = resolve_stroke(scale, *stroke_width);
            if rgba_color[3] < 255 {
                draw_polyline_translucent(
                    rgba,
                    buf_w,
                    buf_h,
                    points,
                    thickness,
                    [rgba_color[0], rgba_color[1], rgba_color[2], 255],
                    f32::from(rgba_color[3]) / 255.0,
                );
            } else {
                draw_polyline(rgba, buf_w, buf_h, points, thickness, rgba_color);
            }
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
        Annotation::BlurBrush {
            points,
            radius,
            sigma,
        } => {
            if let Some((bx0, by0, mw, mh, mask)) = build_brush_mask(points, *radius, buf_w, buf_h)
            {
                blur::gaussian_masked(rgba, buf_w, buf_h, bx0, by0, mw, mh, &mask, *sigma);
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

/// 多聚光灯并集镂空渲染（R3）：汇总所有高亮矩形的并集，仅对所有高亮区之外的像素统一压暗一次，
/// 任意聚光灯内部均保持原始亮度，互不压暗。
fn draw_spotlights_union(
    rgba: &mut [u8],
    width: u32,
    height: u32,
    rects: &[(f32, f32, f32, f32)],
    dim: f32,
) {
    if dim <= 0.0 || rects.is_empty() || width == 0 || height == 0 {
        return;
    }
    if rects.len() == 1 {
        let (x0, y0, x1, y1) = rects[0];
        draw_spotlight(rgba, width, height, x0, y0, x1 - x0, y1 - y0, dim);
        return;
    }
    let keep = 1.0 - dim.clamp(0.0, 1.0);
    let dim_row = |row: &mut [u8]| {
        for pixel in row.chunks_exact_mut(4) {
            for channel in &mut pixel[..3] {
                *channel = (f32::from(*channel) * keep).round() as u8;
            }
            pixel[3] = 255;
        }
    };
    let w = width as usize;
    let h = height as usize;
    let mut intervals: Vec<(usize, usize)> = Vec::with_capacity(rects.len());
    for py in 0..h {
        let row_start = py * w * 4;
        if row_start + w * 4 > rgba.len() {
            break;
        }
        let row = &mut rgba[row_start..row_start + w * 4];
        let cy = py as f32 + 0.5;
        intervals.clear();
        for &(x0, y0, x1, y1) in rects {
            if ![x0, y0, x1, y1].iter().all(|v| v.is_finite()) {
                continue;
            }
            if cy >= y0 && cy < y1 {
                let left = ((x0 - 0.5).ceil().max(0.0) as usize).min(w);
                let right = ((x1 - 0.5).ceil().max(0.0) as usize).min(w);
                if left < right {
                    intervals.push((left, right));
                }
            }
        }
        if intervals.is_empty() {
            dim_row(row);
            continue;
        }
        intervals.sort_unstable_by_key(|&(l, _)| l);
        let mut cursor = 0usize;
        for &(left, right) in &intervals {
            if left > cursor {
                dim_row(&mut row[cursor * 4..left * 4]);
            }
            if right > cursor {
                cursor = right;
            }
        }
        if cursor < w {
            dim_row(&mut row[cursor * 4..]);
        }
    }
}

/// 为自由路径打码（马赛克/模糊画笔）生成局部覆盖掩码与包围盒 `(bx0, by0, mw, mh, mask)`。
fn build_brush_mask(
    points: &[Point],
    radius: f64,
    buf_w: u32,
    buf_h: u32,
) -> Option<(u32, u32, u32, u32, Vec<u8>)> {
    if points.is_empty() || !radius.is_finite() || radius < 1.0 || buf_w == 0 || buf_h == 0 {
        return None;
    }
    let r = (radius as f32).clamp(1.0, 256.0);
    let (mut min_x, mut min_y, mut max_x, mut max_y) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
    for point in points {
        let (x, y) = (point.x as f32, point.y as f32);
        if !x.is_finite() || !y.is_finite() {
            continue;
        }
        min_x = min_x.min(x);
        min_y = min_y.min(y);
        max_x = max_x.max(x);
        max_y = max_y.max(y);
    }
    if min_x > max_x || min_y > max_y {
        return None;
    }
    let bx0 = (min_x - r - 1.0).floor().max(0.0) as u32;
    let by0 = (min_y - r - 1.0).floor().max(0.0) as u32;
    let bx1 = (max_x + r + 1.0).ceil().min(buf_w as f32).max(0.0) as u32;
    let by1 = (max_y + r + 1.0).ceil().min(buf_h as f32).max(0.0) as u32;
    if bx1 <= bx0 || by1 <= by0 {
        return None;
    }
    let mw = bx1 - bx0;
    let mh = by1 - by0;
    let mut mask = vec![0u8; mw as usize * mh as usize];
    if points.len() == 1 {
        stamp_disk_mask(
            &mut mask,
            mw,
            mh,
            points[0].x as f32 - bx0 as f32,
            points[0].y as f32 - by0 as f32,
            r,
        );
    } else {
        for pair in points.windows(2) {
            stamp_line_mask(
                &mut mask,
                mw,
                mh,
                pair[0].x as f32 - bx0 as f32,
                pair[0].y as f32 - by0 as f32,
                pair[1].x as f32 - bx0 as f32,
                pair[1].y as f32 - by0 as f32,
                r,
            );
        }
    }
    Some((bx0, by0, mw, mh, mask))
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
    let prefer_latin = cropmark_core::fonts::system_cjk_font().is_none();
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
fn fill_rounded_rect_aa(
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
    if w < 1.0 || h < 1.0 {
        return;
    }
    let radius = radius.clamp(0.0, (w * 0.5).min(h * 0.5));
    let min_x = (x - 1.0).floor().max(0.0) as i32;
    let max_x = (x + w + 1.0).ceil().min(width as f32) as i32;
    let min_y = (y - 1.0).floor().max(0.0) as i32;
    let max_y = (y + h + 1.0).ceil().min(height as f32) as i32;
    for py in min_y..max_y {
        let ly = py as f32 + 0.5 - y;
        for px in min_x..max_x {
            let lx = px as f32 + 0.5 - x;
            let dist = rounded_rect_sdf(lx, ly, w, h, radius);
            let cover = (0.5 - dist).clamp(0.0, 1.0);
            if cover > 0.0 {
                blend_pixel(rgba, width, height, px, py, color, cover);
            }
        }
    }
}

/// 基于有向距离场的抗锯齿圆角矩形描边（单次每像素混合，完美支持 `#rrggbbaa` 半透明无角点叠暗）。
#[allow(clippy::too_many_arguments)]
fn draw_rounded_rect_sdf(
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
) {
    if w < 1.0 || h < 1.0 {
        return;
    }
    let radius = radius.clamp(0.0, (w * 0.5).min(h * 0.5));
    let half = (thickness * 0.5).max(0.8);
    let min_x = (x - half - 1.5).floor().max(0.0) as i32;
    let max_x = (x + w + half + 1.5).ceil().min(width as f32) as i32;
    let min_y = (y - half - 1.5).floor().max(0.0) as i32;
    let max_y = (y + h + half + 1.5).ceil().min(height as f32) as i32;
    for py in min_y..max_y {
        let ly = py as f32 + 0.5 - y;
        for px in min_x..max_x {
            let lx = px as f32 + 0.5 - x;
            let dist = rounded_rect_sdf(lx, ly, w, h, radius);
            let cover = (half + 0.5 - dist.abs()).clamp(0.0, 1.0);
            if cover > 0.0 {
                blend_pixel(rgba, width, height, px, py, color, cover);
            }
        }
    }
}

/// 虚线圆角矩形（沿周长等弧长采样入掩码后统一混合，支持圆角与 `#rrggbbaa` 半透明）。
#[allow(clippy::too_many_arguments)]
fn draw_dashed_rounded_rect(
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
) {
    if w < 1.0 || h < 1.0 {
        return;
    }
    let r = radius.clamp(0.0, (w * 0.5).min(h * 0.5));
    let line_r = (thickness * 0.5).max(0.8);
    let dash = (thickness * 3.2).max(6.0);
    let gap = (thickness * 2.2).max(4.0);
    let period = dash + gap;

    let mut perimeter: Vec<(f32, f32)> = Vec::new();
    let push_arc = |pts: &mut Vec<(f32, f32)>, cx: f32, cy: f32, start: f32, end: f32| {
        if r <= 0.5 {
            pts.push((cx, cy));
            return;
        }
        let steps = ((r * std::f32::consts::FRAC_PI_2).ceil() as usize).clamp(4, 64);
        for i in 0..=steps {
            let t = start + (end - start) * (i as f32 / steps as f32);
            pts.push((cx + r * t.cos(), cy + r * t.sin()));
        }
    };
    // 顺时针采样四圆角及连接直边
    push_arc(
        &mut perimeter,
        x + r,
        y + r,
        std::f32::consts::PI,
        std::f32::consts::PI * 1.5,
    );
    push_arc(
        &mut perimeter,
        x + w - r,
        y + r,
        std::f32::consts::PI * 1.5,
        std::f32::consts::TAU,
    );
    push_arc(
        &mut perimeter,
        x + w - r,
        y + h - r,
        0.0,
        std::f32::consts::FRAC_PI_2,
    );
    push_arc(
        &mut perimeter,
        x + r,
        y + h - r,
        std::f32::consts::FRAC_PI_2,
        std::f32::consts::PI,
    );
    if let Some(&first) = perimeter.first() {
        perimeter.push(first);
    }

    let bx0 = (x - line_r - 1.5).floor().max(0.0) as u32;
    let by0 = (y - line_r - 1.5).floor().max(0.0) as u32;
    let bx1 = (x + w + line_r + 1.5).ceil().min(width as f32).max(0.0) as u32;
    let by1 = (y + h + line_r + 1.5).ceil().min(height as f32).max(0.0) as u32;
    if bx1 <= bx0 || by1 <= by0 {
        return;
    }
    let mw = bx1 - bx0;
    let mh = by1 - by0;
    let mut mask = vec![0u8; mw as usize * mh as usize];
    let mut dist = 0.0f32;
    for pair in perimeter.windows(2) {
        let (x0, y0) = pair[0];
        let (x1, y1) = pair[1];
        let seg = (x1 - x0).hypot(y1 - y0);
        if seg < 1e-4 {
            continue;
        }
        let steps = (seg * 2.0).ceil() as usize;
        for s in 0..=steps {
            let t = s as f32 / steps as f32;
            let d = dist + seg * t;
            if (d % period) <= dash {
                stamp_disk_mask(
                    &mut mask,
                    mw,
                    mh,
                    x0 + (x1 - x0) * t - bx0 as f32,
                    y0 + (y1 - y0) * t - by0 as f32,
                    line_r,
                );
            }
        }
        dist += seg;
    }
    for my in 0..mh {
        for mx in 0..mw {
            let cover = f32::from(mask[(my * mw + mx) as usize]) / 255.0;
            if cover > 0.0 {
                blend_pixel(
                    rgba,
                    width,
                    height,
                    (bx0 + mx) as i32,
                    (by0 + my) as i32,
                    color,
                    cover,
                );
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn blend_coverage_mask(
    rgba: &mut [u8],
    width: u32,
    height: u32,
    bx0: u32,
    by0: u32,
    mw: u32,
    mh: u32,
    mask: &[u8],
    color: [u8; 4],
) {
    for my in 0..mh {
        for mx in 0..mw {
            let cover = f32::from(mask[(my * mw + mx) as usize]) / 255.0;
            if cover > 0.0 {
                blend_pixel(
                    rgba,
                    width,
                    height,
                    (bx0 + mx) as i32,
                    (by0 + my) as i32,
                    color,
                    cover,
                );
            }
        }
    }
}

fn stamp_triangle_mask(
    mask: &mut [u8],
    mw: u32,
    mh: u32,
    a: (f32, f32),
    b: (f32, f32),
    c: (f32, f32),
) {
    let min_x = a.0.min(b.0).min(c.0).floor().max(0.0) as i32;
    let max_x = a.0.max(b.0).max(c.0).ceil().min(mw.saturating_sub(1) as f32) as i32;
    let min_y = a.1.min(b.1).min(c.1).floor().max(0.0) as i32;
    let max_y = a.1.max(b.1).max(c.1).ceil().min(mh.saturating_sub(1) as f32) as i32;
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
                mask[(y as u32 * mw + x as u32) as usize] = 255;
            }
        }
    }
}

fn rounded_rect_sdf(lx: f32, ly: f32, w: f32, h: f32, r: f32) -> f32 {
    let px = lx - w * 0.5;
    let py = ly - h * 0.5;
    let qx = px.abs() - w * 0.5 + r;
    let qy = py.abs() - h * 0.5 + r;
    qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - r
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
pub fn resolve_stroke(scale: f64, width: Option<f64>) -> f32 {
    match width {
        Some(width) if width.is_finite() && width > 0.0 => {
            (width as f32 * scale.max(1.0) as f32).clamp(2.0, 24.0)
        }
        _ => stroke_width(scale),
    }
}

/// 箭头头部长度（物理像素）：按物理线宽同比例缩放并匹配 24px 线宽上限，
/// 与 `ui/annotation/ui.rs` 共享同一公式，确保任意 DPI 与画布缩放下预览与导出严格一致。
pub fn resolve_arrow_head(thickness_phys: f32) -> f32 {
    (14.0 * (thickness_phys / 3.0)).clamp(10.0, 84.0)
}

/// 颜色解析非法串回退默认玫红。
fn resolve_color(input: &str) -> [u8; 4] {
    parse_hex_color(input).unwrap_or(STROKE)
}

/// 解析 `#rgb` / `#rrggbb` / `#rrggbbaa`，其余形式返回 None。
pub fn parse_hex_color(input: &str) -> Option<[u8; 4]> {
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
/// 保证任意宽高比下的线宽与箭头/矩形一致；半透明颜色统一走覆盖掩码单次混合。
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
    if w < 1.0 || h < 1.0 || color[3] == 0 {
        return;
    }
    let cx = x + w * 0.5;
    let cy = y + h * 0.5;
    let rx = w * 0.5;
    let ry = h * 0.5;
    let radius = (thickness * 0.5).max(0.8);
    let steps = (((rx + ry) * std::f32::consts::PI * 2.0).ceil() as i32).clamp(24, 8192);
    if color[3] < 255 {
        let bx0 = (x - radius - 1.5).floor().max(0.0) as u32;
        let by0 = (y - radius - 1.5).floor().max(0.0) as u32;
        let bx1 = (x + w + radius + 1.5).ceil().min(width as f32).max(0.0) as u32;
        let by1 = (y + h + radius + 1.5).ceil().min(height as f32).max(0.0) as u32;
        if bx1 <= bx0 || by1 <= by0 {
            return;
        }
        let mw = bx1 - bx0;
        let mh = by1 - by0;
        let mut mask = vec![0u8; mw as usize * mh as usize];
        for i in 0..=steps {
            let t = i as f32 / steps as f32 * std::f32::consts::TAU;
            stamp_disk_mask(
                &mut mask,
                mw,
                mh,
                cx + rx * t.cos() - bx0 as f32,
                cy + ry * t.sin() - by0 as f32,
                radius,
            );
        }
        blend_coverage_mask(rgba, width, height, bx0, by0, mw, mh, &mask, color);
        return;
    }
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
    if w < 1.0 || h < 1.0 || color[3] == 0 {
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
    if color[3] < 255 {
        let bx0 = (x - radius - 1.5).floor().max(0.0) as u32;
        let by0 = (y - radius - 1.5).floor().max(0.0) as u32;
        let bx1 = (x + w + radius + 1.5).ceil().min(width as f32).max(0.0) as u32;
        let by1 = (y + h + radius + 1.5).ceil().min(height as f32).max(0.0) as u32;
        if bx1 <= bx0 || by1 <= by0 {
            return;
        }
        let mw = bx1 - bx0;
        let mh = by1 - by0;
        let mut mask = vec![0u8; mw as usize * mh as usize];
        let mut dist = 0.0f32;
        let mut prev = (cx + rx, cy);
        for i in 0..=steps {
            let t = i as f32 / steps as f32 * std::f32::consts::TAU;
            let cur = (cx + rx * t.cos(), cy + ry * t.sin());
            if i > 0 {
                dist += (cur.0 - prev.0).hypot(cur.1 - prev.1);
            }
            if (dist % period) <= dash {
                stamp_disk_mask(
                    &mut mask,
                    mw,
                    mh,
                    cur.0 - bx0 as f32,
                    cur.1 - by0 as f32,
                    radius,
                );
            }
            prev = cur;
        }
        blend_coverage_mask(rgba, width, height, bx0, by0, mw, mh, &mask, color);
        return;
    }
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
    if len < 0.5 || color[3] == 0 {
        return;
    }
    let dash = (thickness * 3.2).max(6.0);
    let gap = (thickness * 2.2).max(4.0);
    let ux = dx / len;
    let uy = dy / len;
    if color[3] < 255 {
        let radius = (thickness * 0.5).max(0.8);
        let bx0 = (x0.min(x1) - radius - 1.5).floor().max(0.0) as u32;
        let by0 = (y0.min(y1) - radius - 1.5).floor().max(0.0) as u32;
        let bx1 = (x0.max(x1) + radius + 1.5).ceil().min(width as f32).max(0.0) as u32;
        let by1 = (y0.max(y1) + radius + 1.5).ceil().min(height as f32).max(0.0) as u32;
        if bx1 <= bx0 || by1 <= by0 {
            return;
        }
        let mw = bx1 - bx0;
        let mh = by1 - by0;
        let mut mask = vec![0u8; mw as usize * mh as usize];
        let mut pos = 0.0f32;
        while pos < len {
            let end = (pos + dash).min(len);
            stamp_line_mask(
                &mut mask,
                mw,
                mh,
                x0 + ux * pos - bx0 as f32,
                y0 + uy * pos - by0 as f32,
                x0 + ux * end - bx0 as f32,
                y0 + uy * end - by0 as f32,
                radius,
            );
            pos += dash + gap;
        }
        blend_coverage_mask(rgba, width, height, bx0, by0, mw, mh, &mask, color);
        return;
    }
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

type Triangle2D = ((f32, f32), (f32, f32), (f32, f32));

fn arrow_head_vertices(
    tip_x: f32,
    tip_y: f32,
    ux: f32,
    uy: f32,
    head: f32,
) -> Triangle2D {
    let back_x = tip_x - ux * head;
    let back_y = tip_y - uy * head;
    let px = -uy;
    let py = ux;
    let spread = head * 0.42;
    (
        (tip_x, tip_y),
        (back_x + px * spread, back_y + py * spread),
        (back_x - px * spread, back_y - py * spread),
    )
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
    let (a, b, c) = arrow_head_vertices(tip_x, tip_y, ux, uy, head);
    fill_triangle(rgba, width, height, a, b, c, color);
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
    if chord_len < 2.0 || color[3] == 0 {
        return;
    }
    let head = resolve_arrow_head(thickness);
    if color[3] < 255 {
        draw_arrow_translucent(
            rgba,
            width,
            height,
            from,
            to,
            thickness,
            head,
            color,
            bidirectional,
            curve_offset,
        );
        return;
    }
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

/// 半透明箭头（直线/曲线、单向/双向）：将杆身折线与全部箭头三角写入同一覆盖掩码，
/// 再按原始 Alpha 单次混合，确保杆身与箭头透明度完全一致且接缝无叠暗。
#[allow(clippy::too_many_arguments)]
fn draw_arrow_translucent(
    rgba: &mut [u8],
    width: u32,
    height: u32,
    from: Point,
    to: Point,
    thickness: f32,
    head: f32,
    color: [u8; 4],
    bidirectional: bool,
    curve_offset: Option<(f64, f64)>,
) {
    let x0 = from.x as f32;
    let y0 = from.y as f32;
    let x1 = to.x as f32;
    let y1 = to.y as f32;
    let radius = (thickness * 0.5).max(0.8);
    let trim = (head - thickness * 0.5).max(0.0);
    let start_trim = if bidirectional { trim } else { 0.0 };

    let mut shaft_points: Vec<(f32, f32)> = Vec::new();
    let mut heads: Vec<Triangle2D> = Vec::with_capacity(2);

    if let Some(ctrl) = super::arrow_control_point(from, to, curve_offset) {
        let samples = super::sample_arrow_points(from, to, curve_offset, 32);
        let trimmed = trim_polyline(&samples, start_trim, trim);
        if trimmed.len() >= 2 {
            shaft_points.extend(trimmed.into_iter().map(|p| (p.x as f32, p.y as f32)));
        }
        let (ex, ey) = ((to.x - ctrl.x) as f32, (to.y - ctrl.y) as f32);
        let elen = ex.hypot(ey).max(1e-4);
        heads.push(arrow_head_vertices(x1, y1, ex / elen, ey / elen, head));
        if bidirectional {
            let (sx, sy) = ((from.x - ctrl.x) as f32, (from.y - ctrl.y) as f32);
            let slen = sx.hypot(sy).max(1e-4);
            heads.push(arrow_head_vertices(x0, y0, sx / slen, sy / slen, head));
        }
    } else {
        let chord_len = (x1 - x0).hypot(y1 - y0).max(1e-4);
        let ux = (x1 - x0) / chord_len;
        let uy = (y1 - y0) / chord_len;
        if chord_len > start_trim + trim {
            shaft_points.push((x0 + ux * start_trim, y0 + uy * start_trim));
            shaft_points.push((x1 - ux * trim, y1 - uy * trim));
        }
        heads.push(arrow_head_vertices(x1, y1, ux, uy, head));
        if bidirectional {
            heads.push(arrow_head_vertices(x0, y0, -ux, -uy, head));
        }
    }

    let (mut min_x, mut min_y, mut max_x, mut max_y) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
    let mut include = |px: f32, py: f32, pad: f32| {
        min_x = min_x.min(px - pad);
        min_y = min_y.min(py - pad);
        max_x = max_x.max(px + pad);
        max_y = max_y.max(py + pad);
    };
    for &(px, py) in &shaft_points {
        include(px, py, radius + 1.5);
    }
    for &(a, b, c) in &heads {
        include(a.0, a.1, 1.5);
        include(b.0, b.1, 1.5);
        include(c.0, c.1, 1.5);
    }
    if min_x > max_x || min_y > max_y {
        return;
    }
    let bx0 = min_x.floor().max(0.0) as u32;
    let by0 = min_y.floor().max(0.0) as u32;
    let bx1 = max_x.ceil().min(width as f32).max(0.0) as u32;
    let by1 = max_y.ceil().min(height as f32).max(0.0) as u32;
    if bx1 <= bx0 || by1 <= by0 {
        return;
    }
    let mw = bx1 - bx0;
    let mh = by1 - by0;
    let mut mask = vec![0u8; mw as usize * mh as usize];
    for pair in shaft_points.windows(2) {
        stamp_line_mask(
            &mut mask,
            mw,
            mh,
            pair[0].0 - bx0 as f32,
            pair[0].1 - by0 as f32,
            pair[1].0 - bx0 as f32,
            pair[1].1 - by0 as f32,
            radius,
        );
    }
    for &(a, b, c) in &heads {
        stamp_triangle_mask(
            &mut mask,
            mw,
            mh,
            (a.0 - bx0 as f32, a.1 - by0 as f32),
            (b.0 - bx0 as f32, b.1 - by0 as f32),
            (c.0 - bx0 as f32, c.1 - by0 as f32),
        );
    }
    blend_coverage_mask(rgba, width, height, bx0, by0, mw, mh, &mask, color);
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

pub fn measure_text_bounds(text: &str, size: f32) -> (f32, f32) {
    let lines: Vec<&str> = text.split('\n').collect();
    let line_count = lines.len().max(1);
    let Some(primary) = ui_font() else {
        let max_chars = lines.iter().map(|l| l.chars().count()).max().unwrap_or(1) as f32;
        return ((max_chars * size * 0.65).max(size * 0.6), line_count as f32 * size * LINE_HEIGHT);
    };
    let fallback = fallback_latin_font();
    let prefer_latin = cropmark_core::fonts::system_cjk_font().is_none();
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
fn draw_text_outline(
    rgba: &mut [u8],
    width: u32,
    height: u32,
    x: f32,
    y: f32,
    text: &str,
    size: f32,
    stroke_radius: f32,
    color: [u8; 4],
) -> Result<(), CaptureError> {
    let Some(primary) = ui_font() else {
        return Err(CaptureError::api("error.capture.text_font_missing"));
    };
    let fallback = fallback_latin_font();
    let prefer_latin = cropmark_core::fonts::system_cjk_font().is_none();
    let (tw, th) = measure_text_bounds(text, size);
    let pad = stroke_radius.ceil() + 4.0;
    let bx0 = (x - pad).floor().max(0.0) as i32;
    let by0 = (y - pad).floor().max(0.0) as i32;
    let bx1 = (x + tw + pad).ceil().min(width as f32) as i32;
    let by1 = (y + th + pad).ceil().min(height as f32) as i32;
    if bx1 <= bx0 || by1 <= by0 {
        return Ok(());
    }
    let mw = (bx1 - bx0) as usize;
    let mh = (by1 - by0) as usize;
    let mut mask = vec![0u8; mw * mh];

    let mut offsets: Vec<(f32, f32)> = Vec::with_capacity(16);
    let dirs = 12usize;
    for i in 0..dirs {
        let angle = (i as f32 / dirs as f32) * std::f32::consts::TAU;
        offsets.push((stroke_radius * angle.cos(), stroke_radius * angle.sin()));
    }
    if stroke_radius > 1.8 {
        let inner = stroke_radius * 0.5;
        for i in 0..6usize {
            let angle = (i as f32 / 6.0) * std::f32::consts::TAU;
            offsets.push((inner * angle.cos(), inner * angle.sin()));
        }
    }

    let scale = PxScale::from(size);
    let primary_scaled = primary.as_scaled(scale);
    let fallback_scaled = fallback.as_ref().map(|font| font.as_scaled(scale));
    for (ox, oy) in offsets {
        let mut caret_x = x + ox;
        let mut caret_y = y + oy + primary_scaled.ascent();
        let mut prev: Option<(bool, GlyphId)> = None;
        for ch in text.chars() {
            if ch == '\r' {
                continue;
            }
            if ch == '\n' {
                caret_x = x + ox;
                caret_y += size * LINE_HEIGHT;
                prev = None;
                continue;
            }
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
            let glyph = glyph_id.with_scale_and_position(scale, ab_glyph::point(caret_x, caret_y));
            if let Some(outlined) = active_font.outline_glyph(glyph) {
                let bounds = outlined.px_bounds();
                outlined.draw(|px, py, cover| {
                    let gx = bounds.min.x as i32 + px as i32;
                    let gy = bounds.min.y as i32 + py as i32;
                    if gx >= bx0 && gx < bx1 && gy >= by0 && gy < by1 {
                        let idx = (gy - by0) as usize * mw + (gx - bx0) as usize;
                        let val = (cover.clamp(0.0, 1.0) * 255.0).round() as u8;
                        if val > mask[idx] {
                            mask[idx] = val;
                        }
                    }
                });
            }
            caret_x += active_scaled.h_advance(glyph_id);
            prev = Some((use_fb, glyph_id));
        }
    }

    for my in 0..mh {
        for mx in 0..mw {
            let cover = f32::from(mask[my * mw + mx]) / 255.0;
            if cover > 0.0 {
                blend_pixel(
                    rgba,
                    width,
                    height,
                    bx0 + mx as i32,
                    by0 + my as i32,
                    color,
                    cover,
                );
            }
        }
    }
    Ok(())
}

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
    clip: Option<(f32, f32, f32, f32)>,
) -> Result<(), CaptureError> {
    let Some(font) = ui_font() else {
        return Err(CaptureError::api("error.capture.text_font_missing"));
    };
    let prefer_latin = cropmark_core::fonts::system_cjk_font().is_none();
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
pub fn draw_text_alpha(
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
    let prefer_latin = cropmark_core::fonts::system_cjk_font().is_none();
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
pub struct UiFont(Arc<cropmark_core::fonts::SharedFontVec>);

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

pub fn ui_font() -> Option<UiFont> {
    ui_font_with_fallback(cropmark_core::fonts::system_cjk_font())
}

pub fn fallback_latin_font() -> Option<UiFont> {
    cropmark_core::fonts::bundled_latin_font().map(UiFont)
}

fn ui_font_with_fallback(system: Option<Arc<cropmark_core::fonts::SharedFontVec>>) -> Option<UiFont> {
    system
        .or_else(cropmark_core::fonts::bundled_cjk_font)
        .map(UiFont)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::annotate::Point;

    fn solid_frame(width: u32, height: u32, rgba: [u8; 4]) -> Frame {
        let mut buf = Vec::with_capacity((width * height * 4) as usize);
        for _ in 0..(width * height) {
            buf.extend_from_slice(&rgba);
        }
        Frame { width, height, rgba: buf, scale: 1.0 }
    }

    #[test]
    fn annotate_rasterize_shapes_lines_arrows_and_freehand() {
        let base = solid_frame(96, 96, [255, 255, 255, 255]);
        let ops = vec![
            Annotation::Arrow {
                from: Point { x: 8.0, y: 12.0 },
                to: Point { x: 48.0, y: 12.0 },
                color: "#e11d48".into(),
                stroke_width: Some(3.0),
                bidirectional: true,
                curve_offset: Some((0.0, -8.0)),
            },
            Annotation::Rect {
                x: 8.0, y: 24.0, width: 24.0, height: 18.0,
                color: "#2563eb".into(), stroke_width: Some(2.0), filled: true, dashed: false,
                corner_radius: 0.0,
            },
            Annotation::Ellipse {
                x: 44.0, y: 24.0, width: 24.0, height: 18.0,
                color: "#10b981".into(), stroke_width: Some(2.0), filled: false, dashed: true,
            },
            Annotation::Highlighter {
                points: vec![Point { x: 8.0, y: 56.0 }, Point { x: 64.0, y: 56.0 }],
                color: "#f59e0b".into(), stroke_width: Some(8.0),
            },
            Annotation::Pen {
                points: vec![Point { x: 8.0, y: 72.0 }, Point { x: 40.0, y: 80.0 }],
                color: "#111827".into(), stroke_width: Some(2.0),
            },
            Annotation::Number { x: 76.0, y: 76.0, value: 1, size: 18.0, color: "#e11d48".into() },
            Annotation::Ruler { x1: 8.0, y1: 88.0, x2: 60.0, y2: 88.0, color: "#7c3aed".into(), scale_factor: 1.0 },
        ];
        let out = rasterize(&base, &ops).expect("rasterize");
        assert_ne!(out.rgba, base.rgba);
        // Filled blue rect center pixel
        let blue_px = ((32 * 96 + 20) * 4) as usize;
        assert!(out.rgba[blue_px + 2] > out.rgba[blue_px]);
        // Highlighter blends partially over white rather than opaque overwrite
        let hl_px = ((56 * 96 + 32) * 4) as usize;
        assert!(out.rgba[hl_px + 2] > 100 && out.rgba[hl_px + 2] < 255);
    }

    #[test]
    fn annotate_rasterize_text_magnifier_spotlight_and_erase() {
        let mut base = solid_frame(80, 80, [240, 240, 240, 255]);
        for y in 10..30u32 {
            for x in 10..30u32 {
                let i = ((y * 80 + x) * 4) as usize;
                base.rgba[i..i + 4].copy_from_slice(&[220, 20, 40, 255]);
            }
        }
        assert_eq!(parse_hex_color("#e11d48"), Some([0xe1, 0x1d, 0x48, 255]));
        assert_eq!(parse_hex_color("invalid"), None);

        let spot = rasterize(&base, &[Annotation::Spotlight {
            x: 10.0, y: 10.0, width: 20.0, height: 20.0, dim: 0.5,
        }]).expect("spotlight");
        assert!(spot.rgba[0] < 160, "outside spotlight must dim");
        assert_eq!(spot.rgba[((15 * 80 + 15) * 4) as usize], 220, "inside spotlight preserved");

        let erased = rasterize(&base, &[Annotation::Erase {
            x: 10.0, y: 10.0, width: 20.0, height: 20.0, color: None,
        }]).expect("erase");
        let erased_center = ((20 * 80 + 20) * 4) as usize;
        assert!(erased.rgba[erased_center + 1] > 200, "erase samples surrounding ring");

        let text_and_mag = rasterize_lenient(&base, &[
            Annotation::Text {
                x: 8.0, y: 42.0, text: "测试Hi".into(), size: 18.0,
                color: "#111827".into(), background: true, stroke: false, shadow: false,
            },
            Annotation::Magnifier {
                x: 44.0, y: 44.0, width: 24.0, height: 24.0, zoom: 2.0, color: "#2563eb".into(),
            },
            Annotation::Text {
                x: 0.0, y: 0.0, text: "   ".into(), size: 16.0,
                color: "#111827".into(), background: false, stroke: false, shadow: false,
            },
        ]);
        assert_ne!(text_and_mag.rgba, base.rgba);
    }

    #[test]
    fn multi_spotlight_union_preserves_both_highlights_without_double_dimming() {
        let base = solid_frame(80, 80, [200, 200, 200, 255]);
        let spots = vec![
            Annotation::Spotlight {
                x: 8.0,
                y: 8.0,
                width: 20.0,
                height: 20.0,
                dim: 0.5,
            },
            Annotation::Spotlight {
                x: 50.0,
                y: 50.0,
                width: 20.0,
                height: 20.0,
                dim: 0.5,
            },
        ];
        for out in [
            rasterize(&base, &spots).expect("rasterize union spotlights"),
            rasterize_lenient(&base, &spots),
        ] {
            // Inside spotlight 1: untouched (200)
            let p1 = ((15 * 80 + 15) * 4) as usize;
            assert_eq!(out.rgba[p1], 200, "spotlight 1 must stay full brightness");
            // Inside spotlight 2: untouched (200)
            let p2 = ((58 * 80 + 58) * 4) as usize;
            assert_eq!(out.rgba[p2], 200, "spotlight 2 must stay full brightness");
            // Outside both spotlights: dimmed ONCE (200 * 0.5 = 100), NOT double-dimmed (50)
            let outside = ((40 * 80 + 40) * 4) as usize;
            assert!(
                (out.rgba[outside] as i32 - 100).abs() <= 2,
                "outside pixel expected ~100, got {}",
                out.rgba[outside]
            );
        }
    }

    #[test]
    fn rounded_rect_text_effects_brushes_and_alpha_colors() {
        // 1. Rounded rect leaves corner untouched and blends #rrggbbaa semi-transparently
        let base = solid_frame(64, 64, [255, 255, 255, 255]);
        let rounded = rasterize(
            &base,
            &[Annotation::Rect {
                x: 8.0,
                y: 8.0,
                width: 40.0,
                height: 40.0,
                color: "#2563eb80".into(),
                stroke_width: Some(2.0),
                filled: true,
                dashed: false,
                corner_radius: 14.0,
            }],
        )
        .expect("rounded rect");
        // Corner pixel (8, 8) is outside the rounded corner radius
        let corner = ((8 * 64 + 8) * 4) as usize;
        assert_eq!(&rounded.rgba[corner..corner + 3], &[255, 255, 255]);
        // Center pixel (28, 28) is semi-transparently blended (~50% between white and blue)
        let center = ((28 * 64 + 28) * 4) as usize;
        assert!(rounded.rgba[center] > 100 && rounded.rgba[center] < 200);
        assert!(rounded.rgba[center + 2] > 220);

        // 2. Diagonal MosaicBrush & BlurBrush mask only along the path
        let mut checker = solid_frame(64, 64, [0, 0, 0, 255]);
        for y in 0..64u32 {
            for x in 0..64u32 {
                let i = ((y * 64 + x) * 4) as usize;
                let v = if (x + y) % 2 == 0 { 240 } else { 20 };
                checker.rgba[i..i + 4].copy_from_slice(&[v, 100, 255 - v, 255]);
            }
        }
        let mosaic_out = rasterize(
            &checker,
            &[Annotation::MosaicBrush {
                points: vec![Point { x: 8.0, y: 8.0 }, Point { x: 56.0, y: 56.0 }],
                radius: 6.0,
                block: 6,
            }],
        )
        .expect("mosaic brush");
        // Off-diagonal corner inside bounding box (54, 10) untouched
        let off_diag = ((10 * 64 + 54) * 4) as usize;
        assert_eq!(&mosaic_out.rgba[off_diag..off_diag + 4], &checker.rgba[off_diag..off_diag + 4]);
        // Diagonal center (32, 32) modified
        let diag_mid = ((32 * 64 + 32) * 4) as usize;
        assert_ne!(&mosaic_out.rgba[diag_mid..diag_mid + 4], &checker.rgba[diag_mid..diag_mid + 4]);

        let blur_out = rasterize(
            &checker,
            &[Annotation::BlurBrush {
                points: vec![Point { x: 8.0, y: 8.0 }, Point { x: 56.0, y: 56.0 }],
                radius: 6.0,
                sigma: 6.0,
            }],
        )
        .expect("blur brush");
        assert_eq!(&blur_out.rgba[off_diag..off_diag + 4], &checker.rgba[off_diag..off_diag + 4]);
        assert!(
            blur_out.rgba[diag_mid] > 60 && blur_out.rgba[diag_mid] < 200,
            "blur center expected softened, got {}",
            blur_out.rgba[diag_mid]
        );

        // 3. Text stroke & shadow
        if ui_font().is_some() {
            let plain = rasterize(
                &base,
                &[Annotation::Text {
                    x: 10.0,
                    y: 20.0,
                    text: "AB".into(),
                    size: 20.0,
                    color: "#2563eb".into(),
                    background: false,
                    stroke: false,
                    shadow: false,
                }],
            )
            .expect("plain text");
            let styled = rasterize(
                &base,
                &[Annotation::Text {
                    x: 10.0,
                    y: 20.0,
                    text: "AB".into(),
                    size: 20.0,
                    color: "#2563eb".into(),
                    background: false,
                    stroke: true,
                    shadow: true,
                }],
            )
            .expect("styled text");
            assert_ne!(plain.rgba, styled.rgba);
        }
    }

    #[test]
    fn translucent_stroked_ellipse_dashed_line_and_arrow_blend_uniformly_without_alpha_buildup() {
        // #2563eb80 over pure white [255, 255, 255]:
        // Expected single-pass R = round(255 * (1 - 128/255) + 37 * (128/255)) = 146.
        // Without coverage-mask deduplication, repeated stamp_disk drives R down to ~37.
        let base = solid_frame(120, 120, [255, 255, 255, 255]);
        let expected_r = 146i32;

        // 1. Solid stroked Ellipse
        let ellipse = rasterize(
            &base,
            &[Annotation::Ellipse {
                x: 20.0,
                y: 20.0,
                width: 80.0,
                height: 60.0,
                color: "#2563eb80".into(),
                stroke_width: Some(6.0),
                filled: false,
                dashed: false,
            }],
        )
        .expect("translucent solid ellipse");
        // Top midpoint of ellipse at (60, 20)
        let top_px = ((20 * 120 + 60) * 4) as usize;
        assert!(
            (i32::from(ellipse.rgba[top_px]) - expected_r).abs() <= 2,
            "solid ellipse R expected ~{expected_r}, got {}",
            ellipse.rgba[top_px]
        );

        // 2. Dashed stroked Ellipse
        let dashed_ellipse = rasterize(
            &base,
            &[Annotation::Ellipse {
                x: 20.0,
                y: 20.0,
                width: 80.0,
                height: 60.0,
                color: "#2563eb80".into(),
                stroke_width: Some(6.0),
                filled: false,
                dashed: true,
            }],
        )
        .expect("translucent dashed ellipse");
        // Rightmost start of ellipse at (100, 50) lies on the first dash (dist = 0)
        let right_px = ((50 * 120 + 100) * 4) as usize;
        assert!(
            (i32::from(dashed_ellipse.rgba[right_px]) - expected_r).abs() <= 2,
            "dashed ellipse R expected ~{expected_r}, got {}",
            dashed_ellipse.rgba[right_px]
        );

        // 3. Dashed Line
        let dashed_line = rasterize(
            &base,
            &[Annotation::Line {
                from: Point { x: 10.0, y: 60.0 },
                to: Point { x: 110.0, y: 60.0 },
                color: "#2563eb80".into(),
                stroke_width: Some(6.0),
                dashed: true,
            }],
        )
        .expect("translucent dashed line");
        let line_px = ((60 * 120 + 16) * 4) as usize;
        assert!(
            (i32::from(dashed_line.rgba[line_px]) - expected_r).abs() <= 2,
            "dashed line R expected ~{expected_r}, got {}",
            dashed_line.rgba[line_px]
        );

        // 4. Straight Arrow: shaft and arrowhead must have identical single-pass alpha
        let arrow = rasterize(
            &base,
            &[Annotation::Arrow {
                from: Point { x: 10.0, y: 60.0 },
                to: Point { x: 100.0, y: 60.0 },
                color: "#2563eb80".into(),
                stroke_width: Some(6.0),
                bidirectional: false,
                curve_offset: None,
            }],
        )
        .expect("translucent straight arrow");
        let shaft_px = ((60 * 120 + 40) * 4) as usize;
        let head_px = ((60 * 120 + 90) * 4) as usize;
        assert!(
            (i32::from(arrow.rgba[shaft_px]) - expected_r).abs() <= 2,
            "arrow shaft R expected ~{expected_r}, got {}",
            arrow.rgba[shaft_px]
        );
        assert_eq!(
            arrow.rgba[shaft_px..shaft_px + 4],
            arrow.rgba[head_px..head_px + 4],
            "arrow shaft and arrowhead must blend with identical alpha"
        );

        // 5. Curved bidirectional Arrow: minimum red channel across entire canvas must stay >= expected_r - 2
        let curved = rasterize(
            &base,
            &[Annotation::Arrow {
                from: Point { x: 15.0, y: 80.0 },
                to: Point { x: 105.0, y: 80.0 },
                color: "#2563eb80".into(),
                stroke_width: Some(6.0),
                bidirectional: true,
                curve_offset: Some((0.0, -30.0)),
            }],
        )
        .expect("translucent curved arrow");
        let min_r = curved
            .rgba
            .chunks_exact(4)
            .map(|px| i32::from(px[0]))
            .min()
            .unwrap();
        assert!(
            (min_r - expected_r).abs() <= 2,
            "curved arrow darkest R expected ~{expected_r} (no alpha buildup), got {min_r}"
        );
    }
}
