//! 标注实时绘制与工具条（R4）。
//!
//! 画布用 egui `Painter` 即时呈现图元，坐标从帧物理像素映射到屏幕；导出仍
//! 走 `crate::annotate::rasterize`，所以画布只负责“所见”，一致性由同一份
//! 图元列表保证。马赛克/模糊/聚光灯/放大镜/擦除在画布上是近似呈现（导出
//! 才做真实像素运算），贴纸在画布上用字形占位。

use egui::{
    Align2, Color32, CornerRadius, FontId, Painter, Pos2, Rect, Response, RichText, Sense, Stroke,
    StrokeKind, Ui, Vec2,
};

use crate::annotate::Annotation;
use crate::ui::design;
use crate::ui::theme::Palette;

use super::editor::{
    bounds_of, handle_points, AnnotationEditor, ResizeHandle, ZOrderOp, STICKER_SIZES,
};
use super::registry::{self, ToolId, ToolMode};

/// 帧坐标 → 屏幕坐标。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FrameView {
    pub origin: Pos2,
    pub scale: f32,
}

impl FrameView {
    pub fn to_screen(&self, x: f64, y: f64) -> Pos2 {
        Pos2::new(
            self.origin.x + x as f32 * self.scale,
            self.origin.y + y as f32 * self.scale,
        )
    }

    pub fn to_frame(&self, pos: Pos2) -> (f64, f64) {
        let scale = f64::from(self.scale.max(f32::EPSILON));
        (
            f64::from(pos.x - self.origin.x) / scale,
            f64::from(pos.y - self.origin.y) / scale,
        )
    }

    pub fn rect(&self, x: f64, y: f64, width: f64, height: f64) -> Rect {
        Rect::from_min_max(self.to_screen(x, y), self.to_screen(x + width, y + height))
    }
}

pub fn color(hex: &str) -> Color32 {
    match crate::annotate::parse_hex_color(hex) {
        Some([r, g, b, a]) => Color32::from_rgba_unmultiplied(r, g, b, a),
        None => Color32::from_rgb(0xe1, 0x1d, 0x48),
    }
}

fn faint(color: Color32, alpha: u8) -> Color32 {
    crate::ui::color_picker::multiply_alpha(color, alpha)
}

fn stroke_width(value: Option<f64>, frame_scale: f32, view_scale: f32) -> f32 {
    let phys = crate::annotate::raster::resolve_stroke(f64::from(frame_scale.max(1.0)), value);
    (phys * view_scale).max(1.0)
}

/// 画一份图元列表（含进行中的草稿与选中框）。
pub fn paint_annotations(
    painter: &Painter,
    view: FrameView,
    ops: &[Annotation],
    draft: Option<&Annotation>,
    selection: Option<(usize, Color32)>,
    scale: f32,
) {
    paint_annotations_with_options(
        painter,
        view,
        ops,
        draft,
        selection,
        scale,
        1.0,
        (0, false),
    );
}

/// 计算矩形补集 `clip \ (⋃ spotlights)` 的不重叠水平条带矩形列表（R3/ADR-3），
/// 保证多个聚光灯区域内部均保持原始亮度、互不压暗，且外部区域仅压暗一次。
fn spotlight_dim_rects(clip: Rect, spotlights: &[Rect]) -> Vec<Rect> {
    if !clip.is_positive() {
        return Vec::new();
    }
    let clamped: Vec<Rect> = spotlights
        .iter()
        .map(|r| r.intersect(clip))
        .filter(|r| r.is_positive())
        .collect();
    if clamped.is_empty() {
        return vec![clip];
    }
    let mut xs = Vec::with_capacity(clamped.len() * 2 + 2);
    let mut ys = Vec::with_capacity(clamped.len() * 2 + 2);
    xs.push(clip.left());
    xs.push(clip.right());
    ys.push(clip.top());
    ys.push(clip.bottom());
    for r in &clamped {
        xs.push(r.left());
        xs.push(r.right());
        ys.push(r.top());
        ys.push(r.bottom());
    }
    xs.sort_by(|a, b| a.total_cmp(b));
    ys.sort_by(|a, b| a.total_cmp(b));
    xs.dedup_by(|a, b| (*a - *b).abs() < 0.25);
    ys.dedup_by(|a, b| (*a - *b).abs() < 0.25);

    let mut out = Vec::new();
    for y_pair in ys.windows(2) {
        let (y0, y1) = (y_pair[0], y_pair[1]);
        if y1 - y0 < 0.25 {
            continue;
        }
        let cy = (y0 + y1) * 0.5;
        let mut run_start: Option<f32> = None;
        let mut run_end: f32 = 0.0;
        for x_pair in xs.windows(2) {
            let (x0, x1) = (x_pair[0], x_pair[1]);
            if x1 - x0 < 0.25 {
                continue;
            }
            let cx = (x0 + x1) * 0.5;
            let covered = clamped
                .iter()
                .any(|r| cx >= r.left() && cx <= r.right() && cy >= r.top() && cy <= r.bottom());
            if !covered {
                if run_start.is_none() {
                    run_start = Some(x0);
                }
                run_end = x1;
            } else if let Some(start) = run_start.take() {
                out.push(Rect::from_min_max(Pos2::new(start, y0), Pos2::new(run_end, y1)));
            }
        }
        if let Some(start) = run_start {
            out.push(Rect::from_min_max(Pos2::new(start, y0), Pos2::new(run_end, y1)));
        }
    }
    out
}

fn paint_spotlights_union(painter: &Painter, spotlights: &[Rect], max_dim: f64) {
    if spotlights.is_empty() || max_dim <= 0.0 {
        return;
    }
    let clip = painter.clip_rect();
    let dim_alpha = (max_dim.clamp(0.0, 1.0) * 255.0).round() as u8;
    let dim = Color32::from_rgba_unmultiplied(2, 6, 23, dim_alpha);
    for rect in spotlight_dim_rects(clip, spotlights) {
        painter.rect_filled(rect, 0.0, dim);
    }
    let border = Stroke::new(1.5, Color32::from_rgba_unmultiplied(255, 255, 255, 130));
    for &focus in spotlights {
        painter.rect_stroke(focus, 0.0, border, StrokeKind::Inside);
    }
}

/// 分层绘制图元列表：`baked = (baked_prefix, skip_draft_pixel_fill)` 指定
/// `ops[..baked_prefix]` 已按原始 Z-order 由 `annotate::raster` 烘焙进底图纹理，
/// 此处仅绘制其后的非像素图元；当 `skip_draft_pixel_fill` 为真时像素类草稿仅绘制轻量边框参考线，
/// 选中框与手柄始终基于完整 `ops` 叠在最上层。`frame_scale` 与导出 `resolve_stroke` 对齐。
#[allow(clippy::too_many_arguments)]
pub fn paint_annotations_with_options(
    painter: &Painter,
    view: FrameView,
    ops: &[Annotation],
    draft: Option<&Annotation>,
    selection: Option<(usize, Color32)>,
    scale: f32,
    frame_scale: f32,
    baked: (usize, bool),
) {
    let (baked_prefix, skip_draft_pixel_fill) = baked;
    let start = baked_prefix.min(ops.len());

    // R3/ADR-3: 汇总未烘焙的全部聚光灯（含当前草稿），按并集一次性压暗外部区域。
    let mut spotlight_rects: Vec<Rect> = Vec::new();
    let mut max_spotlight_dim = 0.0f64;
    let mut has_committed_spotlight = false;
    for op in &ops[start..] {
        if let Annotation::Spotlight {
            x,
            y,
            width,
            height,
            dim,
        } = op
        {
            if op.is_exportable() {
                spotlight_rects.push(view.rect(*x, *y, *width, *height));
                max_spotlight_dim = max_spotlight_dim.max(*dim);
                has_committed_spotlight = true;
            }
        }
    }
    if !skip_draft_pixel_fill {
        if let Some(Annotation::Spotlight {
            x,
            y,
            width,
            height,
            dim,
        }) = draft
        {
            let factor = if has_committed_spotlight { 1.0 } else { 0.6 };
            spotlight_rects.push(view.rect(*x, *y, *width, *height));
            max_spotlight_dim = max_spotlight_dim.max(*dim * factor);
        }
    }
    let mut spotlights_painted = false;

    for op in &ops[start..] {
        if matches!(op, Annotation::Spotlight { .. }) {
            if !spotlights_painted && !spotlight_rects.is_empty() {
                paint_spotlights_union(painter, &spotlight_rects, max_spotlight_dim);
                spotlights_painted = true;
            }
            continue;
        }
        paint_annotation_ex(painter, view, op, scale, frame_scale, false, false);
    }
    if let Some(draft) = draft {
        if matches!(draft, Annotation::Spotlight { .. }) {
            if !skip_draft_pixel_fill && !spotlights_painted && !spotlight_rects.is_empty() {
                paint_spotlights_union(painter, &spotlight_rects, max_spotlight_dim);
            }
        } else {
            paint_annotation_ex(
                painter,
                view,
                draft,
                scale,
                frame_scale,
                true,
                skip_draft_pixel_fill,
            );
        }
    }
    if let Some((index, color)) = selection {
        if let Some(op) = ops.get(index) {
            paint_selection_box(painter, view, op, color);
        }
    }
}

/// 选中框：矢量端点、四边+四角缩放手柄、气泡尾尖与箭头弯曲控制点（与 `editor::handle_points` 坐标同源）。
fn paint_selection_box(painter: &Painter, view: FrameView, op: &Annotation, color: Color32) {
    let handles = handle_points(op);
    let stroke = Stroke::new(1.25, color);
    if matches!(
        op,
        Annotation::Arrow { .. } | Annotation::Line { .. } | Annotation::Ruler { .. }
    ) && handles.len() >= 2
    {
        let p0 = view.to_screen(handles[0].1 .0, handles[0].1 .1);
        let p1 = view.to_screen(handles[1].1 .0, handles[1].1 .1);
        painter.extend(egui::Shape::dashed_line(&[p0, p1], stroke, 5.0, 3.5));
        for (kind, (hx, hy)) in handles {
            let pos = view.to_screen(hx, hy);
            if kind == ResizeHandle::CurveControl {
                painter.circle(pos, 5.0, color, Stroke::new(1.5, Color32::WHITE));
            } else {
                painter.circle(pos, 4.5, Color32::WHITE, Stroke::new(1.5, color));
            }
        }
        return;
    }
    let rect = match op {
        Annotation::Bubble {
            x,
            y,
            width,
            height,
            tail,
            ..
        } => {
            let geom = crate::annotate::bubble_geometry(*x, *y, *width, *height, *tail);
            view.rect(geom.x, geom.y, geom.width, geom.height)
        }
        _ => {
            let Some((x, y, width, height)) = bounds_of(op) else {
                return;
            };
            if handles.is_empty() {
                view.rect(x, y, width, height).expand(4.0)
            } else {
                view.rect(x, y, width, height)
            }
        }
    };
    let edges = [
        (rect.left_top(), rect.right_top()),
        (rect.right_top(), rect.right_bottom()),
        (rect.right_bottom(), rect.left_bottom()),
        (rect.left_bottom(), rect.left_top()),
    ];
    for (from, to) in edges {
        painter.extend(egui::Shape::dashed_line(&[from, to], stroke, 5.0, 3.5));
    }
    for (kind, (hx, hy)) in handles {
        let pos = view.to_screen(hx, hy);
        if kind == ResizeHandle::Tail {
            painter.circle(pos, 5.0, color, Stroke::new(1.5, Color32::WHITE));
        } else {
            painter.circle(pos, 4.5, Color32::WHITE, Stroke::new(1.5, color));
        }
    }
}

