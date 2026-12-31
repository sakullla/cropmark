//! 完全离线的敏感信息检测与一键打码（R6）。
//!
//! 基于本地 OCR `TextSpan` 与确定性纯 Rust 扫描器识别常见手机号、电子邮箱、
//! 18 位身份证号、银行卡号（Luhn 校验）、常见 API Key/Bearer Token 与 IPv4 地址，
//! 将命中字符范围精确映射到帧坐标子包围盒，并批量生成标准可撤销马赛克/模糊标注。
//! 零网络调用、零额外外部依赖。

use serde::{Deserialize, Serialize};

use cropmark_imaging::annotate::Annotation;

use super::hit::{group_lines, line_span_char_ranges, TextSpan};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SensitiveKind {
    ApiKey,
    Email,
    IdCard,
    BankCard,
    Phone,
    Ipv4,
    SearchMatch,
}

impl SensitiveKind {
    pub fn label_key(self) -> &'static str {
        match self {
            Self::Phone => "preview.redact.kind.phone",
            Self::Email => "preview.redact.kind.email",
            Self::IdCard => "preview.redact.kind.id_card",
            Self::BankCard => "preview.redact.kind.bank_card",
            Self::ApiKey => "preview.redact.kind.api_key",
            Self::Ipv4 => "preview.redact.kind.ipv4",
            Self::SearchMatch => "preview.redact.kind.search",
        }
    }

    fn priority(self) -> u8 {
        match self {
            Self::ApiKey => 6,
            Self::Email => 5,
            Self::IdCard => 4,
            Self::BankCard => 3,
            Self::Phone => 2,
            Self::Ipv4 => 1,
            Self::SearchMatch => 0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RedactStyle {
    #[default]
    Mosaic,
    Blur,
    Solid,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SensitiveHit {
    pub id: usize,
    pub kind: SensitiveKind,
    pub matched_text: String,
    pub masked_preview: String,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub span_indices: Vec<usize>,
    pub selected: bool,
}

#[derive(Debug, Clone)]
struct RawMatch {
    kind: SensitiveKind,
    start_char: usize,
    end_char: usize,
    text: String,
}

/// 在本地 OCR 文本块中扫描敏感信息并返回带精确像素框的候选命中列表（默认全选，供用户确认/微调）。
pub fn detect_sensitive(spans: &[TextSpan]) -> Vec<SensitiveHit> {
    let lines = group_lines(spans);
    let mut hits = Vec::new();
    let mut next_id = 0usize;

    for line in lines {
        let (text, span_ranges) = line_span_char_ranges(spans, &line.span_indices);
        if text.is_empty() {
            continue;
        }
        let matches = scan_line(&text);
        for item in matches {
            let Some((x, y, width, height, covered_spans)) =
                project_bounds(spans, &span_ranges, item.start_char, item.end_char)
            else {
                continue;
            };
            let masked_preview = mask_preview(&item.text, item.kind);
            hits.push(SensitiveHit {
                id: next_id,
                kind: item.kind,
                matched_text: item.text,
                masked_preview,
                x,
                y,
                width,
                height,
                span_indices: covered_spans,
                selected: true,
            });
            next_id += 1;
        }
    }
    hits
}

/// 按用户搜索关键词在 OCR 文本块中匹配所有出现位置（大小写不敏感）并映射到精确像素框，
/// 便于一键对指定姓名/公司名/域名全部打码。
pub fn detect_query_matches(spans: &[TextSpan], query: &str) -> Vec<SensitiveHit> {
    let needle = query.trim();
    if needle.is_empty() {
        return Vec::new();
    }
    let needle_chars: Vec<char> = needle.to_lowercase().chars().collect();
    if needle_chars.is_empty() {
        return Vec::new();
    }
    let lines = group_lines(spans);
    let mut hits = Vec::new();
    let mut next_id = 0usize;

    for line in lines {
        let (text, span_ranges) = line_span_char_ranges(spans, &line.span_indices);
        if text.is_empty() {
            continue;
        }
        let orig_chars: Vec<char> = text.chars().collect();
        // 按原字符逐一映射小写序列，确保 Unicode 大小写折叠不错位。
        let mut lower_chars = Vec::with_capacity(orig_chars.len());
        let mut lower_to_orig = Vec::with_capacity(orig_chars.len());
        for (orig_idx, ch) in orig_chars.iter().enumerate() {
            for lc in ch.to_lowercase() {
                lower_chars.push(lc);
                lower_to_orig.push(orig_idx);
            }
        }
        if lower_chars.len() < needle_chars.len() {
            continue;
        }
        let mut i = 0usize;
        while i + needle_chars.len() <= lower_chars.len() {
            if lower_chars[i..i + needle_chars.len()] == needle_chars[..] {
                let start_char = lower_to_orig[i];
                let end_char = lower_to_orig[i + needle_chars.len() - 1] + 1;
                if let Some((x, y, width, height, covered_spans)) =
                    project_bounds(spans, &span_ranges, start_char, end_char)
                {
                    let matched_text: String = orig_chars[start_char..end_char].iter().collect();
                    let masked_preview = mask_preview(&matched_text, SensitiveKind::SearchMatch);
                    hits.push(SensitiveHit {
                        id: next_id,
                        kind: SensitiveKind::SearchMatch,
                        matched_text,
                        masked_preview,
                        x,
                        y,
                        width,
                        height,
                        span_indices: covered_spans,
                        selected: true,
                    });
                    next_id += 1;
                }
                i += needle_chars.len();
            } else {
                i += 1;
            }
        }
    }
    hits
}

/// 将用户勾选的敏感项转换为标准马赛克/模糊/实心色块标注，可直接作为单步撤销批量插入编辑器。
pub fn build_redaction_annotations(
    hits: &[SensitiveHit],
    style: RedactStyle,
    block: u32,
    blur_sigma: f64,
) -> Vec<Annotation> {
    let block = block.clamp(6, 48);
    let sigma = if blur_sigma.is_finite() {
        blur_sigma.clamp(4.0, 32.0)
    } else {
        12.0
    };
    hits.iter()
        .filter(|hit| hit.selected && hit.width >= 2.0 && hit.height >= 2.0)
        .map(|hit| match style {
            RedactStyle::Mosaic => Annotation::Mosaic {
                x: hit.x,
                y: hit.y,
                width: hit.width,
                height: hit.height,
                block,
            },
            RedactStyle::Blur => Annotation::Blur {
                x: hit.x,
                y: hit.y,
                width: hit.width,
                height: hit.height,
                sigma,
            },
            RedactStyle::Solid => Annotation::Rect {
                x: hit.x,
                y: hit.y,
                width: hit.width,
                height: hit.height,
                color: "#111827".to_string(),
                stroke_width: Some(1.0),
                filled: true,
                dashed: false,
                corner_radius: 2.0,
            },
        })
        .collect()
}

fn scan_line(line: &str) -> Vec<RawMatch> {
    let chars: Vec<char> = line.chars().collect();
    let mut candidates = Vec::new();
    scan_api_keys(&chars, &mut candidates);
    scan_emails(&chars, &mut candidates);
    scan_id_cards(&chars, &mut candidates);
    scan_bank_cards(&chars, &mut candidates);
    scan_phones(&chars, &mut candidates);
    scan_ipv4(&chars, &mut candidates);

    // 冲突消解：优先保留高优先级、长度更长的命中；同一区间不重复覆盖。
    candidates.sort_by(|a, b| {
        b.kind
            .priority()
            .cmp(&a.kind.priority())
            .then_with(|| (b.end_char - b.start_char).cmp(&(a.end_char - a.start_char)))
            .then_with(|| a.start_char.cmp(&b.start_char))
    });

    let mut accepted: Vec<RawMatch> = Vec::new();
    for cand in candidates {
        let overlaps = accepted
            .iter()
            .any(|existing| cand.start_char < existing.end_char && cand.end_char > existing.start_char);
        if !overlaps {
            accepted.push(cand);
        }
    }
    accepted.sort_by_key(|m| m.start_char);
    accepted
}

fn slice_string(chars: &[char], start: usize, end: usize) -> String {
    chars[start..end].iter().collect()
}

fn is_token_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.' | '~' | '+' | '/' | '=')
}

fn is_email_local(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '%' | '+' | '-')
}

fn is_email_domain(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-')
}

fn scan_api_keys(chars: &[char], out: &mut Vec<RawMatch>) {
    let n = chars.len();
    let mut i = 0;
    while i < n {
        // 1) Bearer <token>
        if i + 7 <= n
            && (i == 0 || !chars[i - 1].is_ascii_alphanumeric())
            && chars[i..i + 6]
                .iter()
                .collect::<String>()
                .eq_ignore_ascii_case("bearer")
            && chars[i + 6].is_ascii_whitespace()
        {
            let mut j = i + 6;
            while j < n && chars[j].is_ascii_whitespace() {
                j += 1;
            }
            let tok_start = j;
            while j < n && is_token_char(chars[j]) {
                j += 1;
            }
            if j.saturating_sub(tok_start) >= 16 {
                out.push(RawMatch {
                    kind: SensitiveKind::ApiKey,
                    start_char: i,
                    end_char: j,
                    text: slice_string(chars, i, j),
                });
                i = j;
                continue;
            }
        }

        // 2) Known API key / token prefixes & JWT
        if i == 0 || !is_token_char(chars[i - 1]) {
            let mut j = i;
            while j < n && is_token_char(chars[j]) {
                j += 1;
            }
            let len = j - i;
            if len >= 20 {
                let token = slice_string(chars, i, j);
                if matches_known_secret_token(&token) {
                    out.push(RawMatch {
                        kind: SensitiveKind::ApiKey,
                        start_char: i,
                        end_char: j,
                        text: token,
                    });
                    i = j;
                    continue;
                }
            }
        }
        i += 1;
    }
}

fn matches_known_secret_token(token: &str) -> bool {
    let has_prefix = |prefix: &str, min_rest: usize| {
        token
            .strip_prefix(prefix)
            .is_some_and(|rest| rest.len() >= min_rest && rest.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-'))
    };
    if has_prefix("sk-proj-", 16)
        || has_prefix("sk-live-", 16)
        || has_prefix("sk-test-", 16)
        || has_prefix("sk-", 18)
        || has_prefix("ghp_", 20)
        || has_prefix("gho_", 20)
        || has_prefix("ghu_", 20)
        || has_prefix("ghs_", 20)
        || has_prefix("github_pat_", 20)
        || has_prefix("glpat-", 16)
        || has_prefix("AIza", 20)
        || has_prefix("xoxb-", 16)
        || has_prefix("xoxp-", 16)
        || has_prefix("xoxa-", 16)
        || has_prefix("xoxr-", 16)
        || has_prefix("xoxs-", 16)
    {
        return true;
    }
    if let Some(rest) = token.strip_prefix("AKIA") {
        if rest.len() == 16 && rest.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit()) {
            return true;
        }
    }
    // JWT: eyJ... . eyJ... . sig
    if token.starts_with("eyJ") {
        let mut parts = token.split('.');
        if let (Some(h), Some(p), Some(s), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        {
            if h.len() >= 10 && p.len() >= 10 && s.len() >= 10 {
                return true;
            }
        }
    }
    false
}

fn scan_emails(chars: &[char], out: &mut Vec<RawMatch>) {
    let n = chars.len();
    for at in 1..n {
        if chars[at] != '@' {
            continue;
        }
        let mut start = at;
        while start > 0 && is_email_local(chars[start - 1]) {
            start -= 1;
        }
        while start < at && chars[start] == '.' {
            start += 1;
        }
        let mut end = at + 1;
        while end < n && is_email_domain(chars[end]) {
            end += 1;
        }
        while end > at + 1 && chars[end - 1] == '.' {
            end -= 1;
        }
        if start >= at || end <= at + 3 {
            continue;
        }
        let domain = slice_string(chars, at + 1, end);
        let Some((_, tld)) = domain.rsplit_once('.') else {
            continue;
        };
        if tld.len() < 2
            || tld.len() > 24
            || !tld.bytes().all(|b| b.is_ascii_alphabetic())
            || domain.contains("..")
            || domain.starts_with('-')
            || domain.ends_with('-')
        {
            continue;
        }
        out.push(RawMatch {
            kind: SensitiveKind::Email,
            start_char: start,
            end_char: end,
            text: slice_string(chars, start, end),
        });
    }
}

fn scan_id_cards(chars: &[char], out: &mut Vec<RawMatch>) {
    let n = chars.len();
    if n < 18 {
        return;
    }
    let mut i = 0;
    while i + 18 <= n {
        let left_ok = i == 0 || !chars[i - 1].is_ascii_alphanumeric();
        let right_ok = i + 18 == n || !chars[i + 18].is_ascii_alphanumeric();
        if left_ok && right_ok && is_cn_id_card(&chars[i..i + 18]) {
            out.push(RawMatch {
                kind: SensitiveKind::IdCard,
                start_char: i,
                end_char: i + 18,
                text: slice_string(chars, i, i + 18),
            });
            i += 18;
            continue;
        }
        i += 1;
    }
}

fn is_cn_id_card(slice: &[char]) -> bool {
    if slice.len() != 18 {
        return false;
    }
    if !slice[..17].iter().all(|c| c.is_ascii_digit()) {
        return false;
    }
    let last = slice[17];
    if !(last.is_ascii_digit() || last == 'X' || last == 'x') {
        return false;
    }
    let province: u32 = slice[0..2].iter().collect::<String>().parse().unwrap_or(0);
    // 中国省级行政区划前两位有效编码表（GB/T 2260），过滤大量 18 位订单号/流水号误报。
    const VALID_PROVINCES: [u32; 34] = [
        11, 12, 13, 14, 15, 21, 22, 23, 31, 32, 33, 34, 35, 36, 37, 41, 42, 43, 44, 45, 46, 50,
        51, 52, 53, 54, 61, 62, 63, 64, 65, 71, 81, 82,
    ];
    if !VALID_PROVINCES.contains(&province) {
        return false;
    }
    let year: u32 = slice[6..10].iter().collect::<String>().parse().unwrap_or(0);
    let month: u32 = slice[10..12].iter().collect::<String>().parse().unwrap_or(0);
    let day: u32 = slice[12..14].iter().collect::<String>().parse().unwrap_or(0);
    if !(1900..=2099).contains(&year) || !(1..=12).contains(&month) {
        return false;
    }
    let leap = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
    let max_day = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => if leap { 29 } else { 28 },
        _ => return false,
    };
    (1..=max_day).contains(&day)
}

fn scan_bank_cards(chars: &[char], out: &mut Vec<RawMatch>) {
    let n = chars.len();
    let mut i = 0;
    while i < n {
        if !chars[i].is_ascii_digit() || (i > 0 && chars[i - 1].is_ascii_alphanumeric()) {
            i += 1;
            continue;
        }
        if !matches!(chars[i], '3' | '4' | '5' | '6') {
            i += 1;
            continue;
        }
        let mut digits = Vec::new();
        let mut j = i;
        let mut last_digit_end = i;
        let mut prev_sep = false;
        while j < n && digits.len() <= 19 {
            let ch = chars[j];
            if ch.is_ascii_digit() {
                digits.push((ch as u8) - b'0');
                last_digit_end = j + 1;
                prev_sep = false;
                j += 1;
            } else if matches!(ch, ' ' | '-') && !prev_sep {
                prev_sep = true;
                j += 1;
            } else {
                break;
            }
        }
        let right_ok =
            last_digit_end == n || !chars[last_digit_end].is_ascii_alphanumeric();
        if right_ok && (13..=19).contains(&digits.len()) && luhn_valid(&digits) {
            out.push(RawMatch {
                kind: SensitiveKind::BankCard,
                start_char: i,
                end_char: last_digit_end,
                text: slice_string(chars, i, last_digit_end),
            });
            i = last_digit_end;
            continue;
        }
        i += 1;
    }
}

fn luhn_valid(digits: &[u8]) -> bool {
    if digits.len() < 13 {
        return false;
    }
    let mut sum = 0u32;
    let mut double = false;
    for &d in digits.iter().rev() {
        let mut val = u32::from(d);
        if double {
            val *= 2;
            if val > 9 {
                val -= 9;
            }
        }
        sum += val;
        double = !double;
    }
    sum % 10 == 0
}

fn scan_phones(chars: &[char], out: &mut Vec<RawMatch>) {
    let n = chars.len();
    let mut i = 0;
    while i < n {
        let left_ok = i == 0 || !chars[i - 1].is_ascii_digit();
        if !left_ok {
            i += 1;
            continue;
        }
        // China mobile: optional +86 / 86 + separator, then 1[3-9]d + optional sep + dddd + optional sep + dddd
        if let Some(end) = match_cn_mobile(chars, i) {
            let right_ok = end == n || !chars[end].is_ascii_digit();
            if right_ok {
                out.push(RawMatch {
                    kind: SensitiveKind::Phone,
                    start_char: i,
                    end_char: end,
                    text: slice_string(chars, i, end),
                });
                i = end;
                continue;
            }
        }
        // International / US formatted phone: e.g. +1-415-555-0199 or (415) 555-0199 or 415-555-0199
        if let Some(end) = match_formatted_phone(chars, i) {
            let right_ok = end == n || !chars[end].is_ascii_digit();
            if right_ok {
                out.push(RawMatch {
                    kind: SensitiveKind::Phone,
                    start_char: i,
                    end_char: end,
                    text: slice_string(chars, i, end),
                });
                i = end;
                continue;
            }
        }
        i += 1;
    }
}

fn match_cn_mobile(chars: &[char], start: usize) -> Option<usize> {
    let n = chars.len();
    let mut p = start;
    // Optional +86 or 86- / 86<space>
    if p + 2 < n && chars[p] == '+' && chars[p + 1] == '8' && chars[p + 2] == '6' {
        p += 3;
        if p < n && matches!(chars[p], ' ' | '-') {
            p += 1;
        }
    } else if p + 3 < n
        && chars[p] == '8'
        && chars[p + 1] == '6'
        && matches!(chars[p + 2], ' ' | '-')
    {
        p += 3;
    }
    if p + 1 >= n || chars[p] != '1' || !matches!(chars[p + 1], '3'..='9') {
        return None;
    }
    let mut digits = 0usize;
    let mut q = p;
    while q < n && digits < 11 {
        if chars[q].is_ascii_digit() {
            digits += 1;
            q += 1;
        } else if matches!(chars[q], '-' | ' ') && (digits == 3 || digits == 7) {
            q += 1;
        } else {
            break;
        }
    }
    (digits == 11).then_some(q)
}

fn match_formatted_phone(chars: &[char], start: usize) -> Option<usize> {
    let n = chars.len();
    let mut p = start;
    // Optional +<1..3 digits>[- ]
    if p < n && chars[p] == '+' {
        p += 1;
        let cc_start = p;
        while p < n && chars[p].is_ascii_digit() && p - cc_start < 3 {
            p += 1;
        }
        if p == cc_start || p >= n || !matches!(chars[p], '-' | ' ' | '.') {
            return None;
        }
        p += 1;
    }
    // (NNN) NNN-NNNN or NNN-NNN-NNNN
    let has_paren = p < n && chars[p] == '(';
    if has_paren {
        p += 1;
    }
    if p + 3 > n || !chars[p..p + 3].iter().all(|c| c.is_ascii_digit()) {
        return None;
    }
    p += 3;
    if has_paren {
        if p >= n || chars[p] != ')' {
            return None;
        }
        p += 1;
        if p < n && matches!(chars[p], ' ' | '-') {
            p += 1;
        }
    } else {
        if p >= n || !matches!(chars[p], '-' | ' ') {
            return None;
        }
        p += 1;
    }
    if p + 3 > n || !chars[p..p + 3].iter().all(|c| c.is_ascii_digit()) {
        return None;
    }
    p += 3;
    if p >= n || !matches!(chars[p], '-' | ' ') {
        return None;
    }
    p += 1;
    if p + 4 > n || !chars[p..p + 4].iter().all(|c| c.is_ascii_digit()) {
        return None;
    }
    Some(p + 4)
}

fn scan_ipv4(chars: &[char], out: &mut Vec<RawMatch>) {
    let n = chars.len();
    let mut i = 0;
    while i < n {
        if !chars[i].is_ascii_digit() {
            i += 1;
            continue;
        }
        // 排除版本串（如 v1.2.3.4）及紧跟字母数字/点号的前缀。
        if i > 0
            && (chars[i - 1].is_ascii_alphanumeric()
                || chars[i - 1] == '.'
                || chars[i - 1] == '_')
        {
            i += 1;
            continue;
        }
        let mut p = i;
        let mut octets = 0usize;
        let mut ok = true;
        while octets < 4 {
            let start = p;
            while p < n && chars[p].is_ascii_digit() && p - start < 3 {
                p += 1;
            }
            if p == start {
                ok = false;
                break;
            }
            let part = slice_string(chars, start, p);
            if (part.len() > 1 && part.starts_with('0')) || part.parse::<u16>().unwrap_or(256) > 255
            {
                ok = false;
                break;
            }
            octets += 1;
            if octets < 4 {
                if p < n && chars[p] == '.' {
                    p += 1;
                } else {
                    ok = false;
                    break;
                }
            }
        }
        let right_ok =
            p == n || (!chars[p].is_ascii_alphanumeric() && chars[p] != '.' && chars[p] != '_');
        if ok && right_ok {
            out.push(RawMatch {
                kind: SensitiveKind::Ipv4,
                start_char: i,
                end_char: p,
                text: slice_string(chars, i, p),
            });
            i = p;
            continue;
        }
        i += 1;
    }
}

fn char_weight(ch: char) -> f64 {
    if ch.is_ascii() {
        0.55
    } else {
        1.0
    }
}

fn project_bounds(
    spans: &[TextSpan],
    span_ranges: &[(usize, usize, usize)],
    match_start: usize,
    match_end: usize,
) -> Option<(f64, f64, f64, f64, Vec<usize>)> {
    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    let mut covered = Vec::new();

    for &(span_idx, s_start, s_end) in span_ranges {
        let ov_start = match_start.max(s_start);
        let ov_end = match_end.min(s_end);
        if ov_start >= ov_end {
            continue;
        }
        let span = &spans[span_idx];
        let trimmed = span.text.trim();
        let weights: Vec<f64> = trimmed.chars().map(char_weight).collect();
        let total: f64 = weights.iter().sum();
        if total <= 0.0 {
            continue;
        }
        let rel_start = ov_start - s_start;
        let rel_end = (ov_end - s_start).min(weights.len());
        let w_before: f64 = weights[..rel_start].iter().sum();
        let w_inside: f64 = weights[rel_start..rel_end].iter().sum();
        let x0 = span.x + span.width * (w_before / total);
        let x1 = x0 + (span.width * (w_inside / total)).max(2.0);
        min_x = min_x.min(x0);
        min_y = min_y.min(span.y);
        max_x = max_x.max(x1);
        max_y = max_y.max(span.y + span.height);
        covered.push(span_idx);
    }

    if covered.is_empty() || !min_x.is_finite() {
        return None;
    }
    let pad = 2.0;
    let x = (min_x - pad).max(0.0);
    let y = (min_y - pad).max(0.0);
    let width = ((max_x + pad) - x).max(4.0);
    let height = ((max_y + pad) - y).max(4.0);
    Some((x, y, width, height, covered))
}

fn mask_preview(text: &str, kind: SensitiveKind) -> String {
    let chars: Vec<char> = text.chars().collect();
    let len = chars.len();
    match kind {
        SensitiveKind::Email => {
            if let Some(at) = chars.iter().position(|&c| c == '@') {
                let head: String = chars[..at.min(2)].iter().collect();
                let domain: String = chars[at..].iter().collect();
                return format!("{head}***{domain}");
            }
        }
        SensitiveKind::Phone | SensitiveKind::IdCard | SensitiveKind::BankCard => {
            if len >= 8 {
                let head: String = chars[..3].iter().collect();
                let tail: String = chars[len - 4..].iter().collect();
                return format!("{head}****{tail}");
            }
        }
        SensitiveKind::ApiKey => {
            if len >= 12 {
                let head: String = chars[..6].iter().collect();
                let tail: String = chars[len - 4..].iter().collect();
                return format!("{head}…{tail}");
            }
        }
        SensitiveKind::Ipv4 => {
            if let Some(first_dot) = text.find('.') {
                if let Some(last_dot) = text.rfind('.') {
                    if last_dot > first_dot {
                        return format!("{}.*.*{}", &text[..first_dot], &text[last_dot..]);
                    }
                }
            }
        }
        SensitiveKind::SearchMatch => {
            return text.to_string();
        }
    }
    if len <= 4 {
        "****".to_string()
    } else {
        let head: String = chars[..2].iter().collect();
        let tail: String = chars[len - 2..].iter().collect();
        format!("{head}***{tail}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn span(text: &str, x: f64, y: f64, width: f64, height: f64) -> TextSpan {
        TextSpan { text: text.into(), x, y, width, height }
    }

    #[test]
    fn ocr_redact_pii_detection_luhn_and_annotations() {
        let spans = vec![
            span("联系邮箱 alice.dev@example.com 电话 13812345678", 10.0, 10.0, 420.0, 22.0),
            span("Token: sk-proj-abcdef1234567890XYZ987654", 10.0, 40.0, 400.0, 22.0),
            span("身份证 11010519900101123X 卡号 4532 0151 1283 0366", 10.0, 70.0, 450.0, 22.0),
            span("Server 192.168.1.42 version v1.2.3.4", 10.0, 100.0, 320.0, 22.0),
            span("BadCard 4532 0151 1283 0367 BadIP 999.168.0.1", 10.0, 130.0, 320.0, 22.0),
        ];
        let mut hits = detect_sensitive(&spans);
        let kinds: Vec<SensitiveKind> = hits.iter().map(|h| h.kind).collect();
        for expected in [
            SensitiveKind::Email,
            SensitiveKind::Phone,
            SensitiveKind::ApiKey,
            SensitiveKind::IdCard,
            SensitiveKind::BankCard,
            SensitiveKind::Ipv4,
        ] {
            assert!(kinds.contains(&expected), "missing {expected:?} in {hits:?}");
        }
        assert!(!hits.iter().any(|h| h.matched_text == "1.2.3.4"));
        assert!(!hits.iter().any(|h| h.matched_text.contains("0367")));
        // 非法省码与不存在日期（如 02 月 31 日）不得误判为身份证号
        assert!(!is_cn_id_card(&"990105199001011234".chars().collect::<Vec<_>>()));
        assert!(!is_cn_id_card(&"110105199002311234".chars().collect::<Vec<_>>()));
        assert!(is_cn_id_card(&"110105200002291234".chars().collect::<Vec<_>>()));
        assert!(!is_cn_id_card(&"110105199902291234".chars().collect::<Vec<_>>()));

        hits[0].selected = false;
        let mosaic = build_redaction_annotations(&hits, RedactStyle::Mosaic, 14, 12.0);
        assert_eq!(mosaic.len(), hits.len() - 1);
        assert!(matches!(mosaic[0], Annotation::Mosaic { block: 14, .. }));
        let blur = build_redaction_annotations(&hits, RedactStyle::Blur, 14, 16.0);
        assert!(matches!(blur[0], Annotation::Blur { sigma, .. } if (sigma - 16.0).abs() < 1e-6));
        let solid = build_redaction_annotations(&hits, RedactStyle::Solid, 14, 16.0);
        assert!(matches!(solid[0], Annotation::Rect { filled: true, .. }));

        let query_hits = detect_query_matches(&spans, "ALICE.DEV");
        assert_eq!(query_hits.len(), 1);
        assert_eq!(query_hits[0].kind, SensitiveKind::SearchMatch);
        assert_eq!(query_hits[0].matched_text, "alice.dev");
    }
}
