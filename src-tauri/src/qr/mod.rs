//! R4:本地二维码识别。纯本地解码(不联网、无运行时资源),只解码二维码,
//! 不含一维条码。识别结果只展示,复制必须由用户显式触发——识别失败或
//! 无结果都不写剪贴板,也不打开任何链接。

use std::sync::Mutex;

use serde::Serialize;

use crate::capture::buffer::Frame;
use crate::clipboard;
use crate::i18n;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QrError {
    /// 图里没有二维码,或二维码无法解码出内容。
    NoCode,
    /// 解码过程失败(图像/线程错误),与"没有码"分开说明。
    Failed,
    /// 没有可用的冻结帧/预览帧。
    NoPreview,
    /// 没有可复制的当前结果(结果过期或请求文本不属于本次识别)。
    NoResult,
    /// 写入剪贴板失败。
    Copy,
}

impl QrError {
    pub fn key(&self) -> &'static str {
        match self {
            Self::NoCode => "error.qr.no_code",
            Self::Failed => "error.qr.failed",
            Self::NoPreview => "error.qr.no_preview",
            Self::NoResult => "error.qr.no_result",
            Self::Copy => "error.qr.copy",
        }
    }

    pub fn user_message(&self) -> String {
        i18n::t(self.key())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct QrCode {
    /// 解码原文。复制只按这段文本匹配,不使用矩形,也不打开链接。
    pub text: String,
    /// 码身轴对齐外接矩形,帧物理像素。没有可用矩形时宽高为 0。
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct QrPayload {
    /// 本次识别出的二维码内容,按发现顺序;文本与网址原样返回,不自动打开。
    pub contents: Vec<String>,
    /// 与 `contents` 对齐的外接矩形。复制仍只认文本。
    pub codes: Vec<QrCode>,
}

#[derive(Default)]
pub struct QrRuntime {
    inner: Mutex<QrInner>,
}

#[derive(Default)]
struct QrInner {
    last: Option<Vec<String>>,
}

impl QrRuntime {
    fn lock(&self) -> std::sync::MutexGuard<'_, QrInner> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn store(&self, contents: Option<Vec<String>>) {
        self.lock().last = contents;
    }

    /// 预览关闭时清空最近一次二维码识别结果，避免常驻保留文本。
    pub fn clear_last(&self) {
        self.store(None);
    }
}

/// 对已取到的冻结帧/预览帧做二维码识别,并把结果写入运行时。
pub fn recognize(runtime: &QrRuntime, frame: &Frame) -> Result<QrPayload, String> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        recognize_inner(runtime, frame)
    }))
    .unwrap_or_else(|_| Err(QrError::Failed.user_message()))
}

fn recognize_inner(runtime: &QrRuntime, frame: &Frame) -> Result<QrPayload, String> {
    match decode_frame(frame) {
        Ok(codes) => {
            let contents = codes
                .iter()
                .map(|code| code.text.clone())
                .collect::<Vec<_>>();
            log::info!(
                "qr recognized codes={} size={}x{}",
                contents.len(),
                frame.width,
                frame.height
            );
            runtime.store(Some(contents.clone()));
            Ok(QrPayload { contents, codes })
        }
        Err(error) => {
            log::warn!("qr failed kind={}", error.key());
            runtime.store(None);
            Err(error.user_message())
        }
    }
}

/// 面板「复制」:只接受本次识别结果中的单条原文或按换行拼接的全部原文
/// (不做空白裁剪,保留网址与大小写)。空串、过期结果与不属于本次识别的文本都不写剪贴板。
pub fn copy_content(runtime: &QrRuntime, text: &str) -> Result<String, String> {
    let accepted = {
        let inner = runtime.lock();
        let contents = inner
            .last
            .as_ref()
            .ok_or_else(|| QrError::NoResult.user_message())?;
        accepted_copy(contents, text).map_err(|error| error.user_message())?
    };
    clipboard::copy_text(&accepted).map_err(|_| QrError::Copy.user_message())?;
    Ok(accepted)
}

