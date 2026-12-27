//! R4:本地二维码识别。纯本地解码(不联网、无运行时资源),只解码二维码,
//! 不含一维条码。识别结果只展示,复制必须由用户显式触发——识别失败或
//! 无结果都不写剪贴板,也不打开任何链接。

use std::sync::Mutex;

use serde::Serialize;

use cropmark_core::buffer::Frame;
use cropmark_core::i18n;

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

    /// 预览几何变换/裁剪过滤后同步更新允许复制的二维码文本列表。
    pub fn store_contents(&self, contents: Option<Vec<String>>) {
        self.store(contents);
    }
}

/// R7:按 `FrameTransform`（旋转、翻转、裁剪）重映射二维码定位框；
/// 裁剪后完全落在目标画幅之外的二维码将被移除，部分在框内则钳制至新画幅边界。
pub fn remap_codes(
    codes: &[QrCode],
    transform: crate::annotate::FrameTransform,
    new_width: u32,
    new_height: u32,
) -> Vec<QrCode> {
    let max_w = f64::from(new_width);
    let max_h = f64::from(new_height);
    let is_crop = matches!(transform, crate::annotate::FrameTransform::Crop { .. });
    let mut out = Vec::with_capacity(codes.len());
    for code in codes {
        if code.width <= 0 || code.height <= 0 {
            if !is_crop {
                out.push(code.clone());
            }
            continue;
        }
        let (nx, ny, nw, nh) = transform.map_bounds(
            f64::from(code.x),
            f64::from(code.y),
            f64::from(code.width),
            f64::from(code.height),
        );
        let x0 = nx.round().clamp(0.0, max_w) as i32;
        let y0 = ny.round().clamp(0.0, max_h) as i32;
        let x1 = (nx + nw).round().clamp(0.0, max_w) as i32;
        let y1 = (ny + nh).round().clamp(0.0, max_h) as i32;
        let rw = x1 - x0;
        let rh = y1 - y0;
        if rw <= 0 || rh <= 0 {
            continue;
        }
        out.push(QrCode {
            text: code.text.clone(),
            x: x0,
            y: y0,
            width: rw,
            height: rh,
        });
    }
    out
}