fn sticker_texture(ctx: &egui::Context, id: &str) -> Option<egui::TextureHandle> {
    let cache_id = egui::Id::unique(("cropmark-sticker-tex", id));
    if let Some(handle) = ctx.data(|data| data.get_temp::<egui::TextureHandle>(cache_id)) {
        return Some(handle);
    }
    let img = crate::annotate::stickers::image(id)?;
    let color_image = egui::ColorImage::from_rgba_unmultiplied(
        [img.width() as usize, img.height() as usize],
        img.as_raw(),
    );
    let handle = ctx.load_texture(
        format!("cropmark-sticker-{id}"),
        color_image,
        egui::TextureOptions::LINEAR,
    );
    ctx.data_mut(|data| data.insert_temp(cache_id, handle.clone()));
    Some(handle)
}

/// 单个图元的屏幕呈现。`preview` 为进行中草稿（略透明）。
#[allow(dead_code)]
pub fn paint_annotation(
    painter: &Painter,
    view: FrameView,
    op: &Annotation,
    scale: f32,
    preview: bool,
) {
    paint_annotation_ex(painter, view, op, scale, 1.0, preview, false);
}

fn paint_arrow_head(painter: &Painter, tip: Pos2, direction: Vec2, head: f32, color: Color32) {
    let normal = Vec2::new(-direction.y, direction.x);
    let base = tip - direction * head;
    let spread = head * 0.42;
    painter.add(egui::Shape::convex_polygon(
        vec![tip, base + normal * spread, base - normal * spread],
        color,
        Stroke::NONE,
    ));
}

fn trim_screen_polyline(points: &[Pos2], trim_start: f32, trim_end: f32) -> Vec<Pos2> {
    if points.len() < 2 {
        return Vec::new();
    }
    let mut cum = Vec::with_capacity(points.len());
    cum.push(0.0f32);
    for pair in points.windows(2) {
        cum.push(cum.last().copied().unwrap_or(0.0) + (pair[1] - pair[0]).length());
    }
    let total = *cum.last().unwrap_or(&0.0);
    let start_d = trim_start.max(0.0);
    let end_d = (total - trim_end.max(0.0)).max(0.0);
    if end_d <= start_d + 0.5 {
        return Vec::new();
    }
    let sample = |target: f32| -> Pos2 {
        for i in 0..points.len() - 1 {
            let d0 = cum[i];
            let d1 = cum[i + 1];
            if target <= d1 || i + 2 == points.len() {
                let seg = (d1 - d0).max(1e-4);
                let t = ((target - d0) / seg).clamp(0.0, 1.0);
                return points[i] + (points[i + 1] - points[i]) * t;
            }
        }
        *points.last().unwrap()
    };
    let mut out = vec![sample(start_d)];
    for (i, pt) in points.iter().enumerate() {
        if cum[i] > start_d && cum[i] < end_d {
            out.push(*pt);
        }
    }
    out.push(sample(end_d));
    out
}

fn paint_rounded_rect_stroke_with_gap(
    painter: &Painter,
    rect: Rect,
    radius: f32,
    stroke: Stroke,
    edge: crate::annotate::BubbleEdge,
    base_a: Pos2,
    base_b: Pos2,
) {
    let r = radius.min(rect.width() * 0.5).min(rect.height() * 0.5).max(0.0);
    let x0 = rect.left();
    let y0 = rect.top();
    let x1 = rect.right();
    let y1 = rect.bottom();

    let arc = |cx: f32, cy: f32, start: f32, end: f32| -> Vec<Pos2> {
        let steps = 8usize;
        (0..=steps)
            .map(|i| {
                let t = start + (end - start) * (i as f32 / steps as f32);
                Pos2::new(cx + r * t.cos(), cy + r * t.sin())
            })
            .collect()
    };

    for (cx, cy, s, e) in [
        (x0 + r, y0 + r, std::f32::consts::PI, std::f32::consts::PI * 1.5),
        (x1 - r, y0 + r, std::f32::consts::PI * 1.5, std::f32::consts::TAU),
        (x1 - r, y1 - r, 0.0, std::f32::consts::FRAC_PI_2),
        (x0 + r, y1 - r, std::f32::consts::FRAC_PI_2, std::f32::consts::PI),
    ] {
        painter.add(egui::Shape::line(arc(cx, cy, s, e), stroke));
    }

    if edge == crate::annotate::BubbleEdge::Top {
        let ga = base_a.x.min(base_b.x).clamp(x0 + r, x1 - r);
        let gb = base_a.x.max(base_b.x).clamp(ga, x1 - r);
        if ga > x0 + r {
            painter.line_segment([Pos2::new(x0 + r, y0), Pos2::new(ga, y0)], stroke);
        }
        if x1 - r > gb {
            painter.line_segment([Pos2::new(gb, y0), Pos2::new(x1 - r, y0)], stroke);
        }
    } else {
        painter.line_segment([Pos2::new(x0 + r, y0), Pos2::new(x1 - r, y0)], stroke);
    }
    if edge == crate::annotate::BubbleEdge::Right {
        let ga = base_a.y.min(base_b.y).clamp(y0 + r, y1 - r);
        let gb = base_a.y.max(base_b.y).clamp(ga, y1 - r);
        if ga > y0 + r {
            painter.line_segment([Pos2::new(x1, y0 + r), Pos2::new(x1, ga)], stroke);
        }
        if y1 - r > gb {
            painter.line_segment([Pos2::new(x1, gb), Pos2::new(x1, y1 - r)], stroke);
        }
    } else {
        painter.line_segment([Pos2::new(x1, y0 + r), Pos2::new(x1, y1 - r)], stroke);
    }
    if edge == crate::annotate::BubbleEdge::Bottom {
        let ga = base_a.x.min(base_b.x).clamp(x0 + r, x1 - r);
        let gb = base_a.x.max(base_b.x).clamp(ga, x1 - r);
        if ga > x0 + r {
            painter.line_segment([Pos2::new(x0 + r, y1), Pos2::new(ga, y1)], stroke);
        }
        if x1 - r > gb {
            painter.line_segment([Pos2::new(gb, y1), Pos2::new(x1 - r, y1)], stroke);
        }
    } else {
        painter.line_segment([Pos2::new(x0 + r, y1), Pos2::new(x1 - r, y1)], stroke);
    }
    if edge == crate::annotate::BubbleEdge::Left {
        let ga = base_a.y.min(base_b.y).clamp(y0 + r, y1 - r);
        let gb = base_a.y.max(base_b.y).clamp(ga, y1 - r);
        if ga > y0 + r {
            painter.line_segment([Pos2::new(x0, y0 + r), Pos2::new(x0, ga)], stroke);
        }
        if y1 - r > gb {
            painter.line_segment([Pos2::new(x0, gb), Pos2::new(x0, y1 - r)], stroke);
        }
    } else {
        painter.line_segment([Pos2::new(x0, y0 + r), Pos2::new(x0, y1 - r)], stroke);
    }
}