/// 校验请求复制的文本是否属于当前二维码结果（单条精确匹配，或多条 `\n` 拼接全文）。
pub fn is_accepted_copy(contents: &[String], requested: &str) -> bool {
    accepted_copy(contents, requested).is_ok()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct QrField {
    pub label_key: &'static str,
    pub value: String,
    pub primary_copy: bool,
}

/// 二维码结构化载荷（纯本地解析，绝不自动跳转或联网）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum QrStructured {
    Wifi {
        ssid: String,
        password: String,
        auth: String,
        hidden: bool,
    },
    Mailto {
        address: String,
        subject: Option<String>,
        body: Option<String>,
    },
    Tel {
        number: String,
    },
    Contact {
        name: Option<String>,
        phone: Option<String>,
        email: Option<String>,
        org: Option<String>,
        url: Option<String>,
    },
    Url {
        url: String,
    },
    Text,
}

impl QrStructured {
    pub fn kind_label_key(&self) -> &'static str {
        match self {
            Self::Wifi { .. } => "preview.qr_panel.kind.wifi",
            Self::Mailto { .. } => "preview.qr_panel.kind.mailto",
            Self::Tel { .. } => "preview.qr_panel.kind.tel",
            Self::Contact { .. } => "preview.qr_panel.kind.contact",
            Self::Url { .. } => "preview.qr_panel.kind.url",
            Self::Text => "preview.qr_panel.kind.text",
        }
    }

    /// 可供用户显式点击一键复制的关键结构化字段列表。
    pub fn copyable_fields(&self) -> Vec<QrField> {
        let mut fields = Vec::new();
        match self {
            Self::Wifi {
                ssid,
                password,
                auth,
                ..
            } => {
                if !ssid.is_empty() {
                    fields.push(QrField {
                        label_key: "preview.qr_panel.field.ssid",
                        value: ssid.clone(),
                        primary_copy: false,
                    });
                }
                if !password.is_empty() {
                    fields.push(QrField {
                        label_key: "preview.qr_panel.field.password",
                        value: password.clone(),
                        primary_copy: true,
                    });
                }
                if !auth.is_empty() {
                    fields.push(QrField {
                        label_key: "preview.qr_panel.field.auth",
                        value: auth.clone(),
                        primary_copy: false,
                    });
                }
            }
            Self::Mailto {
                address,
                subject,
                body,
            } => {
                if !address.is_empty() {
                    fields.push(QrField {
                        label_key: "preview.qr_panel.field.email",
                        value: address.clone(),
                        primary_copy: true,
                    });
                }
                if let Some(sub) = subject.as_ref().filter(|s| !s.is_empty()) {
                    fields.push(QrField {
                        label_key: "preview.qr_panel.field.subject",
                        value: sub.clone(),
                        primary_copy: false,
                    });
                }
                if let Some(b) = body.as_ref().filter(|s| !s.is_empty()) {
                    fields.push(QrField {
                        label_key: "preview.qr_panel.field.body",
                        value: b.clone(),
                        primary_copy: false,
                    });
                }
            }
            Self::Tel { number } => {
                if !number.is_empty() {
                    fields.push(QrField {
                        label_key: "preview.qr_panel.field.phone",
                        value: number.clone(),
                        primary_copy: true,
                    });
                }
            }
            Self::Contact {
                name,
                phone,
                email,
                org,
                url,
            } => {
                if let Some(v) = name.as_ref().filter(|s| !s.is_empty()) {
                    fields.push(QrField {
                        label_key: "preview.qr_panel.field.name",
                        value: v.clone(),
                        primary_copy: false,
                    });
                }
                if let Some(v) = phone.as_ref().filter(|s| !s.is_empty()) {
                    fields.push(QrField {
                        label_key: "preview.qr_panel.field.phone",
                        value: v.clone(),
                        primary_copy: true,
                    });
                }
                if let Some(v) = email.as_ref().filter(|s| !s.is_empty()) {
                    fields.push(QrField {
                        label_key: "preview.qr_panel.field.email",
                        value: v.clone(),
                        primary_copy: false,
                    });
                }
                if let Some(v) = org.as_ref().filter(|s| !s.is_empty()) {
                    fields.push(QrField {
                        label_key: "preview.qr_panel.field.org",
                        value: v.clone(),
                        primary_copy: false,
                    });
                }
                if let Some(v) = url.as_ref().filter(|s| !s.is_empty()) {
                    fields.push(QrField {
                        label_key: "preview.qr_panel.field.url",
                        value: v.clone(),
                        primary_copy: false,
                    });
                }
            }
            Self::Url { .. } | Self::Text => {}
        }
        fields
    }
}

