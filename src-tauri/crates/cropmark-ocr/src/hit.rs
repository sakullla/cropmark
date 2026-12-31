use std::cmp::Ordering;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TextSpan {
    pub text: String,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// 整图旋转候选(R11):低置信重试时按此旋转图像,结果坐标用同一变换逆回原图。
/// 变体与 `image::imageops` 的 rotate 函数一一对应,坐标映射必须与像素映射一致。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Orientation {
    Identity,
    Rotate90,
    Rotate270,
    Rotate180,
}

impl Orientation {
    /// ADR-9 重试顺序:原图(逐行角度纠正) → 90° 顺时针 → 90° 逆时针 → 180°。
    pub const RETRY_ORDER: [Self; 4] = [
        Self::Identity,
        Self::Rotate90,
        Self::Rotate270,
        Self::Rotate180,
    ];

    /// 旋转后的图像尺寸;90°/270° 交换宽高。生产路径由 imageops 决定实际尺寸,
    /// 这里供坐标映射测试核对两者一致。
    #[cfg(test)]
    pub fn rotated_size(self, width: u32, height: u32) -> (u32, u32) {
        match self {
            Self::Identity | Self::Rotate180 => (width, height),
            Self::Rotate90 | Self::Rotate270 => (height, width),
        }
    }

    /// 把旋转图上的点(边界坐标,与像素边一致)逆变换回原图坐标。
    pub fn map_point(self, x: f64, y: f64, frame_width: f64, frame_height: f64) -> (f64, f64) {
        match self {
            Self::Identity => (x, y),
            Self::Rotate90 => (y, frame_height - x),
            Self::Rotate270 => (frame_width - y, x),
            Self::Rotate180 => (frame_width - x, frame_height - y),
        }
    }