fn paint_annotation_ex(
    painter: &Painter,
    view: FrameView,
    op: &Annotation,
    scale: f32,
    frame_scale: f32,
    preview: bool,
    skip_pixel_ops: bool,
) {
    let alpha = if preview { 190 } else { 255 };
    match op {
        Annotation::Arrow {
            from,
            to,
            color: hex,
            stroke_width: width,
            bidirectional,
            curve_offset,
        } => {
            let from_screen = view.to_screen(from.x, from.y);
            let to_screen = view.to_screen(to.x, to.y);
            let tint = faint(color(hex), alpha);
            let phys = crate::annotate::raster::resolve_stroke(
                f64::from(frame_scale.max(1.0)),
                *width,
            );
            let sw = (phys * scale).max(1.0);
            let chord = to_screen - from_screen;
            let chord_len = chord.length();
            if chord_len < 1.5 {
                return;
            }
            let head = crate::annotate::raster::resolve_arrow_head(phys) * scale;
            let trim = (head - sw * 0.5).max(0.0);
            if let Some(ctrl) = crate::annotate::arrow_control_point(*from, *to, *curve_offset) {
                let ctrl_s = view.to_screen(ctrl.x, ctrl.y);
                let screen_pts: Vec<Pos2> =
                    crate::annotate::sample_arrow_points(*from, *to, *curve_offset, 32)
                        .into_iter()
                        .map(|pt| view.to_screen(pt.x, pt.y))
                        .collect();
                let trimmed = trim_screen_polyline(
                    &screen_pts,
                    if *bidirectional { trim } else { 0.0 },
                    trim,
                );
                if trimmed.len() >= 2 {
                    painter.add(egui::Shape::line(trimmed, Stroke::new(sw, tint)));
                }
                let end_dir = (to_screen - ctrl_s).normalized();
                if end_dir.length_sq() > 0.0 {
                    paint_arrow_head(painter, to_screen, end_dir, head, tint);
                }
                if *bidirectional {
                    let start_dir = (from_screen - ctrl_s).normalized();
                    if start_dir.length_sq() > 0.0 {
                        paint_arrow_head(painter, from_screen, start_dir, head, tint);
                    }
                }
                return;
            }
            let direction = chord / chord_len;
            let start_trim = if *bidirectional { trim } else { 0.0 };
            if chord_len > start_trim + trim {
                painter.line_segment(
                    [
                        from_screen + direction * start_trim,
                        to_screen - direction * trim,
                    ],
                    Stroke::new(sw, tint),
                );
            }
            paint_arrow_head(painter, to_screen, direction, head, tint);
            if *bidirectional {
                paint_arrow_head(painter, from_screen, -direction, head, tint);
            }
        }
        Annotation::Line {
            from,
            to,
            color: hex,
            stroke_width: width,
            dashed,
        } => {
            let p0 = view.to_screen(from.x, from.y);
            let p1 = view.to_screen(to.x, to.y);
            let sw = stroke_width(*width, frame_scale, scale);
            let stroke = Stroke::new(sw, faint(color(hex), alpha));
            if *dashed {
                painter.extend(egui::Shape::dashed_line(
                    &[p0, p1],
                    stroke,
                    (sw * 3.2).max(4.0),
                    (sw * 2.2).max(3.0),
                ));
            } else {
                painter.line_segment([p0, p1], stroke);
            }
        }
        Annotation::Rect {
            x,
            y,
            width,
            height,
            color: hex,
            stroke_width: sw,
            filled,
            dashed,
            corner_radius,
        } => {
            let rect = view.rect(*x, *y, *width, *height);
            let tint = faint(color(hex), alpha);
            let radius = ((*corner_radius as f32).max(0.0) * scale)
                .min(rect.width() * 0.5)
                .min(rect.height() * 0.5);
            if *filled {
                painter.rect_filled(rect, radius, tint);
            } else if *dashed {
                let w = stroke_width(*sw, frame_scale, scale);
                let stroke = Stroke::new(w, tint);
                let dash = (w * 3.2).max(4.0);
                let gap = (w * 2.2).max(3.0);
                if radius > 0.5 {
                    let perimeter = sample_rounded_rect_perimeter(rect, radius);
                    painter.extend(egui::Shape::dashed_line(&perimeter, stroke, dash, gap));
                } else {
                    for edge in [
                        [rect.left_top(), rect.right_top()],
                        [rect.right_top(), rect.right_bottom()],
                        [rect.right_bottom(), rect.left_bottom()],
                        [rect.left_bottom(), rect.left_top()],
                    ] {
                        painter.extend(egui::Shape::dashed_line(&edge, stroke, dash, gap));
                    }
                }
            } else {
                painter.rect_stroke(
                    rect,
                    radius,
                    Stroke::new(stroke_width(*sw, frame_scale, scale), tint),
                    StrokeKind::Middle,
                );
            }
        }
        Annotation::Ellipse {
            x,
            y,
            width,
            height,
            color: hex,
            stroke_width: sw,
            filled,
            dashed,
        } => {
            let samples = 48;
            let tint = faint(color(hex), alpha);
            if *filled {
                let points: Vec<Pos2> = (0..samples)
                    .map(|index| {
                        let angle = std::f64::consts::TAU * f64::from(index) / f64::from(samples);
                        view.to_screen(
                            x + width / 2.0 + width / 2.0 * angle.cos(),
                            y + height / 2.0 + height / 2.0 * angle.sin(),
                        )
                    })
                    .collect();
                painter.add(egui::Shape::convex_polygon(points, tint, Stroke::NONE));
            } else {
                let points: Vec<Pos2> = (0..=samples)
                    .map(|index| {
                        let angle = std::f64::consts::TAU * f64::from(index) / f64::from(samples);
                        view.to_screen(
                            x + width / 2.0 + width / 2.0 * angle.cos(),
                            y + height / 2.0 + height / 2.0 * angle.sin(),
                        )
                    })
                    .collect();
                let w = stroke_width(*sw, frame_scale, scale);
                let stroke = Stroke::new(w, tint);
                if *dashed {
                    painter.extend(egui::Shape::dashed_line(
                        &points,
                        stroke,
                        (w * 3.2).max(4.0),
                        (w * 2.2).max(3.0),
                    ));
                } else {
                    painter.add(egui::Shape::line(points, stroke));
                }
            }
        }
        Annotation::Mosaic {
            x,
            y,
            width,
            height,
            block,
        } => {
            let rect = view.rect(*x, *y, *width, *height);
            if skip_pixel_ops {
                if preview {
                    painter.rect_stroke(
                        rect,
                        0.0,
                        Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, 160)),
                        StrokeKind::Inside,
                    );
                }
                return;
            }
            painter.rect_filled(
                rect,
                0.0,
                Color32::from_rgba_unmultiplied(90, 96, 112, if preview { 110 } else { 170 }),
            );
            let step = ((*block).clamp(2, 48) as f32 * scale).max(4.0);
            let stroke = Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, 34));
            let mut x = rect.left();
            while x < rect.right() {
                painter.line_segment(
                    [Pos2::new(x, rect.top()), Pos2::new(x, rect.bottom())],
                    stroke,
                );
                x += step;
            }
            let mut y = rect.top();
            while y < rect.bottom() {
                painter.line_segment(
                    [Pos2::new(rect.left(), y), Pos2::new(rect.right(), y)],
                    stroke,
                );
                y += step;
            }
        }
        Annotation::Blur {
            x,
            y,
            width,
            height,
            ..
        } => {
            let rect = view.rect(*x, *y, *width, *height);
            if skip_pixel_ops {
                if preview {
                    painter.rect_stroke(
                        rect,
                        2.0,
                        Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, 160)),
                        StrokeKind::Inside,
                    );
                }
                return;
            }
            painter.rect_filled(
                rect,
                2.0,
                Color32::from_rgba_unmultiplied(190, 198, 214, if preview { 80 } else { 120 }),
            );
            painter.rect_stroke(
                rect,
                2.0,
                Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, 60)),
                StrokeKind::Inside,
            );
        }
        Annotation::Spotlight {
            x,
            y,
            width,
            height,
            dim,
        } => {
            let focus = view.rect(*x, *y, *width, *height);
            let clip = painter.clip_rect();
            let dim = Color32::from_rgba_unmultiplied(
                2,
                6,
                23,
                (dim.clamp(0.0, 1.0) * 255.0 * if preview { 0.6 } else { 1.0 }) as u8,
            );
            painter.rect_filled(
                Rect::from_min_max(
                    egui::pos2(clip.left(), clip.top()),
                    egui::pos2(clip.right(), focus.top()),
                ),
                0.0,
                dim,
            );
            painter.rect_filled(
                Rect::from_min_max(
                    egui::pos2(clip.left(), focus.bottom()),
                    egui::pos2(clip.right(), clip.bottom()),
                ),
                0.0,
                dim,
            );
            painter.rect_filled(
                Rect::from_min_max(
                    egui::pos2(clip.left(), focus.top()),
                    egui::pos2(focus.left(), focus.bottom()),
                ),
                0.0,
                dim,
            );
            painter.rect_filled(
                Rect::from_min_max(
                    egui::pos2(focus.right(), focus.top()),
                    egui::pos2(clip.right(), focus.bottom()),
                ),
                0.0,
                dim,
            );
            painter.rect_stroke(
                focus,
                0.0,
                Stroke::new(1.5, Color32::from_rgba_unmultiplied(255, 255, 255, 130)),
                StrokeKind::Inside,
            );
        }
        Annotation::Magnifier {
            x,
            y,
            width,
            height,
            zoom,
            color: hex,
        } => {
            let rect = view.rect(*x, *y, *width, *height);
            if skip_pixel_ops {
                if preview {
                    painter.rect_stroke(
                        rect,
                        0.0,
                        Stroke::new(
                            stroke_width(None, frame_scale, scale),
                            faint(color(hex), alpha),
                        ),
                        StrokeKind::Inside,
                    );
                }
                return;
            }
            painter.rect_filled(
                rect,
                4.0,
                Color32::from_rgba_unmultiplied(12, 20, 36, if preview { 90 } else { 150 }),
            );
            painter.rect_stroke(
                rect,
                4.0,
                Stroke::new(2.0, faint(color(hex), alpha)),
                StrokeKind::Inside,
            );
            painter.text(
                rect.left_top() + Vec2::splat(4.0),
                Align2::LEFT_TOP,
                format!("×{zoom:.1}"),
                FontId::proportional(12.0),
                Color32::from_gray(235),
            );
        }
        Annotation::Bubble {
            x,
            y,
            width,
            height,
            text,
            size,
            color: hex,
            tail,
        } => {
            // 与 `annotate::raster::draw_bubble` 同源几何：圆角白底 + 可调指向尾 + 避开尾尖开口的分段描边。
            let geom = crate::annotate::bubble_geometry(*x, *y, *width, *height, *tail);
            let rect = view.rect(geom.x, geom.y, geom.width, geom.height);
            let tint = faint(color(hex), alpha);
            let white = Color32::from_rgba_unmultiplied(255, 255, 255, alpha);
            let radius = (geom.radius as f32 * scale).clamp(2.0, 48.0);
            let base_a = view.to_screen(geom.base_a.0, geom.base_a.1);
            let base_b = view.to_screen(geom.base_b.0, geom.base_b.1);
            let apex = view.to_screen(geom.apex.0, geom.apex.1);
            let thickness = stroke_width(None, frame_scale, scale);
            painter.add(egui::Shape::convex_polygon(
                vec![apex, base_a, base_b],
                white,
                Stroke::NONE,
            ));
            painter.rect_filled(rect, radius, white);
            if !text.trim().is_empty() {
                let padding = ((*size as f32 * 0.6).max(8.0) * scale).max(4.0);
                let galley = painter.layout(
                    text.clone(),
                    FontId::proportional((*size as f32 * scale).clamp(9.0, 96.0)),
                    tint,
                    (rect.width() - padding * 2.0).max(10.0),
                );
                let clipped = painter.with_clip_rect(rect.intersect(painter.clip_rect()));
                clipped.galley(rect.left_top() + Vec2::splat(padding), galley, tint);
            }
            let stroke = Stroke::new(thickness, tint);
            paint_rounded_rect_stroke_with_gap(
                painter, rect, radius, stroke, geom.edge, base_a, base_b,
            );
            painter.line_segment([base_a, apex], stroke);
            painter.line_segment([apex, base_b], stroke);
        }
        Annotation::Sticker {
            x,
            y,
            width,
            height,
            sticker,
        } => {
            let rect = view.rect(*x, *y, *width, *height);
            if let Some(handle) = sticker_texture(painter.ctx(), sticker) {
                painter.image(
                    handle.id(),
                    rect,
                    Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                    Color32::from_white_alpha(alpha),
                );
            } else {
                let size = (rect.width().min(rect.height()) * 0.9).max(10.0);
                painter.text(
                    rect.center(),
                    Align2::CENTER_CENTER,
                    registry::sticker_glyph(sticker),
                    FontId::proportional(size),
                    Color32::from_rgb(0xf5, 0x9e, 0x0b),
                );
            }
        }
        Annotation::Erase {
            x,
            y,
            width,
            height,
            color: fill,
        } => {
            let rect = view.rect(*x, *y, *width, *height);
            if skip_pixel_ops {
                if preview {
                    painter.rect_stroke(
                        rect,
                        0.0,
                        Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, 160)),
                        StrokeKind::Inside,
                    );
                }
                return;
            }
            let tint = fill
                .as_deref()
                .map(color)
                .unwrap_or(Color32::from_rgb(120, 128, 140));
            painter.rect_filled(rect, 0.0, faint(tint, if preview { 110 } else { 160 }));
            painter.rect_stroke(
                rect,
                0.0,
                Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, 90)),
                StrokeKind::Inside,
            );
        }
        Annotation::Text {
            x,
            y,
            text,
            size,
            color: hex,
            background,
            stroke,
            shadow,
        } => {
            let base_color = color(hex);
            let tint = faint(base_color, alpha);
            let px_size = (*size as f32 * scale).clamp(8.0, 128.0);
            let font = FontId::proportional(px_size);
            let start = view.to_screen(*x, *y);
            let lines: Vec<&str> = text.split('\n').collect();
            let mut galleys = Vec::with_capacity(lines.len());
            let mut max_w = 0.0f32;
            let mut total_h = 0.0f32;
            for line in &lines {
                let galley = painter.layout_no_wrap((*line).to_owned(), font.clone(), tint);
                max_w = max_w.max(galley.size().x);
                total_h += galley.size().y;
                galleys.push(galley);
            }
            if *background && !text.trim().is_empty() {
                let pad_x = (px_size * 0.32).max(4.0 * scale);
                let pad_y = (px_size * 0.18).max(3.0 * scale);
                let radius = (px_size * 0.22).clamp(4.0 * scale, 12.0 * scale);
                let bg = crate::annotate::text_background_color([
                    base_color.r(),
                    base_color.g(),
                    base_color.b(),
                    255,
                ]);
                let bg_alpha = ((f32::from(bg[3]) * f32::from(alpha)) / 255.0).round() as u8;
                let bg_color = Color32::from_rgba_unmultiplied(bg[0], bg[1], bg[2], bg_alpha);
                let bg_rect = Rect::from_min_size(
                    Pos2::new(start.x - pad_x, start.y - pad_y),
                    Vec2::new(max_w.max(px_size * 0.5) + pad_x * 2.0, total_h + pad_y * 2.0),
                );
                painter.rect_filled(bg_rect, radius, bg_color);
            }
            if *shadow && !text.trim().is_empty() {
                let dx = (px_size * 0.06).clamp(1.2, 4.0);
                let dy = (px_size * 0.08).clamp(1.5, 5.0);
                let sh_alpha =
                    ((f32::from(tint.a()) / 255.0) * 150.0).round().clamp(1.0, 255.0) as u8;
                let sh_col = Color32::from_rgba_unmultiplied(0, 0, 0, sh_alpha);
                let mut pos = start + Vec2::new(dx, dy);
                for line in &lines {
                    let g = painter.layout_no_wrap((*line).to_owned(), font.clone(), sh_col);
                    let h = g.size().y;
                    painter.galley(pos, g, sh_col);
                    pos.y += h;
                }
            }
            if *stroke && !text.trim().is_empty() {
                let r = (px_size * 0.075).clamp(1.0, 3.5);
                let sc = crate::annotate::text_stroke_color([
                    base_color.r(),
                    base_color.g(),
                    base_color.b(),
                    tint.a(),
                ]);
                let stroke_col = Color32::from_rgba_unmultiplied(sc[0], sc[1], sc[2], sc[3]);
                let diag = r * std::f32::consts::FRAC_1_SQRT_2;
                let offsets = [
                    Vec2::new(r, 0.0),
                    Vec2::new(-r, 0.0),
                    Vec2::new(0.0, r),
                    Vec2::new(0.0, -r),
                    Vec2::new(diag, diag),
                    Vec2::new(-diag, diag),
                    Vec2::new(diag, -diag),
                    Vec2::new(-diag, -diag),
                ];
                let mut pos = start;
                for line in &lines {
                    let g = painter.layout_no_wrap((*line).to_owned(), font.clone(), stroke_col);
                    let h = g.size().y;
                    for off in offsets {
                        painter.galley(pos + off, g.clone(), stroke_col);
                    }
                    pos.y += h;
                }
            }
            let mut position = start;
            for galley in galleys {
                let height = galley.size().y;
                painter.galley(position, galley, tint);
                position.y += height;
            }
        }
        Annotation::Number {
            x,
            y,
            value,
            size,
            color: hex,
        } => {
            let dpi = frame_scale.max(1.0);
            let center = view.to_screen(*x, *y);
            let phys_radius = (*size as f32 * 0.5).clamp(7.0, 64.0);
            let radius = (phys_radius * scale).max(4.0);
            let base = color(hex);
            let tint = faint(base, alpha);
            let fg = if base.r() >= 245 && base.g() >= 245 && base.b() >= 245 {
                Color32::from_rgb(0x11, 0x18, 0x27)
            } else {
                Color32::WHITE
            };
            painter.circle_filled(
                center + Vec2::new(0.0, 1.5 * dpi * scale),
                radius + 0.5 * dpi * scale,
                Color32::from_black_alpha(if preview { 36 } else { 64 }),
            );
            painter.circle_filled(center, radius, tint);
            let ring_w = ((1.5 * dpi).clamp(1.2, 6.0) * scale).max(1.0);
            painter.circle_stroke(
                center,
                radius,
                Stroke::new(ring_w, faint(fg, if preview { 140 } else { 220 })),
            );
            painter.text(
                center,
                Align2::CENTER_CENTER,
                value.to_string(),
                FontId::proportional((radius * 1.1).max(6.0)),
                fg,
            );
        }
        Annotation::Highlighter {
            points,
            color: hex,
            stroke_width: width,
        } => {
            let points: Vec<Pos2> = points
                .iter()
                .map(|point| view.to_screen(point.x, point.y))
                .collect();
            if points.len() >= 2 {
                let tint = faint(
                    color(hex),
                    (crate::annotate::HIGHLIGHTER_ALPHA * 255.0) as u8,
                );
                painter.add(egui::Shape::line(
                    points,
                    Stroke::new(stroke_width(*width, frame_scale, scale) * 2.4, tint),
                ));
            }
        }
        Annotation::Pen {
            points,
            color: hex,
            stroke_width: width,
        } => {
            let points: Vec<Pos2> = points
                .iter()
                .map(|point| view.to_screen(point.x, point.y))
                .collect();
            if points.len() >= 2 {
                painter.add(egui::Shape::line(
                    points,
                    Stroke::new(
                        stroke_width(*width, frame_scale, scale),
                        faint(color(hex), alpha),
                    ),
                ));
            }
        }
        Annotation::MosaicBrush { points, radius, .. }
        | Annotation::BlurBrush { points, radius, .. } => {
            if skip_pixel_ops {
                return;
            }
            let screen_pts: Vec<Pos2> = points
                .iter()
                .map(|point| view.to_screen(point.x, point.y))
                .collect();
            let width = (*radius as f32 * 2.0 * scale).max(2.0);
            let tint = Color32::from_rgba_unmultiplied(190, 198, 214, if preview { 90 } else { 130 });
            if screen_pts.len() >= 2 {
                painter.add(egui::Shape::line(screen_pts, Stroke::new(width, tint)));
            } else if let Some(&pt) = screen_pts.first() {
                painter.circle_filled(pt, width * 0.5, tint);
            }
        }
        Annotation::Ruler {
            x1,
            y1,
            x2,
            y2,
            color: hex,
            scale_factor,
        } => {
            let p1 = view.to_screen(*x1, *y1);
            let p2 = view.to_screen(*x2, *y2);
            let diff = p2 - p1;
            let len = diff.length();
            if len < 1.0 {
                return;
            }
            let dpi = frame_scale.max(1.0);
            let base = color(hex);
            let tint = faint(base, alpha);
            let sw = ((2.0 * dpi).clamp(1.5, 8.0) * scale).max(1.2);
            let normal = Vec2::new(-diff.y / len, diff.x / len);
            let tick = ((6.0 * dpi).clamp(5.0, 20.0) * scale).max(4.0);
            let stroke = Stroke::new(sw, tint);
            painter.line_segment([p1, p2], stroke);
            painter.line_segment([p1 - normal * tick, p1 + normal * tick], stroke);
            painter.line_segment([p2 - normal * tick, p2 + normal * tick], stroke);

            let label = crate::annotate::format_ruler_label(x2 - x1, y2 - y1, *scale_factor);
            let font_size = ((12.0 * dpi).clamp(11.0, 32.0) * scale).clamp(10.0, 28.0);
            let text_color = if base.r() >= 240 && base.g() >= 240 && base.b() >= 240 {
                Color32::from_rgb(0x11, 0x18, 0x27)
            } else {
                Color32::WHITE
            };
            let galley = painter.layout_no_wrap(label, FontId::monospace(font_size), text_color);
            let pad = Vec2::new((6.0 * dpi * scale).max(4.0), (3.0 * dpi * scale).max(2.0));
            let mid = Pos2::new((p1.x + p2.x) * 0.5, (p1.y + p2.y) * 0.5);
            let pill = Rect::from_center_size(mid, galley.size() + pad * 2.0);
            painter.rect_filled(pill, CornerRadius::same((pill.height() * 0.45) as u8), tint);
            painter.galley(pill.min + pad, galley, text_color);
        }
    }
}

