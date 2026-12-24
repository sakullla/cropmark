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

/// 字面搜索(ASCII 大小写不敏感)。空查询无命中;命中不跨字符边界。
pub fn find_keyword_matches(text: &str, query: &str) -> Vec<(usize, usize)> {
    let query = query.trim();
    if query.is_empty() || text.is_empty() {
        return Vec::new();
    }
    let query_len = query.len();
    let mut matches = Vec::new();
    let mut index = 0;
    while index < text.len() {
        let Some(ch) = text[index..].chars().next() else {
            break;
        };
        if index + query_len <= text.len()
            && text.is_char_boundary(index + query_len)
            && text[index..index + query_len].eq_ignore_ascii_case(query)
        {
            matches.push((index, index + query_len));
            index += query_len;
            continue;
        }
        index += ch.len_utf8();
    }
    matches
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

    fn span(text: &str, x: f64, y: f64, width: f64, height: f64) -> TextSpan {
        TextSpan {
            text: text.into(),
            x,
            y,
            width,
            height,
        }
    }

    #[test]
    fn click_hits_smallest_containing_box() {
        let spans = vec![
            span("Hello 中文", 0.0, 0.0, 200.0, 20.0),
            span("Hello", 0.0, 0.0, 80.0, 20.0),
            span("中文", 90.0, 0.0, 60.0, 20.0),
        ];
        assert_eq!(hit_point(&spans, 20.0, 10.0), Some(1));
        assert_eq!(hit_point(&spans, 110.0, 10.0), Some(2));
        assert_eq!(hit_point(&spans, 300.0, 10.0), None);
    }

    #[test]
    fn drag_selects_intersecting_boxes_in_reading_order() {
        let spans = vec![
            span("World", 90.0, 8.0, 50.0, 16.0),
            span("Hello", 10.0, 8.0, 50.0, 16.0),
            span("skip", 10.0, 80.0, 40.0, 16.0),
        ];
        let hits = hit_rect(
            &spans,
            Rect {
                x: 0.0,
                y: 0.0,
                width: 160.0,
                height: 30.0,
            },
        );
        assert_eq!(hits, vec![1, 0]);
        assert_eq!(join_spans(&spans, &hits), "Hello World");
    }

    #[test]
    fn copy_all_joins_lines_without_dropping_cjk() {
        let spans = vec![
            span("Hello", 10.0, 8.0, 40.0, 16.0),
            span("中文", 10.0, 40.0, 48.0, 18.0),
            span("OCR", 62.0, 40.0, 36.0, 18.0),
        ];
        let all = all_indices(&spans);
        assert_eq!(join_spans(&spans, &all), "Hello\n中文 OCR");
    }

    #[test]
    fn copy_all_keeps_reading_order_and_does_not_split_a_line() {
        // 同行两段即使入库顺序相反也不插入换行;下一行才是新段落。
        let spans = vec![
            span("下一段", 0.0, 50.0, 60.0, 20.0),
            span("右段", 40.0, 0.0, 40.0, 20.0),
            span("左段", 0.0, 0.0, 40.0, 20.0),
        ];
        let text = join_spans(&spans, &all_indices(&spans));
        assert_eq!(text, "左段右段\n下一段");
        let lines: Vec<&str> = text.split('\n').collect();
        assert_eq!(lines, ["左段右段", "下一段"]);
        assert!(!lines[0].contains('\n'));
    }

    #[test]
    fn keyword_search_locates_whole_lines_and_ignores_blank_queries() {
        let text = "甲关键词\n乙关键词丙";
        let matches = panel_matches(text, "关键词");
        assert_eq!(matches.len(), 2);
        assert_eq!(matches[0].fragment, "甲关键词");
        assert_eq!(matches[1].fragment, "乙关键词丙");
        assert!(!matches[0].fragment.contains('\n'));
        assert!(!matches[1].fragment.contains('\n'));
        assert_eq!(matches[0].start, "甲".chars().count());
        assert_eq!(
            text.chars()
                .skip(matches[0].start)
                .take(matches[0].end - matches[0].start)
                .collect::<String>(),
            "关键词"
        );

        let folded = panel_matches("Hello\nworld", "HELLO");
        assert_eq!(folded.len(), 1);
        assert_eq!(folded[0].fragment, "Hello");

        assert!(panel_matches(text, " ").is_empty());
        assert!(panel_matches(text, "没有").is_empty());
        assert_eq!(find_keyword_matches("aaa", "aa").len(), 1);
    }

    #[test]
    fn latest_panel_text_replaces_previous_and_blank_is_hidden() {
        let previous = "旧段落\n同一行不拆";
        let latest = "新段落\n第二行";
        let shown = panel_text_for(latest).expect("latest text");
        assert_eq!(shown, latest);
        assert!(!shown.contains(previous));
        assert!(shown.contains('\n'));
        assert!(panel_text_for(" \n\t").is_none());
    }

    #[test]
    fn empty_or_blank_spans_are_not_hits() {
        let spans = vec![
            span("   ", 0.0, 0.0, 20.0, 10.0),
            span("", 0.0, 20.0, 20.0, 10.0),
        ];
        assert!(hit_point(&spans, 5.0, 5.0).is_none());
        assert!(hit_rect(
            &spans,
            Rect {
                x: 0.0,
                y: 0.0,
                width: 40.0,
                height: 40.0,
            },
        )
        .is_empty());
        assert!(join_spans(&spans, &all_indices(&spans)).is_empty());
    }

    #[test]
    fn tokenize_splits_ascii_words_from_cjk_runs() {
        assert_eq!(tokenize("Hello 中文OCR"), vec!["Hello", "中文", "OCR"]);
        let line = span("Hello 中文", 0.0, 0.0, 120.0, 20.0);
        let tokens = tokenize_span(&line);
        assert_eq!(tokens.len(), 2);
        assert_eq!(tokens[0].text, "Hello");
        assert_eq!(tokens[1].text, "中文");
        assert!(tokens[1].x >= tokens[0].x + tokens[0].width - 1e-6);
        assert_eq!(hit_point(&tokens, tokens[0].x + 2.0, 10.0), Some(0));
        assert_eq!(hit_point(&tokens, tokens[1].x + 2.0, 10.0), Some(1));
    }

    #[test]
    fn inverted_drag_rect_still_hits() {
        let spans = vec![span("A", 40.0, 40.0, 10.0, 10.0)];
        let hits = hit_rect(&spans, Rect::from_points((60.0, 60.0), (30.0, 30.0)));
        assert_eq!(hits, vec![0]);
    }

    #[test]
    fn rotation_bounds_map_back_to_source_frame() {
        let (w, h) = (100.0, 50.0);
        let (x, y, width, height) = (10.0, 20.0, 5.0, 6.0);
        assert_eq!(
            Orientation::Identity.map_bounds(x, y, width, height, w, h),
            (10.0, 20.0, 5.0, 6.0)
        );
        assert_eq!(
            Orientation::Rotate180.map_bounds(x, y, width, height, w, h),
            (85.0, 24.0, 5.0, 6.0)
        );
        assert_eq!(
            Orientation::Rotate90.map_bounds(x, y, width, height, w, h),
            (20.0, 35.0, 6.0, 5.0)
        );
        assert_eq!(
            Orientation::Rotate270.map_bounds(x, y, width, height, w, h),
            (74.0, 10.0, 6.0, 5.0)
        );
        assert_eq!(Orientation::Rotate90.rotated_size(100, 50), (50, 100));
        assert_eq!(Orientation::Rotate270.rotated_size(100, 50), (50, 100));
        assert_eq!(Orientation::Rotate180.rotated_size(100, 50), (100, 50));
        assert_eq!(Orientation::RETRY_ORDER.len(), 4);
        assert_eq!(Orientation::RETRY_ORDER[0], Orientation::Identity);
    }

    #[test]
    fn rotation_map_matches_imageops_pixel_mapping() {
        use image::{Rgb, RgbImage};

        let mut source = RgbImage::new(3, 2);
        for (x, y, pixel) in source.enumerate_pixels_mut() {
            *pixel = Rgb([(x * 10 + y) as u8, x as u8, y as u8]);
        }
        let cases = [
            (Orientation::Rotate90, image::imageops::rotate90(&source)),
            (Orientation::Rotate270, image::imageops::rotate270(&source)),
            (Orientation::Rotate180, image::imageops::rotate180(&source)),
        ];
        for (orientation, rotated) in cases {
            assert_eq!(
                (rotated.width(), rotated.height()),
                orientation.rotated_size(source.width(), source.height())
            );
            for (x, y, pixel) in rotated.enumerate_pixels() {
                let (sx, sy) = orientation.map_point(x as f64 + 0.5, y as f64 + 0.5, 3.0, 2.0);
                let source_pixel = source.get_pixel(sx.floor() as u32, sy.floor() as u32);
                assert_eq!(source_pixel, pixel, "{orientation:?} at ({x},{y})");
            }
        }
    }

    #[test]
    fn mapped_span_keeps_text_and_moves_bounds() {
        let span = span("中文", 10.0, 20.0, 5.0, 6.0);
        let mapped = span.clone().mapped_from(Orientation::Rotate90, 100.0, 50.0);
        assert_eq!(mapped.text, "中文");
        assert_eq!(
            (mapped.x, mapped.y, mapped.width, mapped.height),
            (20.0, 35.0, 6.0, 5.0)
        );
        assert_eq!(
            span.clone().mapped_from(Orientation::Identity, 100.0, 50.0),
            span
        );
    }

    #[test]
    fn vertical_spans_stay_whole_blocks_for_selection() {
        let spans = vec![span("中文", 10.0, 10.0, 20.0, 80.0)];
        assert_eq!(expand_for_selection(&spans), spans);
        let horizontal = vec![span("Hello 中文", 0.0, 0.0, 120.0, 20.0)];
        assert!(expand_for_selection(&horizontal).len() > 1);
    }

    #[test]
    fn group_lines_preserves_exact_span_indices_even_with_duplicate_substrings() {
        let spans = vec![
            span("a", 10.0, 10.0, 12.0, 18.0),
            span("alpha", 10.0, 40.0, 50.0, 18.0),
            span("beta", 10.0, 70.0, 50.0, 18.0),
        ];
        let lines = group_lines(&spans);
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0].text, "a");
        assert_eq!(lines[0].span_indices, vec![0]);
        assert_eq!(lines[1].text, "alpha");
        assert_eq!(lines[1].span_indices, vec![1]);
        assert_eq!(lines[2].text, "beta");
        assert_eq!(lines[2].span_indices, vec![2]);
    }

    #[test]
    fn join_paragraphs_merges_wrapped_lines_and_keeps_breaks_and_lists() {
        let spans = vec![
            span("This is a wrapped English", 10.0, 10.0, 260.0, 18.0),
            span("paragraph that continues.", 10.0, 32.0, 160.0, 18.0),
            // Large gap -> new paragraph
            span("这是一段中文自动", 10.0, 80.0, 240.0, 18.0),
            span("折行的正文内容。", 10.0, 102.0, 150.0, 18.0),
            // List items stay separate
            span("1. First item", 10.0, 124.0, 120.0, 18.0),
            span("2. Second item", 10.0, 146.0, 130.0, 18.0),
        ];
        let merged = join_paragraphs(&spans, &all_indices(&spans));
        assert_eq!(
            merged,
            "This is a wrapped English paragraph that continues.\n这是一段中文自动折行的正文内容。\n1. First item\n2. Second item"
        );
    }

    #[test]
    fn join_paragraphs_dehyphenates_and_preserves_mixed_cjk_ascii_spacing() {
        let spans = vec![
            span("auto-", 10.0, 10.0, 120.0, 18.0),
            span("matic 混合", 10.0, 32.0, 120.0, 18.0),
            span("English 文本", 10.0, 54.0, 120.0, 18.0),
        ];
        let merged = join_paragraphs(&spans, &all_indices(&spans));
        assert_eq!(merged, "automatic 混合 English 文本");
    }
}