    /// 把旋转图上的 AABB 逆变换回原图 AABB;90°/270° 时宽高互换。
    pub fn map_bounds(
        self,
        x: f64,
        y: f64,
        width: f64,
        height: f64,
        frame_width: f64,
        frame_height: f64,
    ) -> (f64, f64, f64, f64) {
        let (x0, y0) = self.map_point(x, y, frame_width, frame_height);
        let (x1, y1) = self.map_point(x + width, y + height, frame_width, frame_height);
        let left = x0.min(x1);
        let top = y0.min(y1);
        (left, top, (x1 - x0).abs(), (y1 - y0).abs())
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl Rect {
    #[cfg(test)]
    pub fn from_points(a: (f64, f64), b: (f64, f64)) -> Self {
        let x = a.0.min(b.0);
        let y = a.1.min(b.1);
        Self {
            x,
            y,
            width: (a.0 - b.0).abs(),
            height: (a.1 - b.1).abs(),
        }
    }

    pub fn normalized(self) -> (f64, f64, f64, f64) {
        let x0 = self.x.min(self.x + self.width);
        let y0 = self.y.min(self.y + self.height);
        let x1 = self.x.max(self.x + self.width);
        let y1 = self.y.max(self.y + self.height);
        (x0, y0, x1, y1)
    }
}

impl TextSpan {
    /// 旋转候选的识别结果:保持文本,坐标按所用旋转逆变换回原图(R11)。
    pub fn mapped_from(
        self,
        orientation: Orientation,
        frame_width: f64,
        frame_height: f64,
    ) -> Self {
        if orientation == Orientation::Identity {
            return self;
        }
        let (x, y, width, height) = orientation.map_bounds(
            self.x,
            self.y,
            self.width,
            self.height,
            frame_width,
            frame_height,
        );
        Self {
            text: self.text,
            x,
            y,
            width,
            height,
        }
    }

    pub fn area(&self) -> f64 {
        self.width.max(0.0) * self.height.max(0.0)
    }

    pub fn center(&self) -> (f64, f64) {
        (self.x + self.width / 2.0, self.y + self.height / 2.0)
    }

    pub fn contains(&self, x: f64, y: f64) -> bool {
        x >= self.x && x <= self.x + self.width && y >= self.y && y <= self.y + self.height
    }

    pub fn intersects(&self, rect: Rect) -> bool {
        let (x0, y0, x1, y1) = rect.normalized();
        self.x < x1 && self.x + self.width > x0 && self.y < y1 && self.y + self.height > y0
    }
}

pub fn aabb(points: &[(f64, f64)]) -> Option<(f64, f64, f64, f64)> {
    let mut iter = points.iter();
    let first = iter.next()?;
    let mut min_x = first.0;
    let mut min_y = first.1;
    let mut max_x = first.0;
    let mut max_y = first.1;
    for &(x, y) in iter {
        min_x = min_x.min(x);
        min_y = min_y.min(y);
        max_x = max_x.max(x);
        max_y = max_y.max(y);
    }
    Some((
        min_x,
        min_y,
        (max_x - min_x).max(1.0),
        (max_y - min_y).max(1.0),
    ))
}

pub fn expand_for_selection(spans: &[TextSpan]) -> Vec<TextSpan> {
    let mut out = Vec::new();
    for span in spans {
        // R11:90° 旋转截图映射回来的竖排文本块整块可选;按横排拆 token 会与预览位置错位。
        if span.height > span.width {
            out.push(span.clone());
            continue;
        }
        out.extend(tokenize_span(span));
    }
    out
}

pub fn tokenize_span(span: &TextSpan) -> Vec<TextSpan> {
    let tokens = tokenize(&span.text);
    if tokens.len() <= 1 {
        return vec![span.clone()];
    }
    let total: f64 = tokens.iter().map(|token| token_weight(token)).sum();
    if total <= 0.0 {
        return vec![span.clone()];
    }
    let mut x = span.x;
    tokens
        .into_iter()
        .map(|text| {
            let width = (span.width * token_weight(&text) / total).max(1.0);
            let next = TextSpan {
                text,
                x,
                y: span.y,
                width,
                height: span.height,
            };
            x += width;
            next
        })
        .collect()
}

pub fn tokenize(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut ascii_run: Option<bool> = None;
    for ch in text.chars() {
        if ch.is_whitespace() {
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
            ascii_run = None;
            continue;
        }
        let ascii = ch.is_ascii();
        if ascii_run.is_some_and(|prev| prev != ascii) && !cur.is_empty() {
            out.push(std::mem::take(&mut cur));
        }
        cur.push(ch);
        ascii_run = Some(ascii);
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn token_weight(text: &str) -> f64 {
    text.chars()
        .map(|ch| if ch.is_ascii() { 0.55 } else { 1.0 })
        .sum::<f64>()
        .max(0.55)
}

pub fn hit_point(spans: &[TextSpan], x: f64, y: f64) -> Option<usize> {
    spans
        .iter()
        .enumerate()
        .filter(|(_, span)| !span.text.trim().is_empty() && span.contains(x, y))
        .min_by(|a, b| area_cmp(a.1.area(), b.1.area()).then_with(|| a.0.cmp(&b.0)))
        .map(|(index, _)| index)
}

pub fn hit_rect(spans: &[TextSpan], rect: Rect) -> Vec<usize> {
    let mut hits: Vec<usize> = spans
        .iter()
        .enumerate()
        .filter(|(_, span)| !span.text.trim().is_empty() && span.intersects(rect))
        .map(|(index, _)| index)
        .collect();
    hits.sort_by(|&a, &b| reading_order(&spans[a], &spans[b]).then_with(|| a.cmp(&b)));
    hits
}

pub fn all_indices(spans: &[TextSpan]) -> Vec<usize> {
    let mut hits: Vec<usize> = spans
        .iter()
        .enumerate()
        .filter(|(_, span)| !span.text.trim().is_empty())
        .map(|(index, _)| index)
        .collect();
    hits.sort_by(|&a, &b| reading_order(&spans[a], &spans[b]).then_with(|| a.cmp(&b)));
    hits
}

/// 按阅读顺序归组后的单行/段落文本及其精确归属的 `TextSpan` 下标。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OcrLine {
    pub text: String,
    pub span_indices: Vec<usize>,
}

/// 将指定下标的文本块按阅读顺序归组为视觉行，并保留每行精确的 `span_indices`。
pub fn group_lines_for(spans: &[TextSpan], indices: &[usize]) -> Vec<OcrLine> {
    if indices.is_empty() {
        return Vec::new();
    }
    let mut ordered = indices.to_vec();
    ordered.sort_by(|&a, &b| match (spans.get(a), spans.get(b)) {
        (Some(left), Some(right)) => reading_order(left, right).then_with(|| a.cmp(&b)),
        _ => a.cmp(&b),
    });
    ordered.dedup();
    let mut lines: Vec<Vec<usize>> = Vec::new();
    for index in ordered {
        let Some(span) = spans.get(index) else {
            continue;
        };
        if span.text.trim().is_empty() {
            continue;
        }
        if let Some(line) = lines.last_mut() {
            if same_line(&spans[*line.last().expect("line not empty")], span) {
                line.push(index);
                continue;
            }
        }
        lines.push(vec![index]);
    }
    lines
        .into_iter()
        .filter_map(|line| {
            let text = join_line(spans, &line);
            (!text.trim().is_empty()).then_some(OcrLine {
                text,
                span_indices: line,
            })
        })
        .collect()
}

/// 将全部非空文本块按阅读顺序归组为视觉行。
pub fn group_lines(spans: &[TextSpan]) -> Vec<OcrLine> {
    group_lines_for(spans, &all_indices(spans))
}

/// 构造单行拼接文本以及每个 `TextSpan` 在该行中的字符下标区间 `(span_idx, start_char, end_char)`，
/// 供离线敏感信息子串精确定位到对应像素框。
pub fn line_span_char_ranges(
    spans: &[TextSpan],
    span_indices: &[usize],
) -> (String, Vec<(usize, usize, usize)>) {
    let mut out = String::new();
    let mut ranges = Vec::with_capacity(span_indices.len());
    let mut char_cursor = 0usize;
    for (offset, &index) in span_indices.iter().enumerate() {
        let Some(span) = spans.get(index) else {
            continue;
        };
        let trimmed = span.text.trim();
        if trimmed.is_empty() {
            continue;
        }
        if offset > 0 {
            if let Some(&prev_idx) = span_indices.get(offset - 1) {
                let prev = &spans[prev_idx];
                let gap = span.x - (prev.x + prev.width);
                if needs_space(prev, span, gap) {
                    out.push(' ');
                    char_cursor += 1;
                }
            }
        }
        let start = char_cursor;
        out.push_str(trimmed);
        char_cursor += trimmed.chars().count();
        ranges.push((index, start, char_cursor));
    }
    (out, ranges)
}

pub fn join_spans(spans: &[TextSpan], indices: &[usize]) -> String {
    group_lines_for(spans, indices)
        .into_iter()
        .map(|line| line.text)
        .collect::<Vec<_>>()
        .join("\n")
}

/// 基于 OCR 文本块空间横坐标自动识别多列表格并导出为制表符分隔文本（TSV），
/// 可直接粘贴进 Excel / Numbers / 飞书表格 / Notion。
/// 仅当至少存在 2 行多列结构时返回 `Some(tsv)`，普通段落文本返回 `None`。
pub fn format_spans_as_tsv(spans: &[TextSpan]) -> Option<String> {
    let lines = group_lines(spans);
    if lines.len() < 2 {
        return None;
    }

    #[derive(Clone)]
    struct Cell {
        x0: f64,
        x1: f64,
        text: String,
    }

    let mut rows: Vec<Vec<Cell>> = Vec::with_capacity(lines.len());
    let mut multi_col_rows = 0usize;
    let mut total_line_height = 0.0f64;
    let mut height_samples = 0usize;

    for line in &lines {
        let mut cells: Vec<Cell> = Vec::new();
        for &idx in &line.span_indices {
            let Some(span) = spans.get(idx) else {
                continue;
            };
            let trimmed = span.text.trim();
            if trimmed.is_empty() {
                continue;
            }
            let h = span.height.max(8.0);
            total_line_height += h;
            height_samples += 1;

            if let Some(last) = cells.last_mut() {
                let gap = span.x - last.x1;
                // 列间距阈值：大于行高的 1.15 倍或 22px 视为新列，否则归入同一单元格。
                let col_gap = (h * 1.15).max(22.0);
                if gap < col_gap {
                    if needs_space(
                        &TextSpan {
                            text: last.text.clone(),
                            x: last.x0,
                            y: span.y,
                            width: (last.x1 - last.x0).max(1.0),
                            height: h,
                        },
                        span,
                        gap,
                    ) {
                        last.text.push(' ');
                    }
                    last.text.push_str(trimmed);
                    last.x1 = last.x1.max(span.x + span.width);
                    continue;
                }
            }
            cells.push(Cell {
                x0: span.x,
                x1: span.x + span.width,
                text: trimmed.replace(['\t', '\r', '\n'], " "),
            });
        }
        if !cells.is_empty() {
            if cells.len() >= 2 {
                multi_col_rows += 1;
            }
            rows.push(cells);
        }
    }

    if multi_col_rows < 2 {
        return None;
    }

    let avg_h = if height_samples > 0 {
        (total_line_height / height_samples as f64).max(10.0)
    } else {
        16.0
    };
    let merge_tol = (avg_h * 1.1).max(18.0);

    // 聚类列左边界锚点（容忍列内微弱偏移），用于稀疏行精确补齐空列。
    let mut xs: Vec<f64> = rows
        .iter()
        .flat_map(|row| row.iter().map(|c| c.x0))
        .collect();
    xs.sort_by(|a, b| a.partial_cmp(b).unwrap_or(Ordering::Equal));

    let mut anchors: Vec<f64> = Vec::new();
    let mut cluster_sum = 0.0f64;
    let mut cluster_count = 0usize;
    let mut cluster_start = 0.0f64;
    for x in xs {
        if cluster_count == 0 {
            cluster_start = x;
            cluster_sum = x;
            cluster_count = 1;
        } else if x - cluster_start <= merge_tol {
            cluster_sum += x;
            cluster_count += 1;
        } else {
            anchors.push(cluster_sum / cluster_count as f64);
            cluster_start = x;
            cluster_sum = x;
            cluster_count = 1;
        }
    }
    if cluster_count > 0 {
        anchors.push(cluster_sum / cluster_count as f64);
    }
    if anchors.len() < 2 {
        return None;
    }

    let mut out_lines = Vec::with_capacity(rows.len());
    for row in rows {
        let mut cols = vec![String::new(); anchors.len()];
        let mut min_col = 0usize;
        for cell in row {
            // 为单元格选取最近的列锚点且不回退到前一个已填充列左侧。
            let mut best_col = min_col;
            let mut best_dist = f64::INFINITY;
            for (c_idx, &anchor) in anchors.iter().enumerate().skip(min_col) {
                let dist = (cell.x0 - anchor).abs();
                if dist < best_dist {
                    best_dist = dist;
                    best_col = c_idx;
                }
            }
            if !cols[best_col].is_empty() {
                cols[best_col].push(' ');
            }
            cols[best_col].push_str(&cell.text);
            min_col = best_col.min(anchors.len() - 1);
        }
        while cols.last().is_some_and(|c| c.is_empty()) {
            cols.pop();
        }
        out_lines.push(cols.join("\t"));
    }
    let tsv = out_lines.join("\n");
    (!tsv.trim().is_empty()).then_some(tsv)
}

/// 智能合并硬断行（段落重排）：依据行距、左缩进、列表前缀与句末标点将同一自然段合并，
/// 并在中英文混排与代码片段中保持合理空格与段落结构。
pub fn group_paragraphs_for(spans: &[TextSpan], indices: &[usize]) -> Vec<OcrLine> {
    let lines = group_lines_for(spans, indices);
    if lines.len() <= 1 {
        return lines;
    }

    struct LineGeom {
        min_x: f64,
        max_x: f64,
        top_y: f64,
        bottom_y: f64,
        avg_h: f64,
    }

    let geoms: Vec<LineGeom> = lines
        .iter()
        .map(|line| {
            let mut min_x = f64::INFINITY;
            let mut max_x = f64::NEG_INFINITY;
            let mut top_y = f64::INFINITY;
            let mut bottom_y = f64::NEG_INFINITY;
            let mut sum_h = 0.0;
            let mut count = 0usize;
            for &idx in &line.span_indices {
                let s = &spans[idx];
                min_x = min_x.min(s.x);
                max_x = max_x.max(s.x + s.width);
                top_y = top_y.min(s.y);
                bottom_y = bottom_y.max(s.y + s.height);
                sum_h += s.height.max(1.0);
                count += 1;
            }
            LineGeom {
                min_x,
                max_x,
                top_y,
                bottom_y,
                avg_h: if count > 0 {
                    sum_h / count as f64
                } else {
                    16.0
                },
            }
        })
        .collect();

    let max_width = geoms
        .iter()
        .map(|g| (g.max_x - g.min_x).max(0.0))
        .fold(0.0_f64, f64::max);

    let mut paragraphs: Vec<OcrLine> = Vec::with_capacity(lines.len());
    for (i, line) in lines.into_iter().enumerate() {
        if i == 0 {
            paragraphs.push(line);
            continue;
        }
        let prev_geom = &geoms[i - 1];
        let curr_geom = &geoms[i];
        let prev_para = paragraphs.last_mut().expect("non-empty paragraphs");
        if should_merge_into_paragraph(
            &prev_para.text,
            &line.text,
            prev_geom.min_x,
            prev_geom.max_x - prev_geom.min_x,
            prev_geom.bottom_y,
            prev_geom.avg_h,
            curr_geom.min_x,
            curr_geom.top_y,
            curr_geom.avg_h,
            max_width,
        ) {
            append_merged_line(&mut prev_para.text, &line.text);
            prev_para.span_indices.extend(line.span_indices);
        } else {
            paragraphs.push(line);
        }
    }
    paragraphs
}

pub fn group_paragraphs(spans: &[TextSpan]) -> Vec<OcrLine> {
    group_paragraphs_for(spans, &all_indices(spans))
}

pub fn join_paragraphs(spans: &[TextSpan], indices: &[usize]) -> String {
    group_paragraphs_for(spans, indices)
        .into_iter()
        .map(|para| para.text)
        .collect::<Vec<_>>()
        .join("\n")
}

#[allow(clippy::too_many_arguments)]
fn should_merge_into_paragraph(
    prev_text: &str,
    next_text: &str,
    prev_min_x: f64,
    prev_width: f64,
    prev_bottom_y: f64,
    prev_avg_h: f64,
    next_min_x: f64,
    next_top_y: f64,
    next_avg_h: f64,
    max_width: f64,
) -> bool {
    let base_h = prev_avg_h.max(next_avg_h).max(8.0);
    let v_gap = next_top_y - prev_bottom_y;
    // 明显段间距或空行：保留换行。
    if v_gap > base_h * 0.85 {
        return false;
    }
    // 列表项、编号项或标题前缀：保留独立行。
    if starts_like_list_or_heading(next_text) {
        return false;
    }
    // 明显新段落首行缩进或代码块缩进突变：保留换行。
    if (next_min_x - prev_min_x) > base_h * 1.4 {
        return false;
    }
    // 代码/键值对特征行（如以 `{` `}` `;` 结尾或显著缩进）不强行揉合。
    let prev_trimmed = prev_text.trim_end();
    if prev_trimmed.ends_with('{') || prev_trimmed.ends_with('}') || prev_trimmed.ends_with(';') {
        return false;
    }
    // 前行明显短于典型行宽且以强句末标点结尾，视为自然段结束。
    let short_line = max_width > 0.0 && prev_width < max_width * 0.72;
    !(short_line && ends_with_sentence_break(prev_trimmed))
}

fn starts_like_list_or_heading(text: &str) -> bool {
    let t = text.trim_start();
    if t.starts_with("- ")
        || t.starts_with("* ")
        || t.starts_with("• ")
        || t.starts_with("· ")
        || t.starts_with("# ")
        || t.starts_with("## ")
        || t.starts_with("### ")
        || t.starts_with("[ ] ")
        || t.starts_with("[x] ")
        || t.starts_with("[X] ")
    {
        return true;
    }
    // 数字编号列表：如 `1. `, `2) `, `1、`
    let digits = t.bytes().take_while(|b| b.is_ascii_digit()).count();
    if (1..=3).contains(&digits) {
        let rest = &t[digits..];
        if rest.starts_with(". ")
            || rest.starts_with(") ")
            || rest.starts_with('、')
            || rest.starts_with('．')
        {
            return true;
        }
    }
    false
}

fn ends_with_sentence_break(text: &str) -> bool {
    matches!(
        text.chars().last(),
        Some('.' | '!' | '?' | '。' | '！' | '？' | ':' | '：')
    )
}

fn append_merged_line(dst: &mut String, next: &str) {
    let next = next.trim();
    if next.is_empty() {
        return;
    }
    let dst_trimmed = dst.trim_end();
    // 英文连字符断词：`hyphen-\nated` -> `hyphenated`
    if let Some(without_hyphen) = dst_trimmed.strip_suffix('-') {
        let prev_is_alpha = without_hyphen
            .chars()
            .last()
            .is_some_and(|c| c.is_ascii_alphabetic());
        let next_is_lower = next
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_lowercase());
        if prev_is_alpha && next_is_lower {
            dst.truncate(without_hyphen.len());
            dst.push_str(next);
            return;
        }
    }
    let prev_last = dst_trimmed.chars().last();
    let next_first = next.chars().next();
    let insert_space = match (prev_last, next_first) {
        (Some(p), Some(n)) => {
            if p.is_whitespace() {
                false
            } else if p.is_ascii() || n.is_ascii() {
                // 中英混排或英文跨行补一个空格，避免单词黏连；CJK 标点后无需额外空格。
                !matches!(p, '（' | '【' | '《' | '「' | '『' | '“' | '‘' | '(' | '[')
                    && !matches!(n, '）' | '】' | '》' | '」' | '』' | '”' | '’' | '，' | '。' | '、' | '；' | '：' | ')' | ']' | ',' | '.' | ';' | ':')
            } else {
                // 纯 CJK 连续折行不插空格。
                false
            }
        }
        _ => false,
    };
    if insert_space {
        dst.push(' ');
    }
    dst.push_str(next);
}

fn join_line(spans: &[TextSpan], line: &[usize]) -> String {
    let mut out = String::new();
    for (offset, &index) in line.iter().enumerate() {
        let span = &spans[index];
        if offset > 0 {
            let prev = &spans[line[offset - 1]];
            let gap = span.x - (prev.x + prev.width);
            if needs_space(prev, span, gap) {
                out.push(' ');
            }
        }
        out.push_str(span.text.trim());
    }
    out
}

fn needs_space(prev: &TextSpan, next: &TextSpan, gap: f64) -> bool {
    let prev_ascii = is_ascii_token(&prev.text);
    let next_ascii = is_ascii_token(&next.text);
    if prev_ascii || next_ascii {
        return true;
    }
    gap > prev.height.max(8.0) * 0.35
}

fn is_ascii_token(text: &str) -> bool {
    let trimmed = text.trim();
    !trimmed.is_empty() && trimmed.is_ascii()
}

fn same_line(a: &TextSpan, b: &TextSpan) -> bool {
    let (_, ay) = a.center();
    let (_, by) = b.center();
    (ay - by).abs() <= a.height.min(b.height) * 0.5
}

fn reading_order(a: &TextSpan, b: &TextSpan) -> Ordering {
    if same_line(a, b) {
        a.x.partial_cmp(&b.x).unwrap_or(Ordering::Equal)
    } else {
        a.center()
            .1
            .partial_cmp(&b.center().1)
            .unwrap_or(Ordering::Equal)
    }
}

fn area_cmp(a: f64, b: f64) -> Ordering {
    a.partial_cmp(&b).unwrap_or(Ordering::Equal)
}

/// 面板全文。空白视为无文本:不得打开空面板,也不得据此写入剪贴板。
pub fn panel_text_for(full_text: &str) -> Option<&str> {
    if full_text.trim().is_empty() {
        None
    } else {
        Some(full_text)
    }
}

/// 关键词在面板全文中的命中(字符下标,不是字节)。`fragment` 是命中所在的整行。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PanelMatch {
    pub start: usize,
    pub end: usize,
    pub fragment: String,
}

/// 字面搜索（全 Unicode 大小写不敏感）。空查询无命中；返回原字符串中严格对齐 UTF-8 字符边界的字节区间。
pub fn find_keyword_matches(text: &str, query: &str) -> Vec<(usize, usize)> {
    let query = query.trim();
    if query.is_empty() || text.is_empty() {
        return Vec::new();
    }
    let query_folded: Vec<char> = query.chars().flat_map(fold_char).collect();
    if query_folded.is_empty() {
        return Vec::new();
    }

    struct FoldedSlot {
        ch: char,
        byte_start: usize,
        byte_end: usize,
        is_start: bool,
        is_end: bool,
    }

    let mut slots = Vec::with_capacity(text.len());
    for (byte_start, ch) in text.char_indices() {
        let byte_end = byte_start + ch.len_utf8();
        let mut iter = fold_char(ch).peekable();
        let mut first = true;
        while let Some(folded) = iter.next() {
            let last = iter.peek().is_none();
            slots.push(FoldedSlot {
                ch: folded,
                byte_start,
                byte_end,
                is_start: first,
                is_end: last,
            });
            first = false;
        }
    }

    let qlen = query_folded.len();
    let mut matches = Vec::new();
    let mut i = 0;
    while i + qlen <= slots.len() {
        if slots[i].is_start
            && slots[i + qlen - 1].is_end
            && (0..qlen).all(|k| slots[i + k].ch == query_folded[k])
        {
            matches.push((slots[i].byte_start, slots[i + qlen - 1].byte_end));
            i += qlen;
        } else {
            i += 1;
        }
    }
    matches
}

fn fold_char(ch: char) -> impl Iterator<Item = char> {
    let normalized = if ch == 'ς' { 'σ' } else { ch };
    normalized.to_lowercase()
}

/// 命中所在的整行,不含换行符。不把同一行拆成两段。
pub fn line_fragment(text: &str, byte_index: usize) -> &str {
    if text.is_empty() {
        return "";
    }
    let mut index = byte_index.min(text.len());
    while index > 0 && !text.is_char_boundary(index) {
        index -= 1;
    }
    let start = text[..index].rfind('\n').map(|pos| pos + 1).unwrap_or(0);
    let end = text[index..]
        .find('\n')
        .map(|pos| index + pos)
        .unwrap_or(text.len());
    &text[start..end]
}

fn char_index(text: &str, byte: usize) -> usize {
    let mut byte = byte.min(text.len());
    while byte > 0 && !text.is_char_boundary(byte) {
        byte -= 1;
    }
    text[..byte].chars().count()
}

/// 搜索结果:定位区间用字符下标,复制片段取整行。
pub fn panel_matches(text: &str, query: &str) -> Vec<PanelMatch> {
    find_keyword_matches(text, query)
        .into_iter()
        .map(|(start_byte, end_byte)| PanelMatch {
            start: char_index(text, start_byte),
            end: char_index(text, end_byte),
            fragment: line_fragment(text, start_byte).to_string(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn span(text: &str, x: f64, y: f64, w: f64, h: f64) -> TextSpan {
        TextSpan { text: text.into(), x, y, width: w, height: h }
    }

    #[test]
    fn ocr_hit_point_rect_reading_order_and_search() {
        let spans = vec![
            span("第二行", 10.0, 50.0, 80.0, 20.0),
            span("右侧", 120.0, 10.0, 60.0, 20.0),
            span("左侧", 10.0, 10.0, 60.0, 20.0),
        ];
        assert_eq!(hit_point(&spans, 25.0, 18.0), Some(2));
        assert_eq!(hit_point(&spans, 500.0, 500.0), None);

        let hits = hit_rect(&spans, Rect::from_points((0.0, 0.0), (200.0, 80.0)));
        assert_eq!(join_spans(&spans, &hits), "左侧 右侧\n第二行");

        let matches = panel_matches("Hello Cropmark\ncropmark OCR", "cropmark");
        assert_eq!(matches.len(), 2);
        assert!(panel_matches("Hello", "   ").is_empty());
    }

    #[test]
    fn ocr_orientation_mapping_and_document_remap() {
        let s = span("字", 10.0, 20.0, 30.0, 12.0);
        assert_eq!(Orientation::Identity.rotated_size(100, 60), (100, 60));
        assert_eq!(Orientation::Rotate90.rotated_size(100, 60), (60, 100));

        let cw = s.clone().mapped_from(Orientation::Rotate90, 100.0, 60.0);
        let back = cw.mapped_from(Orientation::Rotate270, 60.0, 100.0);
        assert!((back.x - s.x).abs() < 1e-6 && (back.y - s.y).abs() < 1e-6);

        let doc = crate::OcrDocument {
            spans: vec![s.clone()],
            full_text: "字".into(),
        };
        let remapped = crate::remap_document(
            &doc,
            cropmark_imaging::annotate::FrameTransform::Crop { dx: -5.0, dy: -10.0 },
        );
        assert_eq!(remapped.full_text, "字");
        assert_eq!((remapped.spans[0].x, remapped.spans[0].y), (5.0, 10.0));

        let flipped_h = crate::remap_document(
            &doc,
            cropmark_imaging::annotate::FrameTransform::FlipHorizontal { width: 100.0 },
        );
        assert_eq!((flipped_h.spans[0].x, flipped_h.spans[0].y), (60.0, 20.0));
        assert_eq!((flipped_h.spans[0].width, flipped_h.spans[0].height), (30.0, 12.0));

        let flipped_v = crate::remap_document(
            &doc,
            cropmark_imaging::annotate::FrameTransform::FlipVertical { height: 60.0 },
        );
        assert_eq!((flipped_v.spans[0].x, flipped_v.spans[0].y), (10.0, 28.0));
        assert_eq!((flipped_v.spans[0].width, flipped_v.spans[0].height), (30.0, 12.0));
    }

    #[test]
    fn find_keyword_matches_supports_unicode_case_folding_and_utf8_boundaries() {
        let text = "Café ÜBER Привет ΟΔΟΣ 中文测试 İSTANBUL Straße STRAẞE";

        let assert_slices = |query: &str, expected: &[&str]| {
            let ranges = find_keyword_matches(text, query);
            let slices: Vec<&str> = ranges
                .iter()
                .map(|&(s, e)| {
                    assert!(text.is_char_boundary(s), "start {s} not char boundary");
                    assert!(text.is_char_boundary(e), "end {e} not char boundary");
                    &text[s..e]
                })
                .collect();
            assert_eq!(slices, expected, "query={query:?}");
        };

        // Accented Latin
        assert_slices("café", &["Café"]);
        assert_slices("CAFÉ", &["Café"]);
        assert_slices("über", &["ÜBER"]);
        // Cyrillic
        assert_slices("привет", &["Привет"]);
        assert_slices("ПРИВЕТ", &["Привет"]);
        // Greek (including final sigma equivalence)
        assert_slices("οδος", &["ΟΔΟΣ"]);
        assert_slices("οδός", &[]);
        // CJK
        assert_slices("中文测试", &["中文测试"]);
        // Turkish dotted İ (1 char / 2 UTF-8 bytes -> 2 folded chars / 3 UTF-8 bytes)
        assert_slices("i\u{0307}stanbul", &["İSTANBUL"]);
        assert_slices("istanbul", &[]);
        assert_slices("İ", &["İ"]);
        // German capital sharp S (ẞ 3 bytes <-> ß 2 bytes)
        assert_slices("straße", &["Straße", "STRAẞE"]);
        assert_slices("straẞe", &["Straße", "STRAẞE"]);

        // Panel matches character indices stay accurate across multi-byte scripts
        let panel = panel_matches("中文\nCafé ÜBER", "über");
        assert_eq!(panel.len(), 1);
        assert_eq!(panel[0].fragment, "Café ÜBER");
        let full = "中文\nCafé ÜBER";
        let matched: String = full
            .chars()
            .skip(panel[0].start)
            .take(panel[0].end - panel[0].start)
            .collect();
        assert_eq!(matched, "ÜBER");
    }

    #[test]
    fn format_spans_as_tsv_extracts_aligned_columns_and_ignores_prose() {
        // Multi-column table with a sparse second row (missing middle cell)
        let table_spans = vec![
            TextSpan { text: "Name".into(), x: 20.0, y: 10.0, width: 40.0, height: 16.0 },
            TextSpan { text: "Role".into(), x: 160.0, y: 10.0, width: 40.0, height: 16.0 },
            TextSpan { text: "Score".into(), x: 300.0, y: 10.0, width: 45.0, height: 16.0 },
            TextSpan { text: "Alice".into(), x: 22.0, y: 40.0, width: 42.0, height: 16.0 },
            TextSpan { text: "98".into(), x: 304.0, y: 40.0, width: 20.0, height: 16.0 },
            TextSpan { text: "Bob".into(), x: 20.0, y: 70.0, width: 32.0, height: 16.0 },
            TextSpan { text: "Eng".into(), x: 162.0, y: 70.0, width: 32.0, height: 16.0 },
            TextSpan { text: "95".into(), x: 302.0, y: 70.0, width: 20.0, height: 16.0 },
        ];
        let tsv = format_spans_as_tsv(&table_spans).expect("table detected");
        assert_eq!(tsv, "Name\tRole\tScore\nAlice\t\t98\nBob\tEng\t95");

        // Regular prose lines with small word gaps must not trigger table copy
        let prose_spans = vec![
            TextSpan { text: "Hello".into(), x: 10.0, y: 10.0, width: 40.0, height: 16.0 },
            TextSpan { text: "world".into(), x: 56.0, y: 10.0, width: 40.0, height: 16.0 },
            TextSpan { text: "Second".into(), x: 10.0, y: 34.0, width: 50.0, height: 16.0 },
            TextSpan { text: "line".into(), x: 66.0, y: 34.0, width: 30.0, height: 16.0 },
        ];
        assert!(format_spans_as_tsv(&prose_spans).is_none());
    }
}