fn island_tool_button(
    ui: &mut Ui,
    icon: &str,
    label: &str,
    tip: &str,
    selected: bool,
    compact: bool,
) -> Response {
    let size = if compact {
        Vec2::new(30.0, 28.0)
    } else {
        Vec2::new(34.0, 32.0)
    };
    let icon_size = if compact { 16.0 } else { 18.0 };
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::selected(
            egui::accesskit::Role::Button,
            ui.is_enabled(),
            selected,
            label,
        )
    });
    let palette = Palette::from_ui(ui);
    let hover_t = ui
        .ctx()
        .animate_bool(response.id.with("tool-hover"), response.hovered());
    let fill = if selected {
        palette.accent_soft
    } else if hover_t > 0.0 {
        Color32::TRANSPARENT.lerp_to_gamma(palette.hover, hover_t)
    } else {
        Color32::TRANSPARENT
    };
    let stroke = if response.has_focus() {
        Stroke::new(1.5, palette.accent)
    } else {
        Stroke::NONE
    };
    ui.painter().rect(
        rect,
        CornerRadius::same(9),
        fill,
        stroke,
        StrokeKind::Inside,
    );
    if selected {
        let marker = Rect::from_center_size(
            rect.center_bottom() - Vec2::new(0.0, 2.0),
            Vec2::new(14.0, 2.0),
        );
        ui.painter().rect_filled(marker, 1, palette.accent);
    }
    let tint = if !ui.is_enabled() {
        palette.muted.gamma_multiply(0.55)
    } else if selected {
        palette.accent
    } else if response.hovered() {
        palette.ink
    } else {
        palette.muted
    };
    if icon == "ruler" {
        paint_ruler_icon(ui.painter(), rect.center(), icon_size, tint);
    } else {
        let icon_slug = match icon {
            "select" => "cursor",
            "mosaic_brush" => "mosaic",
            "blur_brush" => "blur",
            other => other,
        };
        design::paint(ui, icon_slug, rect.center(), Vec2::splat(icon_size), tint);
    }
    response
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text(tip)
}

/// 顺时针采样圆角矩形闭合轮廓折线（与 `raster::draw_dashed_rounded_rect` 对齐）。
fn sample_rounded_rect_perimeter(rect: Rect, radius: f32) -> Vec<Pos2> {
    let r = radius.clamp(0.0, (rect.width() * 0.5).min(rect.height() * 0.5));
    let mut pts = Vec::new();
    let push_arc = |out: &mut Vec<Pos2>, cx: f32, cy: f32, start: f32, end: f32| {
        if r <= 0.5 {
            out.push(Pos2::new(cx, cy));
            return;
        }
        let steps = ((r * std::f32::consts::FRAC_PI_2).ceil() as usize).clamp(4, 32);
        for i in 0..=steps {
            let t = start + (end - start) * (i as f32 / steps as f32);
            out.push(Pos2::new(cx + r * t.cos(), cy + r * t.sin()));
        }
    };
    push_arc(
        &mut pts,
        rect.min.x + r,
        rect.min.y + r,
        std::f32::consts::PI,
        std::f32::consts::PI * 1.5,
    );
    push_arc(
        &mut pts,
        rect.max.x - r,
        rect.min.y + r,
        std::f32::consts::PI * 1.5,
        std::f32::consts::TAU,
    );
    push_arc(
        &mut pts,
        rect.max.x - r,
        rect.max.y - r,
        0.0,
        std::f32::consts::FRAC_PI_2,
    );
    push_arc(
        &mut pts,
        rect.min.x + r,
        rect.max.y - r,
        std::f32::consts::FRAC_PI_2,
        std::f32::consts::PI,
    );
    if let Some(&first) = pts.first() {
        pts.push(first);
    }
    pts
}

fn paint_ruler_icon(painter: &Painter, center: Pos2, size: f32, color: Color32) {
    let half = size * 0.38;
    let stroke = Stroke::new(1.5, color);
    let p0 = Pos2::new(center.x - half, center.y + half * 0.35);
    let p1 = Pos2::new(center.x + half, center.y - half * 0.35);
    let dir = (p1 - p0).normalized();
    let n = Vec2::new(-dir.y, dir.x);
    let h = size * 0.19;
    let corners = [p0 - n * h, p1 - n * h, p1 + n * h, p0 + n * h, p0 - n * h];
    painter.add(egui::Shape::line(corners.to_vec(), stroke));
    for frac in [0.25f32, 0.5, 0.75] {
        let base = p0 + (p1 - p0) * frac - n * h;
        let tick = if (frac - 0.5).abs() < 0.05 { h * 1.1 } else { h * 0.7 };
        painter.line_segment([base, base + n * tick], Stroke::new(1.25, color));
    }
}

fn color_swatch(
    ui: &mut Ui,
    preset: &str,
    selected: bool,
    aria_prefix: &str,
) -> Response {
    let tint = color(preset);
    let palette = Palette::from_ui(ui);
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(22.0), Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::selected(
            egui::accesskit::Role::RadioButton,
            ui.is_enabled(),
            selected,
            format!("{aria_prefix} {preset}"),
        )
    });
    let painter = ui.painter();
    let display_tint = if ui.is_enabled() {
        tint
    } else {
        tint.gamma_multiply(0.45)
    };
    painter.circle_filled(rect.center(), 7.5, display_tint);
    let very_light = u16::from(tint.r()) + u16::from(tint.g()) + u16::from(tint.b()) >= 690;
    let border_stroke = if very_light && !palette.is_dark {
        Stroke::new(1.15, palette.line_strong)
    } else {
        Stroke::new(0.75, palette.line_strong.gamma_multiply(0.6))
    };
    painter.circle_stroke(rect.center(), 7.5, border_stroke);
    if selected || response.hovered() || response.has_focus() {
        let ring = if response.has_focus() {
            palette.accent
        } else if selected {
            palette.ink
        } else {
            palette.muted
        };
        painter.circle_stroke(rect.center(), 10.0, Stroke::new(1.5, ring));
    }
    response
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text(aria_prefix.to_owned())
}