/// 纯本地解析二维码结构化载荷（WIFI / mailto / tel / vCard / MECARD / http(s) URL）。
pub fn parse_structured(raw: &str) -> QrStructured {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return QrStructured::Text;
    }
    if let Some(wifi) = parse_wifi(trimmed) {
        return wifi;
    }
    if let Some(mailto) = parse_mailto(trimmed) {
        return mailto;
    }
    if let Some(tel) = parse_tel(trimmed) {
        return tel;
    }
    if let Some(contact) = parse_vcard(trimmed).or_else(|| parse_mecard(trimmed)) {
        return contact;
    }
    if trimmed.starts_with("https://") || trimmed.starts_with("http://") {
        return QrStructured::Url {
            url: trimmed.to_string(),
        };
    }
    QrStructured::Text
}

fn strip_prefix_ci<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    if text.len() >= prefix.len()
        && text.is_char_boundary(prefix.len())
        && text[..prefix.len()].eq_ignore_ascii_case(prefix)
    {
        Some(&text[prefix.len()..])
    } else {
        None
    }
}

/// 解析 `WIFI:T:WPA;S:OfficeNet;P:Secret123;H:true;;`，支持 `\;` `\:` `\\` `\,` 转义。
fn parse_wifi(text: &str) -> Option<QrStructured> {
    let rest = strip_prefix_ci(text, "WIFI:")?;
    let mut ssid = String::new();
    let mut password = String::new();
    let mut auth = String::new();
    let mut hidden = false;
    for part in split_escaped(rest, ';') {
        if part.is_empty() {
            continue;
        }
        let Some((key, val)) = split_key_value_escaped(&part, ':') else {
            continue;
        };
        match key.to_ascii_uppercase().as_str() {
            "S" => ssid = val,
            "P" => password = val,
            "T" => auth = val,
            "H" => hidden = val.eq_ignore_ascii_case("true") || val == "1",
            _ => {}
        }
    }
    if ssid.is_empty() && password.is_empty() && auth.is_empty() {
        return None;
    }
    Some(QrStructured::Wifi {
        ssid,
        password,
        auth,
        hidden,
    })
}

fn parse_mailto(text: &str) -> Option<QrStructured> {
    let rest = strip_prefix_ci(text, "mailto:")?;
    let (addr, query) = match rest.split_once('?') {
        Some((a, q)) => (a.trim(), Some(q)),
        None => (rest.trim(), None),
    };
    if addr.is_empty() {
        return None;
    }
    let mut subject = None;
    let mut body = None;
    if let Some(q) = query {
        for pair in q.split('&') {
            if let Some((k, v)) = pair.split_once('=') {
                let decoded = percent_decode(v);
                if k.eq_ignore_ascii_case("subject") && !decoded.is_empty() {
                    subject = Some(decoded);
                } else if k.eq_ignore_ascii_case("body") && !decoded.is_empty() {
                    body = Some(decoded);
                }
            }
        }
    }
    Some(QrStructured::Mailto {
        address: percent_decode(addr),
        subject,
        body,
    })
}