/// 按 `FrameTransform` 同步重映射完整 `QrPayload`，并剔除被裁剪出画幅的条目。
pub fn remap_payload(
    payload: &QrPayload,
    transform: crate::annotate::FrameTransform,
    new_width: u32,
    new_height: u32,
) -> QrPayload {
    let codes = remap_codes(&payload.codes, transform, new_width, new_height);
    let contents = codes.iter().map(|c| c.text.clone()).collect();
    QrPayload { contents, codes }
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
/// 校验请求复制的文本是否属于最近一次二维码识别结果（不含剪贴板写入）。
pub fn validate_copy_content(runtime: &QrRuntime, text: &str) -> Result<String, String> {
    let inner = runtime.lock();
    let contents = inner
        .last
        .as_ref()
        .ok_or_else(|| QrError::NoResult.user_message())?;
    accepted_copy(contents, text).map_err(|error| error.user_message())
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

/// 对整帧做灰度化与二维码检测、解码。常规亮度解码为空时依次执行：
/// 1) 常规灰度；2) 反色（深底浅码）；3) 浅底低对比度正向拉伸；
/// 4) 深底低对比度反色拉伸；5) 小尺寸/低清码 2× 放大重试（含正向拉伸与反色）。
///
/// 每枚码带上映射回原帧物理像素的轴对齐外接矩形。
pub fn decode_frame(frame: &cropmark_core::buffer::Frame) -> Result<Vec<QrCode>, QrError> {
    let width = frame.width as usize;
    let height = frame.height as usize;
    let expected = width
        .checked_mul(height)
        .and_then(|pixels| pixels.checked_mul(4));
    if width == 0 || height == 0 || expected.is_none_or(|expected| frame.rgba.len() < expected) {
        return Err(QrError::Failed);
    }
    let rgba = &frame.rgba;
    let frame_w = frame.width as i32;
    let frame_h = frame.height as i32;

    // 1) 常规灰度解码
    let codes = decode_with_luma(width, height, frame_w, frame_h, 1, |x, y| {
        let index = (y * width + x) * 4;
        luma(rgba[index], rgba[index + 1], rgba[index + 2])
    });
    if !codes.is_empty() {
        return Ok(codes);
    }

    // 2) 反色回退解码（支持深底浅码二维码）
    let inverted = decode_with_luma(width, height, frame_w, frame_h, 1, |x, y| {
        let index = (y * width + x) * 4;
        255u8.saturating_sub(luma(rgba[index], rgba[index + 1], rgba[index + 2]))
    });
    if !inverted.is_empty() {
        return Ok(inverted);
    }

    // 估算亮度范围，供低对比度正向/反色拉伸使用
    let mut min_l = 255u8;
    let mut max_l = 0u8;
    let step = (width * height / 32_768).max(1);
    for px_idx in (0..width * height).step_by(step) {
        let base = px_idx * 4;
        let l = luma(rgba[base], rgba[base + 1], rgba[base + 2]);
        min_l = min_l.min(l);
        max_l = max_l.max(l);
    }
    let span = max_l.saturating_sub(min_l);
    let low_contrast = (8..230).contains(&span);

    // 3) 浅底低对比度正向拉伸回退（R7：浅灰底浅色码）
    if low_contrast {
        let span_u32 = u32::from(span);
        let forward_stretched = decode_with_luma(width, height, frame_w, frame_h, 1, |x, y| {
            let index = (y * width + x) * 4;
            let l = luma(rgba[index], rgba[index + 1], rgba[index + 2]);
            (u32::from(l.saturating_sub(min_l)) * 255 / span_u32).min(255) as u8
        });
        if !forward_stretched.is_empty() {
            return Ok(forward_stretched);
        }

        // 4) 对比度拉伸反色回退（深灰底淡灰码等低对比度深色场景）
        let inverted_stretched = decode_with_luma(width, height, frame_w, frame_h, 1, |x, y| {
            let index = (y * width + x) * 4;
            let l = luma(rgba[index], rgba[index + 1], rgba[index + 2]);
            let norm = (u32::from(l.saturating_sub(min_l)) * 255 / span_u32).min(255) as u8;
            255u8.saturating_sub(norm)
        });
        if !inverted_stretched.is_empty() {
            return Ok(inverted_stretched);
        }
    }

    // 5) 小尺寸/低清二维码 2× 放大重试（R7：有界分辨率保护防 OOM）
    const MAX_UPSCALE_EDGE: usize = 1600;
    const MAX_UPSCALE_PIXELS: usize = 2_000_000;
    if width.max(height) <= MAX_UPSCALE_EDGE && width.saturating_mul(height) <= MAX_UPSCALE_PIXELS {
        let w2 = width * 2;
        let h2 = height * 2;
        let upscaled = decode_with_luma(w2, h2, frame_w, frame_h, 2, |x, y| {
            let index = ((y / 2) * width + (x / 2)) * 4;
            luma(rgba[index], rgba[index + 1], rgba[index + 2])
        });
        if !upscaled.is_empty() {
            return Ok(upscaled);
        }
        if low_contrast {
            let span_u32 = u32::from(span);
            let upscaled_forward = decode_with_luma(w2, h2, frame_w, frame_h, 2, |x, y| {
                let index = ((y / 2) * width + (x / 2)) * 4;
                let l = luma(rgba[index], rgba[index + 1], rgba[index + 2]);
                (u32::from(l.saturating_sub(min_l)) * 255 / span_u32).min(255) as u8
            });
            if !upscaled_forward.is_empty() {
                return Ok(upscaled_forward);
            }
        }
        let upscaled_inverted = decode_with_luma(w2, h2, frame_w, frame_h, 2, |x, y| {
            let index = ((y / 2) * width + (x / 2)) * 4;
            255u8.saturating_sub(luma(rgba[index], rgba[index + 1], rgba[index + 2]))
        });
        if !upscaled_inverted.is_empty() {
            return Ok(upscaled_inverted);
        }
    }

    Err(QrError::NoCode)
}

fn decode_with_luma(
    width: usize,
    height: usize,
    frame_w: i32,
    frame_h: i32,
    coord_div: i32,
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
            axis_aligned_bounds(grid.bounds, frame_w, frame_h, coord_div);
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
    coord_div: i32,
) -> (i32, i32, i32, i32) {
    let div = coord_div.max(1);
    let min_x = bounds.iter().map(|point| point.x / div).min().unwrap_or(0);
    let min_y = bounds.iter().map(|point| point.y / div).min().unwrap_or(0);
    let max_x = bounds
        .iter()
        .map(|point| (point.x + div - 1) / div)
        .max()
        .unwrap_or(0);
    let max_y = bounds
        .iter()
        .map(|point| (point.y + div - 1) / div)
        .max()
        .unwrap_or(0);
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
    use cropmark_core::buffer::{accept_buffer, RawBuffer};
    use qrcode::{Color, QrCode as QrGen};

    fn render_qr(text: &str, scale: u32, dark: [u8; 4], light: [u8; 4]) -> Frame {
        let code = QrGen::new(text.as_bytes()).expect("qr");
        let modules = code.width() as u32;
        let quiet = 4u32;
        let side = (modules + quiet * 2) * scale;
        let mut rgba = Vec::with_capacity((side * side * 4) as usize);
        for y in 0..side {
            for x in 0..side {
                let mx = x / scale;
                let my = y / scale;
                let is_dark = mx >= quiet
                    && my >= quiet
                    && mx < quiet + modules
                    && my < quiet + modules
                    && code[((mx - quiet) as usize, (my - quiet) as usize)] == Color::Dark;
                rgba.extend_from_slice(if is_dark { &dark } else { &light });
            }
        }
        accept_buffer(RawBuffer::ready(side, side, rgba)).expect("frame")
    }

    #[test]
    fn qr_decodes_standard_inverted_and_rejects_blank() {
        let standard = render_qr("https://example.com/cropmark", 4, [0, 0, 0, 255], [255, 255, 255, 255]);
        let codes = decode_frame(&standard).expect("decode standard");
        assert_eq!(codes.len(), 1);
        assert_eq!(codes[0].text, "https://example.com/cropmark");
        assert!(codes[0].width > 0 && codes[0].height > 0);

        let inverted = render_qr("dark-theme-qr", 4, [240, 240, 240, 255], [16, 20, 28, 255]);
        let inv_codes = decode_frame(&inverted).expect("decode inverted");
        assert_eq!(inv_codes[0].text, "dark-theme-qr");

        let blank = accept_buffer(RawBuffer::ready(64, 64, vec![255; 64 * 64 * 4])).expect("blank");
        assert_eq!(decode_frame(&blank).unwrap_err(), QrError::NoCode);
    }

    #[test]
    fn qr_copy_validation_and_structured_field_parsing() {
        let runtime = QrRuntime::default();
        assert!(validate_copy_content(&runtime, "anything").is_err());

        let frame = render_qr("WIFI:T:WPA;S:Studio;P:secret123;H:false;;", 4, [0, 0, 0, 255], [255, 255, 255, 255]);
        let payload = recognize(&runtime, &frame).expect("recognize");
        assert_eq!(payload.contents.len(), 1);
        assert_eq!(
            validate_copy_content(&runtime, &payload.contents[0]).as_deref(),
            Ok("WIFI:T:WPA;S:Studio;P:secret123;H:false;;")
        );
        assert!(validate_copy_content(&runtime, "not-in-result").is_err());
        runtime.clear_last();
        assert!(validate_copy_content(&runtime, &payload.contents[0]).is_err());

        match parse_structured("WIFI:T:WPA;S:Studio;P:secret123;H:true;;") {
            QrStructured::Wifi { ssid, password, auth, hidden } => {
                assert_eq!(ssid, "Studio");
                assert_eq!(password, "secret123");
                assert_eq!(auth, "WPA");
                assert!(hidden);
            }
            other => panic!("expected Wifi, got {other:?}"),
        }
        assert!(matches!(parse_structured("https://cropmark.app"), QrStructured::Url { .. }));
    }

    #[test]
    fn qr_decodes_low_contrast_light_small_2x_and_remaps_bounds() {
        // 1) 浅底低对比度正向拉伸（浅灰码在浅白底上）
        let low_contrast_light = render_qr(
            "light-low-contrast-qr",
            4,
            [204, 206, 210, 255],
            [244, 246, 248, 255],
        );
        let light_codes = decode_frame(&low_contrast_light).expect("decode low contrast light");
        assert_eq!(light_codes[0].text, "light-low-contrast-qr");

        // 2) 小尺寸 1px/module 二维码经 2× 放大重试成功解码且坐标回映射到 1× 帧内
        let tiny = render_qr("tiny-1px-qr", 1, [0, 0, 0, 255], [255, 255, 255, 255]);
        let tiny_codes = decode_frame(&tiny).expect("decode tiny 1px qr");
        assert_eq!(tiny_codes[0].text, "tiny-1px-qr");
        assert!(tiny_codes[0].width > 0 && tiny_codes[0].width <= tiny.width as i32);
        assert!(tiny_codes[0].height > 0 && tiny_codes[0].height <= tiny.height as i32);

        // 3) FrameTransform 重映射（旋转、翻转、裁剪剔除框外码）
        let sample = vec![
            QrCode {
                text: "inside".into(),
                x: 10,
                y: 20,
                width: 30,
                height: 40,
            },
            QrCode {
                text: "outside".into(),
                x: 120,
                y: 20,
                width: 30,
                height: 40,
            },
        ];

        // 顺时针旋转 90° (200x100 -> 100x200)
        let cw = remap_codes(
            &sample,
            crate::annotate::FrameTransform::RotateCw { height: 100.0 },
            100,
            200,
        );
        assert_eq!(cw.len(), 2);
        assert_eq!((cw[0].x, cw[0].y, cw[0].width, cw[0].height), (40, 10, 40, 30));

        // 水平翻转 (200x100)
        let fh = remap_codes(
            &sample,
            crate::annotate::FrameTransform::FlipHorizontal { width: 200.0 },
            200,
            100,
        );
        assert_eq!((fh[0].x, fh[0].y, fh[0].width, fh[0].height), (160, 20, 30, 40));

        // 垂直翻转 (200x100)
        let fv = remap_codes(
            &sample,
            crate::annotate::FrameTransform::FlipVertical { height: 100.0 },
            200,
            100,
        );
        assert_eq!((fv[0].x, fv[0].y, fv[0].width, fv[0].height), (10, 40, 30, 40));

        // 裁剪到 [0..80, 0..80]：仅保留 inside，移除 outside
        let cropped = remap_codes(
            &sample,
            crate::annotate::FrameTransform::Crop { dx: -5.0, dy: -10.0 },
            80,
            80,
        );
        assert_eq!(cropped.len(), 1);
        assert_eq!(cropped[0].text, "inside");
        assert_eq!((cropped[0].x, cropped[0].y, cropped[0].width, cropped[0].height), (5, 10, 30, 40));
    }
}