fn sticker_choice_button(ui: &mut Ui, id: &str, selected: bool) -> Response {
    let label = registry::sticker_label(id);
    let palette = Palette::from_ui(ui);
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(26.0), Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::selected(
            egui::accesskit::Role::RadioButton,
            ui.is_enabled(),
            selected,
            label.clone(),
        )
    });
    let fill = if selected {
        palette.accent_soft
    } else if response.hovered() {
        palette.hover
    } else {
        Color32::TRANSPARENT
    };
    let stroke = if response.has_focus() {
        Stroke::new(1.5, palette.accent)
    } else if selected {
        Stroke::new(1.0, palette.accent.gamma_multiply(0.55))
    } else {
        Stroke::NONE
    };
    ui.painter()
        .rect(rect, CornerRadius::same(7), fill, stroke, StrokeKind::Inside);
    if let Some(handle) = sticker_texture(ui.ctx(), id) {
        let icon_rect = Rect::from_center_size(rect.center(), Vec2::splat(18.0));
        ui.painter().image(
            handle.id(),
            icon_rect,
            Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
            Color32::WHITE,
        );
    } else {
        ui.painter().text(
            rect.center(),
            Align2::CENTER_CENTER,
            registry::sticker_glyph(id),
            FontId::proportional(14.0),
            palette.ink,
        );
    }
    response
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text(label)
}

fn custom_color_trigger(
    ui: &mut Ui,
    current_hex: &str,
    open: bool,
) -> Response {
    let label = crate::i18n::t("preview.style.custom_color");
    let palette = Palette::from_ui(ui);
    let is_custom = !registry::STYLE_COLORS
        .iter()
        .any(|preset| preset.eq_ignore_ascii_case(current_hex));
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(22.0), Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::selected(
            egui::accesskit::Role::Button,
            ui.is_enabled(),
            open || is_custom,
            label.clone(),
        )
    });
    let painter = ui.painter();
    if is_custom {
        let fill = color(current_hex);
        let swatch = Rect::from_center_size(rect.center(), Vec2::splat(15.0));
        crate::ui::color_picker::paint_color_swatch(
            painter,
            swatch,
            fill,
            CornerRadius::same(7),
            Stroke::new(1.0, palette.line_strong),
        );
    } else {
        painter.circle_filled(rect.center(), 7.5, palette.panel);
        painter.circle_stroke(
            rect.center(),
            7.5,
            Stroke::new(1.0, palette.line_strong),
        );
        painter.text(
            rect.center(),
            Align2::CENTER_CENTER,
            "+",
            FontId::proportional(11.0),
            palette.ink,
        );
    }
    if open || is_custom || response.hovered() || response.has_focus() {
        let ring = if response.has_focus() || open {
            palette.accent
        } else if is_custom {
            palette.ink
        } else {
            palette.muted
        };
        painter.circle_stroke(rect.center(), 10.0, Stroke::new(1.5, ring));
    }
    response
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text(label)
}

fn custom_color_popover(
    ui: &mut Ui,
    anchor: Rect,
    current_hex: &str,
    draft_hex: &mut String,
    open: &mut bool,
    was_dragging: bool,
) -> crate::ui::color_picker::ColorPickerUpdate {
    let title = crate::i18n::t("preview.style.custom_color");
    crate::ui::color_picker::color_picker_popover(
        ui,
        egui::Id::unique("preview-custom-color"),
        anchor,
        Align2::CENTER_BOTTOM,
        Pos2::new(anchor.center().x, anchor.top() - 10.0),
        &title,
        current_hex,
        draft_hex,
        true,
        open,
        was_dragging,
    )
}

fn capsule_divider(ui: &mut Ui) {
    let palette = Palette::from_ui(ui);
    let (rect, _) = ui.allocate_exact_size(Vec2::new(6.0, 20.0), Sense::hover());
    ui.painter().line_segment(
        [
            Pos2::new(rect.center().x, rect.top() + 2.0),
            Pos2::new(rect.center().x, rect.bottom() - 2.0),
        ],
        Stroke::new(1.0, palette.line),
    );
}

/// 绘制底部悬浮标注工具岛内的水平工具组（主工具直达 + 次级工具收进「更多」弹层），
/// 返回是否有工具切换。
/// `canvas_rect` 用于将「更多工具」弹层约束在画布范围内；`island_top` 为工具岛外框顶边。
pub fn annotation_toolbar_ui(
    ui: &mut Ui,
    editor: &mut AnnotationEditor,
    canvas_rect: Rect,
    island_top: Option<f32>,
    compact: bool,
) -> bool {
    let mut changed = false;
    let primary: Vec<ToolId> = registry::primary_tools()
        .filter(|tool| editor.enabled.contains(tool))
        .collect();
    let secondary: Vec<ToolId> = registry::more_tools()
        .filter(|tool| editor.enabled.contains(tool))
        .collect();

    let mut more_rect: Option<Rect> = None;
    let mut render_tools = |ui: &mut Ui| {
        ui.spacing_mut().item_spacing = if compact {
            Vec2::new(2.0, 3.0)
        } else {
            Vec2::new(3.0, 3.0)
        };
        for tool in &primary {
            let selected = editor.tool == *tool;
            let response = island_tool_button(
                ui,
                tool.id(),
                &tool.label(),
                &tool.title(),
                selected,
                compact,
            );
            if response.clicked() {
                editor.select_tool(*tool);
                changed = true;
            }
        }
        if !secondary.is_empty() {
            let active_secondary = secondary.iter().copied().find(|tool| editor.tool == *tool);
            if let Some(tool) = active_secondary {
                let response = island_tool_button(
                    ui,
                    tool.id(),
                    &tool.label(),
                    &tool.title(),
                    true,
                    compact,
                );
                if response.clicked() {
                    editor.more_open = !editor.more_open;
                    editor.mark_dirty();
                }
            }
            let more_label = crate::i18n::t("preview.tool.more");
            let more_tip = crate::i18n::t("preview.tool.more_title");
            let more = island_tool_button(
                ui,
                "more",
                &more_label,
                &more_tip,
                editor.more_open || active_secondary.is_some(),
                compact,
            );
            more_rect = Some(more.rect);
            if more.clicked() {
                editor.more_open = !editor.more_open;
                editor.mark_dirty();
            }
        } else {
            editor.more_open = false;
        }
    };
    let tools_rect = if compact {
        ui.horizontal_wrapped(|ui| render_tools(ui)).response.rect
    } else {
        ui.horizontal(|ui| render_tools(ui)).response.rect
    };

    if editor.more_open && !secondary.is_empty() {
        if let Some(anchor) = more_rect {
            let bounds = if canvas_rect.width() > 32.0 && canvas_rect.height() > 32.0 {
                canvas_rect.shrink(8.0)
            } else {
                ui.ctx().content_rect().shrink(8.0)
            };
            let estimated_top = tools_rect.top() - if compact { 6.0 } else { 7.0 };
            let popover_bottom = island_top
                .map(|top| top.min(estimated_top))
                .unwrap_or(estimated_top)
                - 8.0;
            let max_w = (bounds.width() - 18.0).clamp(112.0, 240.0);
            egui::Area::new(egui::Id::unique("preview-more-tools-popover"))
                .pivot(Align2::CENTER_BOTTOM)
                .fixed_pos(Pos2::new(anchor.center().x, popover_bottom))
                .constrain_to(bounds)
                .order(egui::Order::Foreground)
                .show(ui.ctx(), |ui| {
                    design::floating_island(ui)
                        .inner_margin(egui::Margin::symmetric(8, 8))
                        .show(ui, |ui| {
                            ui.set_max_width(max_w);
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing = Vec2::new(4.0, 4.0);
                                for tool in &secondary {
                                    let selected = editor.tool == *tool;
                                    let response = island_tool_button(
                                        ui,
                                        tool.id(),
                                        &tool.label(),
                                        &tool.title(),
                                        selected,
                                        compact,
                                    );
                                    if response.clicked() {
                                        editor.select_tool(*tool);
                                        editor.more_open = false;
                                        changed = true;
                                    }
                                }
                            });
                        });
                });
        }
    }

    changed
}

/// 按需浮现的上下文样式胶囊内容：
/// - 多选画布已有图元时，统一展示选中数量与共有样式（颜色/透明色、线宽、字号、圆角等）的批量编辑（单步撤销）；
/// - 单选画布已有图元时，就地修改该图元的颜色/线宽/字号/圆角/描边投影/画笔参数并推入单步撤销；
/// - 未选中图元时，修改当前标注工具的模式与默认样式。
pub fn style_panel_ui(ui: &mut Ui, editor: &mut AnnotationEditor) -> bool {
    if editor.selected_indices().len() > 1 {
        return multi_selected_style_panel_ui(ui, editor);
    }
    if let Some(selected) = editor.selected_annotation().cloned() {
        return selected_style_panel_ui(ui, editor, &selected);
    }
    tool_style_panel_ui(ui, editor)
}

fn multi_selected_style_panel_ui(ui: &mut Ui, editor: &mut AnnotationEditor) -> bool {
    let mut changed = false;
    let palette = Palette::from_ui(ui);
    let selected: Vec<Annotation> = editor
        .selected_annotations()
        .into_iter()
        .cloned()
        .collect();
    let count = selected.len();
    let first_color = selected
        .iter()
        .find_map(annotation_color)
        .map(str::to_owned);
    let has_width = selected
        .iter()
        .any(|op| annotation_stroke_width(op).is_some());
    let first_width = selected
        .iter()
        .find_map(annotation_stroke_width)
        .flatten()
        .unwrap_or(3.0);
    let first_text_size = selected.iter().find_map(annotation_text_size);
    let first_corner = selected.iter().find_map(|op| match op {
        Annotation::Rect { corner_radius, .. } => Some(*corner_radius),
        _ => None,
    });

    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = Vec2::new(5.0, 4.0);
        ui.label(
            RichText::new(crate::i18n::tp(
                "preview.selection.count",
                &[("count", &count.to_string())],
            ))
            .strong()
            .size(12.0)
            .color(palette.accent),
        );

        if let Some(current_color) = first_color.as_deref() {
            capsule_divider(ui);
            let color_prefix = crate::i18n::t("preview.style.color");
            for preset in registry::STYLE_COLORS {
                let active = current_color.eq_ignore_ascii_case(preset);
                if color_swatch(ui, preset, active, &color_prefix).clicked()
                    && editor.set_selected_color(preset)
                {
                    editor.custom_color_open = false;
                    editor.custom_color_dragging = false;
                    changed = true;
                }
            }
            let trigger = custom_color_trigger(ui, current_color, editor.custom_color_open);
            if trigger.clicked() {
                editor.custom_color_open = !editor.custom_color_open;
                if !editor.custom_color_open {
                    editor.custom_color_dragging = false;
                    editor.commit_style_draft();
                }
                editor.custom_color_input = current_color.to_owned();
                editor.mark_dirty();
            }
            let was_open = editor.custom_color_open;
            let update = custom_color_popover(
                ui,
                trigger.rect,
                current_color,
                &mut editor.custom_color_input,
                &mut editor.custom_color_open,
                editor.custom_color_dragging,
            );
            editor.custom_color_dragging = update.dragging;
            if let Some(hex) = update.color {
                if editor.edit_selected_color_live(&hex, !update.dragging) {
                    changed = true;
                }
            }
            if (update.committed || (was_open && !editor.custom_color_open))
                && editor.commit_style_draft()
            {
                changed = true;
            }

            capsule_divider(ui);
            let mut opacity_pct = crate::annotate::parse_hex_color(current_color.trim())
                .map_or(100.0, |[_, _, _, a]| {
                    (f64::from(a) / 255.0 * 100.0).round().clamp(5.0, 100.0)
                });
            let resp = ui.add(
                egui::Slider::new(&mut opacity_pct, 5.0..=100.0)
                    .step_by(1.0)
                    .suffix("%")
                    .text(crate::i18n::t("preview.style.opacity")),
            );
            if editor.edit_selected_opacity_slider(
                resp.changed(),
                resp.dragged(),
                resp.drag_stopped(),
                opacity_pct / 100.0,
            ) {
                changed = true;
            }
        }

        if has_width {
            capsule_divider(ui);
            for width in registry::STYLE_WIDTHS {
                let active = (first_width - width).abs() < f64::EPSILON;
                let label = width_label(width);
                if design::line_weight(ui, &label, active, width as f32).clicked()
                    && editor.set_selected_stroke_width(width)
                {
                    changed = true;
                }
            }
        }

        if let Some(current_size) = first_text_size {
            capsule_divider(ui);
            let scale = editor.text_scale_factor().max(1.0);
            let mut logical = (current_size / scale).round().clamp(10.0, 96.0);
            let resp = ui.add(
                egui::DragValue::new(&mut logical)
                    .range(10.0..=96.0)
                    .speed(0.5)
                    .suffix("px"),
            );
            let resolved = (logical * scale).round().clamp(10.0, 256.0);
            if editor.edit_selected_slider(
                resp.changed(),
                resp.dragged(),
                resp.drag_stopped(),
                |op| match op {
                    Annotation::Text { size, .. }
                    | Annotation::Number { size, .. }
                    | Annotation::Bubble { size, .. }
                        if (*size - resolved).abs() >= f64::EPSILON =>
                    {
                        *size = resolved;
                        true
                    }
                    _ => false,
                },
            ) {
                changed = true;
            }
        }

        if let Some(radius) = first_corner {
            capsule_divider(ui);
            let mut value = radius;
            let resp = ui.add(
                egui::Slider::new(&mut value, 0.0..=64.0)
                    .step_by(1.0)
                    .text(crate::i18n::t("preview.style.corner_radius")),
            );
            if editor.edit_selected_slider(
                resp.changed(),
                resp.dragged(),
                resp.drag_stopped(),
                |op| {
                    if let Annotation::Rect { corner_radius, .. } = op {
                        let next = value.clamp(0.0, crate::annotate::MAX_RECT_CORNER_RADIUS);
                        if (*corner_radius - next).abs() >= f64::EPSILON {
                            *corner_radius = next;
                            return true;
                        }
                    }
                    false
                },
            ) {
                changed = true;
            }
        }
    });
    changed
}