fn parse_tel(text: &str) -> Option<QrStructured> {
    let rest = strip_prefix_ci(text, "tel:")?.trim();
    if rest.is_empty() {
        return None;
    }
    Some(QrStructured::Tel {
        number: rest.to_string(),
    })
}

fn parse_vcard(text: &str) -> Option<QrStructured> {
    let upper_head: String = text.chars().take(16).collect::<String>().to_ascii_uppercase();
    if !upper_head.starts_with("BEGIN:VCARD") {
        return None;
    }
    let mut name = None;
    let mut fallback_n = None;
    let mut phone = None;
    let mut email = None;
    let mut org = None;
    let mut url = None;
    for raw_line in text.lines() {
        let line = raw_line.trim();
        let Some((left, value)) = line.split_once(':') else {
            continue;
        };
        let prop = left.split(';').next().unwrap_or("").to_ascii_uppercase();
        let val = value.trim();
        if val.is_empty() {
            continue;
        }
        match prop.as_str() {
            "FN" if name.is_none() => name = Some(val.to_string()),
            "N" if fallback_n.is_none() => {
                let parts: Vec<&str> = val.split(';').filter(|p| !p.trim().is_empty()).collect();
                if !parts.is_empty() {
                    fallback_n = Some(parts.join(" "));
                }
            }
            "TEL" if phone.is_none() => phone = Some(val.to_string()),
            "EMAIL" if email.is_none() => email = Some(val.to_string()),
            "ORG" if org.is_none() => org = Some(val.replace(';', " ").trim().to_string()),
            "URL" if url.is_none() => url = Some(val.to_string()),
            _ => {}
        }
    }
    let name = name.or(fallback_n);
    if name.is_none() && phone.is_none() && email.is_none() && org.is_none() {
        return None;
    }
    Some(QrStructured::Contact {
        name,
        phone,
        email,
        org,
        url,
    })
}

fn parse_mecard(text: &str) -> Option<QrStructured> {
    let rest = strip_prefix_ci(text, "MECARD:")?;
    let mut name = None;
    let mut phone = None;
    let mut email = None;
    let mut org = None;
    let mut url = None;
    for part in split_escaped(rest, ';') {
        if part.is_empty() {
            continue;
        }
        let Some((key, val)) = split_key_value_escaped(&part, ':') else {
            continue;
        };
        let val = val.trim().to_string();
        if val.is_empty() {
            continue;
        }
        match key.to_ascii_uppercase().as_str() {
            "N" if name.is_none() => name = Some(val),
            "TEL" if phone.is_none() => phone = Some(val),
            "EMAIL" if email.is_none() => email = Some(val),
            "ORG" if org.is_none() => org = Some(val),
            "URL" if url.is_none() => url = Some(val),
            _ => {}
        }
    }
    if name.is_none() && phone.is_none() && email.is_none() && org.is_none() {
        return None;
    }
    Some(QrStructured::Contact {
        name,
        phone,
        email,
        org,
        url,
    })
}