fn selected_style_panel_ui(
    ui: &mut Ui,
    editor: &mut AnnotationEditor,
    selected: &Annotation,
) -> bool {
    let mut changed = false;
    let mut has_prev = false;
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = Vec2::new(5.0, 4.0);

        // 颜色就地修改
        if let Some(current_color) = annotation_color(selected) {
            let color_prefix = crate::i18n::t("preview.style.color");
            for preset in registry::STYLE_COLORS {
                let active = current_color.eq_ignore_ascii_case(preset);
                if color_swatch(ui, preset, active, &color_prefix).clicked()
                    && editor.set_selected_color(preset)
                {
                    editor.custom_color_open = false;
                    editor.custom_color_dragging = false;
                    changed = true;
                }
            }
            let trigger = custom_color_trigger(ui, current_color, editor.custom_color_open);
            if trigger.clicked() {
                editor.custom_color_open = !editor.custom_color_open;
                if !editor.custom_color_open {
                    editor.custom_color_dragging = false;
                    editor.commit_style_draft();
                }
                editor.custom_color_input = current_color.to_owned();
                editor.mark_dirty();
            }
            let was_open = editor.custom_color_open;
            let update = custom_color_popover(
                ui,
                trigger.rect,
                current_color,
                &mut editor.custom_color_input,
                &mut editor.custom_color_open,
                editor.custom_color_dragging,
            );
            editor.custom_color_dragging = update.dragging;
            if let Some(hex) = update.color {
                if editor.edit_selected_color_live(&hex, !update.dragging) {
                    changed = true;
                }
            }
            if (update.committed || (was_open && !editor.custom_color_open))
                && editor.commit_style_draft()
            {
                changed = true;
            }
            has_prev = true;
        }

        // 线宽就地修改
        if let Some(current_width) = annotation_stroke_width(selected) {
            if has_prev {
                capsule_divider(ui);
            }
            let effective = current_width.unwrap_or(3.0);
            for width in registry::STYLE_WIDTHS {
                let active = (effective - width).abs() < f64::EPSILON;
                let label = width_label(width);
                if design::line_weight(ui, &label, active, width as f32).clicked()
                    && editor.set_selected_stroke_width(width)
                {
                    changed = true;
                }
            }
            has_prev = true;
        }

        // 箭头双向与拉直样式就地切换
        if let Annotation::Arrow {
            bidirectional,
            curve_offset,
            ..
        } = selected
        {
            if has_prev {
                capsule_divider(ui);
            }
            if design::choice(
                ui,
                &crate::i18n::t("preview.style.bidirectional"),
                *bidirectional,
                None,
            )
            .clicked()
                && editor.set_selected_bidirectional(!*bidirectional)
            {
                changed = true;
            }
            if curve_offset.is_some()
                && design::choice(
                    ui,
                    &crate::i18n::t("preview.style.straighten"),
                    false,
                    None,
                )
                .clicked()
                && editor.reset_selected_curve()
            {
                changed = true;
            }
            has_prev = true;
        }

        // 矩形/椭圆描边或填充样式就地切换
        if let Annotation::Rect { filled, .. } | Annotation::Ellipse { filled, .. } = selected {
            if has_prev {
                capsule_divider(ui);
            }
            if design::choice(
                ui,
                &crate::i18n::t("preview.style.outline"),
                !*filled,
                None,
            )
            .clicked()
                && editor.set_selected_filled(false)
            {
                changed = true;
            }
            if design::choice(
                ui,
                &crate::i18n::t("preview.style.filled"),
                *filled,
                None,
            )
            .clicked()
                && editor.set_selected_filled(true)
            {
                changed = true;
            }
            has_prev = true;
        }

        // 实线/虚线样式就地切换（空心矩形/椭圆与直线）
        if let Annotation::Rect {
            filled: false,
            dashed,
            ..
        }
        | Annotation::Ellipse {
            filled: false,
            dashed,
            ..
        }
        | Annotation::Line { dashed, .. } = selected
        {
            if has_prev {
                capsule_divider(ui);
            }
            if design::choice(
                ui,
                &crate::i18n::t("preview.style.dashed"),
                *dashed,
                None,
            )
            .clicked()
                && editor.set_selected_dashed(!*dashed)
            {
                changed = true;
            }
            has_prev = true;
        }

        // R3: 矩形圆角半径就地调节
        if let Annotation::Rect { corner_radius, .. } = selected {
            if has_prev {
                capsule_divider(ui);
            }
            let mut value = *corner_radius;
            let response = ui.add(
                egui::Slider::new(&mut value, 0.0..=64.0)
                    .step_by(1.0)
                    .text(crate::i18n::t("preview.style.corner_radius")),
            );
            if editor.edit_selected_slider(
                response.changed(),
                response.dragged(),
                response.drag_stopped(),
                |op| {
                    if let Annotation::Rect { corner_radius, .. } = op {
                        let next = value.clamp(0.0, crate::annotate::MAX_RECT_CORNER_RADIUS);
                        if (*corner_radius - next).abs() >= f64::EPSILON {
                            *corner_radius = next;
                            return true;
                        }
                    }
                    false
                },
            ) {
                changed = true;
            }
            has_prev = true;
        }

        // 字号就地修改（快捷三档 + 连续调节，R3）
        if let Some(current_size) = annotation_text_size(selected) {
            if has_prev {
                capsule_divider(ui);
            }
            let scale = editor.text_scale_factor().max(1.0);
            let logical_current = current_size / scale;
            for size in registry::STYLE_TEXT_SIZES {
                let active = (logical_current - size).abs() < 1.5;
                if design::choice(ui, &text_size_label(size), active, None).clicked()
                    && editor.set_selected_text_size(size)
                {
                    changed = true;
                }
            }
            let mut continuous = logical_current.round().clamp(10.0, 96.0);
            let drag = ui.add(
                egui::DragValue::new(&mut continuous)
                    .range(10.0..=96.0)
                    .speed(0.5)
                    .suffix("px"),
            );
            let resolved = (continuous * scale).round().clamp(10.0, 256.0);
            if editor.edit_selected_slider(
                drag.changed(),
                drag.dragged(),
                drag.drag_stopped(),
                |op| match op {
                    Annotation::Text { size, .. }
                    | Annotation::Number { size, .. }
                    | Annotation::Bubble { size, .. }
                        if (*size - resolved).abs() >= f64::EPSILON =>
                    {
                        *size = resolved;
                        true
                    }
                    _ => false,
                },
            ) {
                changed = true;
            }
            has_prev = true;
        }

        // 文字背景底板、描边与投影开关（R3）
        if let Annotation::Text {
            background,
            stroke,
            shadow,
            ..
        } = selected
        {
            if has_prev {
                capsule_divider(ui);
            }
            if design::choice(
                ui,
                &crate::i18n::t("preview.style.text_bg"),
                *background,
                None,
            )
            .clicked()
                && editor.set_selected_text_background(!*background)
            {
                changed = true;
            }
            if design::choice(
                ui,
                &crate::i18n::t("preview.style.text_stroke"),
                *stroke,
                None,
            )
            .clicked()
                && editor.set_selected_text_stroke(!*stroke)
            {
                changed = true;
            }
            if design::choice(
                ui,
                &crate::i18n::t("preview.style.text_shadow"),
                *shadow,
                None,
            )
            .clicked()
                && editor.set_selected_text_shadow(!*shadow)
            {
                changed = true;
            }
            has_prev = true;
        }

        // 专属参数就地修改
        match selected {
            Annotation::Spotlight { dim, .. } => {
                if has_prev {
                    capsule_divider(ui);
                }
                let mut value = *dim;
                let response = ui.add(
                    egui::Slider::new(&mut value, 0.15..=0.9)
                        .text(crate::i18n::t("preview.style.dim")),
                );
                if editor.edit_selected_slider(
                    response.changed(),
                    response.dragged(),
                    response.drag_stopped(),
                    |op| {
                        if let Annotation::Spotlight { dim, .. } = op {
                            let next = value.clamp(0.05, 0.95);
                            if (*dim - next).abs() >= f64::EPSILON {
                                *dim = next;
                                return true;
                            }
                        }
                        false
                    },
                ) {
                    changed = true;
                }
                has_prev = true;
            }
            Annotation::Magnifier { zoom, .. } => {
                if has_prev {
                    capsule_divider(ui);
                }
                let mut value = *zoom;
                let response = ui.add(
                    egui::Slider::new(
                        &mut value,
                        crate::annotate::MIN_MAGNIFIER_ZOOM..=crate::annotate::MAX_MAGNIFIER_ZOOM,
                    )
                    .text(crate::i18n::t("preview.style.zoom")),
                );
                if editor.edit_selected_slider(
                    response.changed(),
                    response.dragged(),
                    response.drag_stopped(),
                    |op| {
                        if let Annotation::Magnifier { zoom, .. } = op {
                            let next = value.clamp(
                                crate::annotate::MIN_MAGNIFIER_ZOOM,
                                crate::annotate::MAX_MAGNIFIER_ZOOM,
                            );
                            if (*zoom - next).abs() >= f64::EPSILON {
                                *zoom = next;
                                return true;
                            }
                        }
                        false
                    },
                ) {
                    changed = true;
                }
                has_prev = true;
            }
            Annotation::Mosaic { block, .. } => {
                if has_prev {
                    capsule_divider(ui);
                }
                let mut value = *block;
                let response = ui.add(
                    egui::Slider::new(&mut value, 4..=36)
                        .text(crate::i18n::t("preview.tool.mosaic")),
                );
                if editor.edit_selected_slider(
                    response.changed(),
                    response.dragged(),
                    response.drag_stopped(),
                    |op| {
                        if let Annotation::Mosaic { block, .. } = op {
                            let next = value.clamp(2, 48);
                            if *block != next {
                                *block = next;
                                return true;
                            }
                        }
                        false
                    },
                ) {
                    changed = true;
                }
                has_prev = true;
            }
            Annotation::MosaicBrush { block, radius, .. } => {
                if has_prev {
                    capsule_divider(ui);
                }
                let mut b_val = *block;
                let b_resp = ui.add(
                    egui::Slider::new(&mut b_val, 4..=36)
                        .text(crate::i18n::t("preview.tool.mosaic")),
                );
                if editor.edit_selected_slider(
                    b_resp.changed(),
                    b_resp.dragged(),
                    b_resp.drag_stopped(),
                    |op| {
                        if let Annotation::MosaicBrush { block, .. } = op {
                            let next = b_val.clamp(2, 48);
                            if *block != next {
                                *block = next;
                                return true;
                            }
                        }
                        false
                    },
                ) {
                    changed = true;
                }
                let mut r_val = *radius;
                let r_resp = ui.add(
                    egui::Slider::new(
                        &mut r_val,
                        crate::annotate::MIN_BRUSH_RADIUS..=crate::annotate::MAX_BRUSH_RADIUS,
                    )
                    .step_by(1.0)
                    .text(crate::i18n::t("preview.style.brush_radius")),
                );
                if editor.edit_selected_slider(
                    r_resp.changed(),
                    r_resp.dragged(),
                    r_resp.drag_stopped(),
                    |op| {
                        if let Annotation::MosaicBrush { radius, .. } = op {
                            let next = r_val.clamp(
                                crate::annotate::MIN_BRUSH_RADIUS,
                                crate::annotate::MAX_BRUSH_RADIUS,
                            );
                            if (*radius - next).abs() >= f64::EPSILON {
                                *radius = next;
                                return true;
                            }
                        }
                        false
                    },
                ) {
                    changed = true;
                }
                has_prev = true;
            }
            Annotation::Blur { sigma, .. } => {
                if has_prev {
                    capsule_divider(ui);
                }
                let mut value = *sigma;
                let response = ui.add(
                    egui::Slider::new(&mut value, 3.0..=48.0)
                        .text(crate::i18n::t("preview.tool.blur")),
                );
                if editor.edit_selected_slider(
                    response.changed(),
                    response.dragged(),
                    response.drag_stopped(),
                    |op| {
                        if let Annotation::Blur { sigma, .. } = op {
                            let next = value.clamp(
                                crate::annotate::MIN_BLUR_SIGMA,
                                crate::annotate::MAX_BLUR_SIGMA,
                            );
                            if (*sigma - next).abs() >= f64::EPSILON {
                                *sigma = next;
                                return true;
                            }
                        }
                        false
                    },
                ) {
                    changed = true;
                }
                has_prev = true;
            }
            Annotation::BlurBrush { sigma, radius, .. } => {
                if has_prev {
                    capsule_divider(ui);
                }
                let mut s_val = *sigma;
                let s_resp = ui.add(
                    egui::Slider::new(&mut s_val, 3.0..=48.0)
                        .text(crate::i18n::t("preview.tool.blur")),
                );
                if editor.edit_selected_slider(
                    s_resp.changed(),
                    s_resp.dragged(),
                    s_resp.drag_stopped(),
                    |op| {
                        if let Annotation::BlurBrush { sigma, .. } = op {
                            let next = s_val.clamp(
                                crate::annotate::MIN_BLUR_SIGMA,
                                crate::annotate::MAX_BLUR_SIGMA,
                            );
                            if (*sigma - next).abs() >= f64::EPSILON {
                                *sigma = next;
                                return true;
                            }
                        }
                        false
                    },
                ) {
                    changed = true;
                }
                let mut r_val = *radius;
                let r_resp = ui.add(
                    egui::Slider::new(
                        &mut r_val,
                        crate::annotate::MIN_BRUSH_RADIUS..=crate::annotate::MAX_BRUSH_RADIUS,
                    )
                    .step_by(1.0)
                    .text(crate::i18n::t("preview.style.brush_radius")),
                );
                if editor.edit_selected_slider(
                    r_resp.changed(),
                    r_resp.dragged(),
                    r_resp.drag_stopped(),
                    |op| {
                        if let Annotation::BlurBrush { radius, .. } = op {
                            let next = r_val.clamp(
                                crate::annotate::MIN_BRUSH_RADIUS,
                                crate::annotate::MAX_BRUSH_RADIUS,
                            );
                            if (*radius - next).abs() >= f64::EPSILON {
                                *radius = next;
                                return true;
                            }
                        }
                        false
                    },
                ) {
                    changed = true;
                }
                has_prev = true;
            }
            Annotation::Erase { color: fill, .. } => {
                if has_prev {
                    capsule_divider(ui);
                }
                let mut auto = fill.is_none();
                if ui
                    .checkbox(&mut auto, crate::i18n::t("preview.style.erase_auto"))
                    .on_hover_text(crate::i18n::t("preview.style.erase_auto_title"))
                    .changed()
                {
                    let next = if auto {
                        None
                    } else {
                        Some(editor.style.color.clone())
                    };
                    if editor.set_selected_erase_fill(next) {
                        changed = true;
                    }
                }
                if !auto {
                    let fill_prefix = crate::i18n::t("preview.style.erase_fill");
                    for preset in registry::STYLE_COLORS {
                        let active = fill
                            .as_deref()
                            .is_some_and(|current| current.eq_ignore_ascii_case(preset));
                        if color_swatch(ui, preset, active, &fill_prefix).clicked()
                            && editor.set_selected_erase_fill(Some(preset.to_owned()))
                        {
                            changed = true;
                        }
                    }
                }
                has_prev = true;
            }
            Annotation::Sticker { sticker, .. } => {
                if has_prev {
                    capsule_divider(ui);
                }
                for id in registry::STICKERS {
                    let active = sticker == id;
                    if sticker_choice_button(ui, id, active).clicked()
                        && editor.set_selected_sticker(id)
                    {
                        changed = true;
                    }
                }
                has_prev = true;
            }
            _ => {}
        }

        // 叠放层级（Z 序）调整：上移一层 / 下移一层 / 置顶 / 置底
        if editor.len() >= 2 {
            if has_prev {
                capsule_divider(ui);
            }
            for (op, label_key) in [
                (ZOrderOp::BringToFront, "preview.style.bring_to_front"),
                (ZOrderOp::BringForward, "preview.style.bring_forward"),
                (ZOrderOp::SendBackward, "preview.style.send_backward"),
                (ZOrderOp::SendToBack, "preview.style.send_to_back"),
            ] {
                if design::choice(ui, &crate::i18n::t(label_key), false, None).clicked()
                    && editor.reorder_selected(op)
                {
                    changed = true;
                }
            }
        }
    });
    changed
}

fn tool_style_panel_ui(ui: &mut Ui, editor: &mut AnnotationEditor) -> bool {
    let mut changed = false;
    let tool = editor.tool;
    let mut has_prev = false;
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = Vec2::new(
            if ui.available_width() < 560.0 {
                4.0
            } else {
                5.0
            },
            4.0,
        );
        // 合并工具的模式切换。
        let modes: Vec<ToolMode> = tool.modes().iter().map(|entry| entry.mode).collect();
        if !modes.is_empty() {
            for mode in modes {
                let response = design::choice(ui, &mode_title(mode), editor.mode == mode, None);
                if response.clicked() {
                    editor.set_mode(mode);
                    changed = true;
                }
            }
            has_prev = true;
        }

        if tool_uses_color(tool) {
            if has_prev {
                capsule_divider(ui);
            }
            let color_prefix = crate::i18n::t("preview.style.color");
            for preset in registry::STYLE_COLORS {
                let selected = editor.style.color.eq_ignore_ascii_case(preset);
                if color_swatch(ui, preset, selected, &color_prefix).clicked() {
                    editor.style.color = preset.to_owned();
                    editor.custom_color_open = false;
                    editor.custom_color_dragging = false;
                    editor.mark_dirty();
                    changed = true;
                }
            }
            let current_color = editor.style.color.clone();
            let trigger = custom_color_trigger(ui, &current_color, editor.custom_color_open);
            if trigger.clicked() {
                editor.custom_color_open = !editor.custom_color_open;
                if !editor.custom_color_open {
                    editor.custom_color_dragging = false;
                }
                editor.custom_color_input = current_color.clone();
                editor.mark_dirty();
            }
            let update = custom_color_popover(
                ui,
                trigger.rect,
                &current_color,
                &mut editor.custom_color_input,
                &mut editor.custom_color_open,
                editor.custom_color_dragging,
            );
            editor.custom_color_dragging = update.dragging;
            if let Some(hex) = update.color {
                if !editor.style.color.eq_ignore_ascii_case(&hex) {
                    editor.style.color = hex;
                    editor.mark_dirty();
                    changed = true;
                }
            }
            has_prev = true;
        }

        if tool_uses_width(tool) {
            if has_prev {
                capsule_divider(ui);
            }
            let effective_width = editor.style.width_value().unwrap_or(3.0);
            for width in registry::STYLE_WIDTHS {
                let selected = (effective_width - width).abs() < f64::EPSILON;
                if design::line_weight(ui, &width_label(width), selected, width as f32).clicked() {
                    editor.style.width = Some(width);
                    editor.mark_dirty();
                    changed = true;
                }
            }
            has_prev = true;
        }

        if matches!(tool, ToolId::Arrow) && editor.mode == ToolMode::Arrow {
            if has_prev {
                capsule_divider(ui);
            }
            if design::choice(
                ui,
                &crate::i18n::t("preview.style.bidirectional"),
                editor.arrow_bidirectional,
                None,
            )
            .clicked()
            {
                editor.arrow_bidirectional = !editor.arrow_bidirectional;
                editor.mark_dirty();
                changed = true;
            }
            has_prev = true;
        }

        if matches!(tool, ToolId::Rect | ToolId::Ellipse) {
            if has_prev {
                capsule_divider(ui);
            }
            if design::choice(
                ui,
                &crate::i18n::t("preview.style.outline"),
                !editor.rect_filled,
                None,
            )
            .clicked()
            {
                editor.rect_filled = false;
                editor.mark_dirty();
                changed = true;
            }
            if design::choice(
                ui,
                &crate::i18n::t("preview.style.filled"),
                editor.rect_filled,
                None,
            )
            .clicked()
            {
                editor.rect_filled = true;
                editor.mark_dirty();
                changed = true;
            }
            has_prev = true;
        }

        if (matches!(tool, ToolId::Rect | ToolId::Ellipse) && !editor.rect_filled)
            || (tool == ToolId::Arrow && editor.mode == ToolMode::Line)
        {
            if has_prev {
                capsule_divider(ui);
            }
            if design::choice(
                ui,
                &crate::i18n::t("preview.style.dashed"),
                editor.shape_dashed,
                None,
            )
            .clicked()
            {
                editor.shape_dashed = !editor.shape_dashed;
                editor.mark_dirty();
                changed = true;
            }
            has_prev = true;
        }

        if tool == ToolId::Rect {
            if has_prev {
                capsule_divider(ui);
            }
            let mut radius = editor.rect_corner_radius;
            if ui
                .add(
                    egui::Slider::new(&mut radius, 0.0..=64.0)
                        .step_by(1.0)
                        .text(crate::i18n::t("preview.style.corner_radius")),
                )
                .changed()
            {
                editor.rect_corner_radius =
                    radius.clamp(0.0, crate::annotate::MAX_RECT_CORNER_RADIUS);
                editor.mark_dirty();
                changed = true;
            }
            has_prev = true;
        }

        if tool_uses_text_size(tool) {
            if has_prev {
                capsule_divider(ui);
            }
            for size in registry::STYLE_TEXT_SIZES {
                let selected = (editor.style.text_size_value() - size).abs() < f64::EPSILON;
                if design::choice(ui, &text_size_label(size), selected, None).clicked() {
                    editor.style.text_size = Some(size);
                    editor.mark_dirty();
                    changed = true;
                }
            }
            let mut continuous = editor.style.text_size_value().round().clamp(10.0, 96.0);
            if ui
                .add(
                    egui::DragValue::new(&mut continuous)
                        .range(10.0..=96.0)
                        .speed(0.5)
                        .suffix("px"),
                )
                .changed()
            {
                editor.style.text_size = Some(continuous);
                editor.mark_dirty();
                changed = true;
            }
            has_prev = true;
        }

        if tool == ToolId::Text {
            if has_prev {
                capsule_divider(ui);
            }
            if design::choice(
                ui,
                &crate::i18n::t("preview.style.text_bg"),
                editor.text_background,
                None,
            )
            .clicked()
            {
                editor.text_background = !editor.text_background;
                editor.mark_dirty();
                changed = true;
            }
            if design::choice(
                ui,
                &crate::i18n::t("preview.style.text_stroke"),
                editor.text_stroke,
                None,
            )
            .clicked()
            {
                editor.text_stroke = !editor.text_stroke;
                editor.mark_dirty();
                changed = true;
            }
            if design::choice(
                ui,
                &crate::i18n::t("preview.style.text_shadow"),
                editor.text_shadow,
                None,
            )
            .clicked()
            {
                editor.text_shadow = !editor.text_shadow;
                editor.mark_dirty();
                changed = true;
            }
            has_prev = true;
        }

        match tool {
            ToolId::Mosaic => {
                if has_prev {
                    capsule_divider(ui);
                }
                if matches!(editor.mode, ToolMode::Blur | ToolMode::BlurBrush) {
                    let mut sigma = editor.blur_sigma;
                    if ui
                        .add(
                            egui::Slider::new(&mut sigma, 3.0..=48.0)
                                .text(crate::i18n::t("preview.tool.blur")),
                        )
                        .changed()
                    {
                        editor.blur_sigma = sigma;
                        editor.mark_dirty();
                        changed = true;
                    }
                } else {
                    let mut block = editor.block;
                    if ui
                        .add(
                            egui::Slider::new(&mut block, 4..=36)
                                .text(crate::i18n::t("preview.tool.mosaic")),
                        )
                        .changed()
                    {
                        editor.block = block;
                        editor.mark_dirty();
                        changed = true;
                    }
                }
                if matches!(editor.mode, ToolMode::MosaicBrush | ToolMode::BlurBrush) {
                    let mut radius = editor.brush_radius;
                    if ui
                        .add(
                            egui::Slider::new(
                                &mut radius,
                                crate::annotate::MIN_BRUSH_RADIUS
                                    ..=crate::annotate::MAX_BRUSH_RADIUS,
                            )
                            .step_by(1.0)
                            .text(crate::i18n::t("preview.style.brush_radius")),
                        )
                        .changed()
                    {
                        editor.brush_radius = radius.clamp(
                            crate::annotate::MIN_BRUSH_RADIUS,
                            crate::annotate::MAX_BRUSH_RADIUS,
                        );
                        editor.mark_dirty();
                        changed = true;
                    }
                }
            }
            ToolId::Number => {
                if has_prev {
                    capsule_divider(ui);
                }
                let palette = Palette::from_ui(ui);
                ui.label(
                    RichText::new(format!("#{}", editor.next_number()))
                        .monospace()
                        .size(12.5)
                        .color(palette.muted),
                );
                let mut start = editor.style.number_start;
                if ui
                    .add(egui::DragValue::new(&mut start).range(1..=999).speed(1))
                    .on_hover_text(crate::i18n::t("preview.style.number"))
                    .changed()
                {
                    editor.set_number_start(start);
                    changed = true;
                }
            }
            ToolId::Spotlight => {
                if has_prev {
                    capsule_divider(ui);
                }
                let mut dim = editor.spotlight_dim;
                if ui
                    .add(
                        egui::Slider::new(&mut dim, 0.15..=0.9)
                            .text(crate::i18n::t("preview.style.dim")),
                    )
                    .changed()
                {
                    editor.spotlight_dim = dim;
                    editor.mark_dirty();
                    changed = true;
                }
            }
            ToolId::Magnifier => {
                if has_prev {
                    capsule_divider(ui);
                }
                let mut zoom = editor.magnifier_zoom;
                if ui
                    .add(
                        egui::Slider::new(
                            &mut zoom,
                            crate::annotate::MIN_MAGNIFIER_ZOOM
                                ..=crate::annotate::MAX_MAGNIFIER_ZOOM,
                        )
                        .text(crate::i18n::t("preview.style.zoom")),
                    )
                    .changed()
                {
                    editor.magnifier_zoom = zoom;
                    editor.mark_dirty();
                    changed = true;
                }
            }
            ToolId::Erase => {
                if has_prev {
                    capsule_divider(ui);
                }
                let mut auto = editor.erase_fill.is_none();
                if ui
                    .checkbox(&mut auto, crate::i18n::t("preview.style.erase_auto"))
                    .on_hover_text(crate::i18n::t("preview.style.erase_auto_title"))
                    .changed()
                {
                    editor.erase_fill = if auto {
                        None
                    } else {
                        Some(editor.style.color.clone())
                    };
                    editor.mark_dirty();
                    changed = true;
                }
                if !auto {
                    let fill_prefix = crate::i18n::t("preview.style.erase_fill");
                    for preset in registry::STYLE_COLORS {
                        let selected = editor
                            .erase_fill
                            .as_deref()
                            .is_some_and(|fill| fill.eq_ignore_ascii_case(preset));
                        if color_swatch(ui, preset, selected, &fill_prefix).clicked() {
                            editor.erase_fill = Some(preset.to_owned());
                            editor.mark_dirty();
                            changed = true;
                        }
                    }
                }
            }
            ToolId::Sticker => {
                if has_prev {
                    capsule_divider(ui);
                }
                for (index, id) in registry::STICKERS.iter().enumerate() {
                    let selected = editor.sticker == index;
                    if sticker_choice_button(ui, id, selected).clicked() {
                        editor.sticker = index;
                        editor.mark_dirty();
                        changed = true;
                    }
                }
                capsule_divider(ui);
                for size in STICKER_SIZES {
                    let selected = (editor.sticker_size - size).abs() < f64::EPSILON;
                    let label = crate::i18n::tp(
                        "preview.style.option_title",
                        &[
                            ("label", &crate::i18n::t("preview.style.sticker_size")),
                            ("value", &format!("{size:.0}px")),
                        ],
                    );
                    if design::choice(ui, &label, selected, None).clicked() {
                        editor.sticker_size = size;
                        editor.mark_dirty();
                        changed = true;
                    }
                }
            }
            _ => {}
        }
    });
    changed
}