fn split_escaped(input: &str, delim: char) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut escaped = false;
    for ch in input.chars() {
        if escaped {
            cur.push('\\');
            cur.push(ch);
            escaped = false;
        } else if ch == '\\' {
            escaped = true;
        } else if ch == delim {
            out.push(std::mem::take(&mut cur));
        } else {
            cur.push(ch);
        }
    }
    if escaped {
        cur.push('\\');
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn split_key_value_escaped(input: &str, sep: char) -> Option<(String, String)> {
    let (k, v) = input.split_once(sep)?;
    Some((k.trim().to_string(), unescape_qr_field(v)))
}

fn unescape_qr_field(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            if let Some(next) = chars.next() {
                out.push(next);
            }
        } else {
            out.push(ch);
        }
    }
    out
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_nibble(bytes[i + 1]), hex_nibble(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        } else if bytes[i] == b'+' {
            out.push(b' ');
            i += 1;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| input.to_string())
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// 复制校验(纯逻辑):请求文本必须精确出现在本次识别结果里，或是多条识别结果按 `\n` 拼接的全文，
/// 或是本次结果中解析出的结构化关键字段值（如 WiFi 密码、邮箱、电话）；空串拒绝。
fn accepted_copy(contents: &[String], requested: &str) -> Result<String, QrError> {
    if requested.is_empty() || contents.is_empty() {
        return Err(QrError::NoResult);
    }
    if let Some(found) = contents
        .iter()
        .find(|content| content.as_str() == requested)
    {
        return Ok(found.clone());
    }
    if contents.len() >= 2 {
        let joined = contents.join("\n");
        if joined == requested {
            return Ok(joined);
        }
    }
    for content in contents {
        let parsed = parse_structured(content);
        if parsed
            .copyable_fields()
            .into_iter()
            .any(|field| field.value == requested)
        {
            return Ok(requested.to_string());
        }
    }
    Err(QrError::NoResult)
}

/// 对整帧做灰度化与二维码检测、解码。常规亮度解码为空时自动执行反色（及低对比度拉伸反色）
/// 回退识别，支持深色背景上的浅色二维码；每枚码带上轴对齐外接矩形。
pub fn decode_frame(frame: &crate::capture::buffer::Frame) -> Result<Vec<QrCode>, QrError> {
    let width = frame.width as usize;
    let height = frame.height as usize;
    let expected = width
        .checked_mul(height)
        .and_then(|pixels| pixels.checked_mul(4));
    if width == 0 || height == 0 || expected.is_none_or(|expected| frame.rgba.len() < expected) {
        return Err(QrError::Failed);
    }
    let rgba = &frame.rgba;
    // 1) 常规灰度解码
    let codes = decode_with_luma(width, height, frame.width as i32, frame.height as i32, |x, y| {
        let index = (y * width + x) * 4;
        luma(rgba[index], rgba[index + 1], rgba[index + 2])
    });
    if !codes.is_empty() {
        return Ok(codes);
    }

    // 2) 反色回退解码（支持深底浅码二维码）
    let inverted = decode_with_luma(
        width,
        height,
        frame.width as i32,
        frame.height as i32,
        |x, y| {
            let index = (y * width + x) * 4;
            255u8.saturating_sub(luma(rgba[index], rgba[index + 1], rgba[index + 2]))
        },
    );
    if !inverted.is_empty() {
        return Ok(inverted);
    }

    // 3) 对比度拉伸反色回退（深灰底淡灰码等低对比度深色场景）
    let mut min_l = 255u8;
    let mut max_l = 0u8;
    let step = (width * height / 16_384).max(1);
    for px_idx in (0..width * height).step_by(step) {
        let base = px_idx * 4;
        let l = luma(rgba[base], rgba[base + 1], rgba[base + 2]);
        min_l = min_l.min(l);
        max_l = max_l.max(l);
    }
    let span = max_l.saturating_sub(min_l);
    if (12..220).contains(&span) {
        let span_u32 = u32::from(span);
        let stretched = decode_with_luma(
            width,
            height,
            frame.width as i32,
            frame.height as i32,
            |x, y| {
                let index = (y * width + x) * 4;
                let l = luma(rgba[index], rgba[index + 1], rgba[index + 2]);
                let norm = (u32::from(l.saturating_sub(min_l)) * 255 / span_u32).min(255) as u8;
                255u8.saturating_sub(norm)
            },
        );
        if !stretched.is_empty() {
            return Ok(stretched);
        }
    }

    Err(QrError::NoCode)
}

fn decode_with_luma(
    width: usize,
    height: usize,
    frame_w: i32,
    frame_h: i32,
    luma_fn: impl Fn(usize, usize) -> u8,
) -> Vec<QrCode> {
    let mut prepared = rqrr::PreparedImage::prepare_from_greyscale(width, height, luma_fn);
    let mut codes = Vec::new();
    let mut grids = prepared.detect_grids();
    for grid in grids.iter_mut() {
        let Ok((_meta, text)) = grid.decode() else {
            continue;
        };
        if text.is_empty() {
            continue;
        }
        let (x, y, bounds_width, bounds_height) =
            axis_aligned_bounds(grid.bounds, frame_w, frame_h);
        codes.push(QrCode {
            text,
            x,
            y,
            width: bounds_width,
            height: bounds_height,
        });
    }
    codes
}

/// 四角点的轴对齐外接矩形,并钳进帧内。点序是 rqrr 的
/// [左上, 右上, 右下, 左下];宽或高为 0 表示没有可用位置。
fn axis_aligned_bounds(
    bounds: [rqrr::Point; 4],
    frame_w: i32,
    frame_h: i32,
) -> (i32, i32, i32, i32) {
    let min_x = bounds.iter().map(|point| point.x).min().unwrap_or(0);
    let min_y = bounds.iter().map(|point| point.y).min().unwrap_or(0);
    let max_x = bounds.iter().map(|point| point.x).max().unwrap_or(0);
    let max_y = bounds.iter().map(|point| point.y).max().unwrap_or(0);
    let limit_x = frame_w.max(0);
    let limit_y = frame_h.max(0);
    let x0 = min_x.clamp(0, limit_x);
    let y0 = min_y.clamp(0, limit_y);
    let x1 = max_x.clamp(x0, limit_x);
    let y1 = max_y.clamp(y0, limit_y);
    (x0, y0, x1 - x0, y1 - y0)
}