fn annotation_color(op: &Annotation) -> Option<&str> {
    match op {
        Annotation::Arrow { color, .. }
        | Annotation::Line { color, .. }
        | Annotation::Rect { color, .. }
        | Annotation::Ellipse { color, .. }
        | Annotation::Highlighter { color, .. }
        | Annotation::Pen { color, .. }
        | Annotation::Text { color, .. }
        | Annotation::Number { color, .. }
        | Annotation::Bubble { color, .. }
        | Annotation::Magnifier { color, .. }
        | Annotation::Ruler { color, .. } => Some(color.as_str()),
        _ => None,
    }
}

fn annotation_stroke_width(op: &Annotation) -> Option<Option<f64>> {
    match op {
        Annotation::Arrow { stroke_width, .. }
        | Annotation::Line { stroke_width, .. }
        | Annotation::Rect { stroke_width, .. }
        | Annotation::Ellipse { stroke_width, .. }
        | Annotation::Highlighter { stroke_width, .. }
        | Annotation::Pen { stroke_width, .. } => Some(*stroke_width),
        _ => None,
    }
}

fn annotation_text_size(op: &Annotation) -> Option<f64> {
    match op {
        Annotation::Text { size, .. }
        | Annotation::Number { size, .. }
        | Annotation::Bubble { size, .. } => Some(*size),
        _ => None,
    }
}

fn width_label(width: f64) -> String {
    match width {
        2.0 => crate::i18n::t("preview.style.width_thin"),
        3.0 => crate::i18n::t("preview.style.width_normal"),
        _ => crate::i18n::t("preview.style.width_thick"),
    }
}

fn text_size_label(size: f64) -> String {
    match size {
        14.0 => crate::i18n::t("preview.style.text_small"),
        22.0 => crate::i18n::t("preview.style.text_medium"),
        _ => crate::i18n::t("preview.style.text_large"),
    }
}

/// 模式按钮的无障碍名用带快捷键的标题，和工具按钮的短标签区分开。
fn mode_title(mode: ToolMode) -> String {
    crate::i18n::t(match mode {
        ToolMode::Arrow => "preview.tool.arrow_title",
        ToolMode::Line => "preview.tool.line_title",
        ToolMode::Highlighter => "preview.tool.highlighter_title",
        ToolMode::Pen => "preview.tool.pen_title",
        ToolMode::Mosaic => "preview.tool.mosaic_title",
        ToolMode::MosaicBrush => "preview.tool.mosaic_brush",
        ToolMode::Blur => "preview.tool.blur_title",
        ToolMode::BlurBrush => "preview.tool.blur_brush",
    })
}

fn tool_uses_color(tool: ToolId) -> bool {
    matches!(
        tool,
        ToolId::Arrow
            | ToolId::Rect
            | ToolId::Ellipse
            | ToolId::Highlighter
            | ToolId::Text
            | ToolId::Number
            | ToolId::Bubble
            | ToolId::Magnifier
            | ToolId::Ruler
    )
}

fn tool_uses_width(tool: ToolId) -> bool {
    matches!(
        tool,
        ToolId::Arrow | ToolId::Rect | ToolId::Ellipse | ToolId::Highlighter
    )
}

fn tool_uses_text_size(tool: ToolId) -> bool {
    matches!(tool, ToolId::Text | ToolId::Number | ToolId::Bubble)
}

/// 画面上的提示条/状态文本，返回 `Response` 以便设置焦点或读屏。
pub fn note_label(ui: &mut Ui, text: &str, error: bool) -> Response {
    let palette = Palette::from_ui(ui);
    let color = if error { palette.danger } else { palette.muted };
    ui.add(egui::Label::new(RichText::new(text).color(color)).wrap())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spotlight_union_complement_never_overlaps_highlights_and_covers_exterior() {
        let clip = Rect::from_min_max(Pos2::new(0.0, 0.0), Pos2::new(200.0, 100.0));
        let s1 = Rect::from_min_max(Pos2::new(20.0, 20.0), Pos2::new(60.0, 60.0));
        let s2 = Rect::from_min_max(Pos2::new(120.0, 30.0), Pos2::new(170.0, 80.0));
        let dimmed = spotlight_dim_rects(clip, &[s1, s2]);
        assert!(!dimmed.is_empty());
        let mut dimmed_area = 0.0f32;
        for r in &dimmed {
            assert!(
                !r.intersect(s1).is_positive(),
                "dim rect {r:?} must not overlap spotlight 1 {s1:?}"
            );
            assert!(
                !r.intersect(s2).is_positive(),
                "dim rect {r:?} must not overlap spotlight 2 {s2:?}"
            );
            dimmed_area += r.area();
        }
        let expected_area = clip.area() - s1.area() - s2.area();
        assert!(
            (dimmed_area - expected_area).abs() < 1.0,
            "dimmed_area={dimmed_area} expected={expected_area}"
        );
    }

    #[test]
    fn faint_preserves_alpha_via_multiplicative_blend() {
        let half_blue = color("#2563eb80");
        assert_eq!(half_blue.a(), 0x80);
        assert_eq!(faint(half_blue, 255).a(), 0x80);
        let preview_blue = faint(half_blue, 190);
        assert!(preview_blue.a() < 0x80 && preview_blue.a() > 0);
    }
}