/// ITU-R BT.601 灰度:整数近似 0.299R + 0.587G + 0.114B。
fn luma(r: u8, g: u8, b: u8) -> u8 {
    ((u32::from(r) * 299 + u32::from(g) * 587 + u32::from(b) * 114) / 1000) as u8
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capture::buffer::{accept_buffer, Frame, RawBuffer};
    use std::path::PathBuf;

    /// 用纯 Rust 编码器生成样例二维码帧(白底黑码 + 静区 + 放大倍数),
    /// 与产品解码路径共用同一帧结构。
    fn qr_frame(text: &str, scale: u32) -> Frame {
        use qrcode::{Color, QrCode};

        let code = QrCode::new(text.as_bytes()).expect("sample qr encodes");
        let modules = code.width() as u32;
        let quiet = 4u32;
        let size = (modules + quiet * 2) * scale;
        let mut bytes = vec![255u8; (size * size * 4) as usize];
        for px in bytes.chunks_exact_mut(4) {
            px[3] = 255;
        }
        let colors = code.to_colors();
        for my in 0..modules {
            for mx in 0..modules {
                if colors[(my * modules + mx) as usize] != Color::Dark {
                    continue;
                }
                for dy in 0..scale {
                    for dx in 0..scale {
                        let x = (mx + quiet) * scale + dx;
                        let y = (my + quiet) * scale + dy;
                        let index = ((y * size + x) * 4) as usize;
                        bytes[index..index + 3].copy_from_slice(&[0, 0, 0]);
                    }
                }
            }
        }
        accept_buffer(RawBuffer::ready(size, size, bytes)).expect("sample frame")
    }

    fn blank_frame(size: u32) -> Frame {
        let mut bytes = vec![255u8; (size * size * 4) as usize];
        for px in bytes.chunks_exact_mut(4) {
            px[3] = 255;
        }
        accept_buffer(RawBuffer::ready(size, size, bytes)).expect("blank frame")
    }

    #[test]
    fn decode_generated_qr_returns_exact_content_and_bounds() {
        let frame = qr_frame("https://example.com/二维码", 4);
        let codes = decode_frame(&frame).expect("sample decodes");
        assert_eq!(codes.len(), 1);
        assert_eq!(codes[0].text, "https://example.com/二维码");
        assert!(codes[0].width > 0 && codes[0].height > 0);
        assert!(codes[0].x >= 0 && codes[0].y >= 0);
        assert!(codes[0].x + codes[0].width <= frame.width as i32);
        assert!(codes[0].y + codes[0].height <= frame.height as i32);
        // 静区留白,外接矩形应盖住码身中心,而不是整幅白底或贴死边缘。
        let mid = frame.width as i32 / 2;
        let center_x = codes[0].x + codes[0].width / 2;
        let center_y = codes[0].y + codes[0].height / 2;
        assert!((center_x - mid).abs() < frame.width as i32 / 5);
        assert!((center_y - mid).abs() < frame.height as i32 / 5);
        assert!(codes[0].width > frame.width as i32 / 3);
        assert!(codes[0].height > frame.height as i32 / 3);
        assert!(codes[0].width < frame.width as i32);
        assert!(codes[0].height < frame.height as i32);
    }

    #[test]
    fn qr_bounds_are_axis_aligned_and_clamped_to_the_frame() {
        let bounds = [
            rqrr::Point { x: -4, y: 2 },
            rqrr::Point { x: 30, y: -3 },
            rqrr::Point { x: 28, y: 40 },
            rqrr::Point { x: 1, y: 36 },
        ];
        assert_eq!(axis_aligned_bounds(bounds, 32, 32), (0, 0, 30, 32));
    }

    #[test]
    fn decode_blank_frame_reports_no_code() {
        assert_eq!(decode_frame(&blank_frame(96)), Err(QrError::NoCode));
    }

    #[test]
    fn decode_degenerate_frame_reports_failure() {
        let frame = Frame {
            width: 0,
            height: 0,
            rgba: Vec::new(),
            scale: 1.0,
        };
        assert_eq!(decode_frame(&frame), Err(QrError::Failed));
    }

    #[test]
    fn copy_accepts_only_current_contents_and_never_blank() {
        let contents = vec!["https://example.com".to_string(), "普通文本".to_string()];
        assert_eq!(
            accepted_copy(&contents, "https://example.com"),
            Ok("https://example.com".to_string())
        );
        assert_eq!(
            accepted_copy(&contents, "普通文本"),
            Ok("普通文本".to_string())
        );
        assert_eq!(
            accepted_copy(&contents, "https://example.com\n普通文本"),
            Ok("https://example.com\n普通文本".to_string())
        );
        assert!(is_accepted_copy(&contents, "https://example.com\n普通文本"));
        assert_eq!(
            accepted_copy(&contents, "普通文本\nhttps://example.com"),
            Err(QrError::NoResult)
        );
        assert_eq!(accepted_copy(&contents, ""), Err(QrError::NoResult));
        assert_eq!(accepted_copy(&contents, "不存在"), Err(QrError::NoResult));
        assert_eq!(accepted_copy(&[], "任意"), Err(QrError::NoResult));
    }

    #[test]
    fn luma_matches_bt601_weights() {
        assert_eq!(luma(0, 0, 0), 0);
        assert_eq!(luma(255, 255, 255), 255);
        assert_eq!(luma(255, 0, 0), 76);
        assert_eq!(luma(0, 255, 0), 149);
        assert_eq!(luma(0, 0, 255), 29);
    }

    #[test]
    fn qr_sources_do_not_open_network() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src/qr");
        for entry in std::fs::read_dir(&root).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("rs") {
                continue;
            }
            let src = std::fs::read_to_string(&path).unwrap();
            let code = src.split("#[cfg(test)]").next().unwrap_or(&src);
            assert!(!code.contains("reqwest"), "{}", path.display());
            assert!(!code.contains("ureq"), "{}", path.display());
            assert!(!code.contains("std::net"), "{}", path.display());
            assert!(!code.contains("TcpStream"), "{}", path.display());
            // 不自动打开链接:解码模块不引用系统打开器。
            assert!(!code.contains("opener"), "{}", path.display());
            assert!(!code.contains("Command::new"), "{}", path.display());
        }
    }

    #[test]
    fn product_messages_cover_no_code_failure_and_copy() {
        assert!(QrError::NoCode.user_message().contains("没有识别到二维码"));
        assert!(QrError::NoResult.user_message().contains("二维码内容"));
        assert!(QrError::Failed.user_message().contains("无法识别"));
        assert!(QrError::Copy.user_message().contains("剪贴板"));
    }

    #[test]
    fn clear_last_invalidates_cached_qr_results() {
        let runtime = QrRuntime::default();
        runtime.store(Some(vec!["https://example.com".into()]));
        assert!(runtime.lock().last.is_some());
        runtime.clear_last();
        assert!(runtime.lock().last.is_none());
    }

    #[test]
    fn decode_inverted_light_on_dark_qr_succeeds() {
        let mut frame = qr_frame("WIFI:T:WPA;S:OfficeNet;P:Secret123;;", 4);
        for px in frame.rgba.chunks_exact_mut(4) {
            px[0] = 255 - px[0];
            px[1] = 255 - px[1];
            px[2] = 255 - px[2];
        }
        let codes = decode_frame(&frame).expect("inverted light-on-dark qr decodes");
        assert_eq!(codes.len(), 1);
        assert_eq!(codes[0].text, "WIFI:T:WPA;S:OfficeNet;P:Secret123;;");
    }

    #[test]
    fn structured_qr_parses_wifi_mailto_tel_vcard_and_mecard() {
        let wifi = parse_structured("WIFI:T:WPA;S:Office\\;Net;P:Secret123;H:true;;");
        assert_eq!(
            wifi,
            QrStructured::Wifi {
                ssid: "Office;Net".into(),
                password: "Secret123".into(),
                auth: "WPA".into(),
                hidden: true,
            }
        );
        let contents = vec!["WIFI:T:WPA;S:Office\\;Net;P:Secret123;H:true;;".to_string()];
        assert_eq!(accepted_copy(&contents, "Secret123"), Ok("Secret123".into()));
        assert_eq!(accepted_copy(&contents, "Office;Net"), Ok("Office;Net".into()));
        assert_eq!(accepted_copy(&contents, "WrongPass"), Err(QrError::NoResult));

        let mailto = parse_structured("mailto:alice@example.com?subject=Hello%20World&body=Hi");
        assert_eq!(
            mailto,
            QrStructured::Mailto {
                address: "alice@example.com".into(),
                subject: Some("Hello World".into()),
                body: Some("Hi".into()),
            }
        );

        let tel = parse_structured("tel:+8613800138000");
        assert_eq!(
            tel,
            QrStructured::Tel {
                number: "+8613800138000".into(),
            }
        );

        let vcard = parse_structured(
            "BEGIN:VCARD\nVERSION:3.0\nFN:Alice Chen\nTEL;TYPE=CELL:13800138000\nEMAIL:alice@example.com\nORG:Cropmark\nEND:VCARD",
        );
        assert_eq!(
            vcard,
            QrStructured::Contact {
                name: Some("Alice Chen".into()),
                phone: Some("13800138000".into()),
                email: Some("alice@example.com".into()),
                org: Some("Cropmark".into()),
                url: None,
            }
        );

        let mecard = parse_structured("MECARD:N:Bob;TEL:555-1234;EMAIL:bob@example.com;;");
        assert_eq!(
            mecard,
            QrStructured::Contact {
                name: Some("Bob".into()),
                phone: Some("555-1234".into()),
                email: Some("bob@example.com".into()),
                org: None,
                url: None,
            }
        );
    }
}
