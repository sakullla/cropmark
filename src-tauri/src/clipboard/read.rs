//! R8/R5 剪贴板读取(ADR-9):图片优先,其次本地图片文件列表,再其次纯文本;空/不支持格式由调用方提示。
//!
//! - arboard 直接给出 RGBA 图片数据(Windows 上读注册的 PNG 格式与 CF_DIBV5);
//! - Windows 额外回退传统 CF_DIB 与 `CF_HDROP` (`FileList`) 本地图片文件列表;
//! - macOS 支持 `NSPasteboard` `NSURL` 图片文件列表;
//! - Linux 支持 X11 `text/uri-list` 与 `file://` URI 列表;
//! - 超 8K 本地图片按比例安全降采样,防止单张超大原图撑爆内存。

use std::path::{Path, PathBuf};

use arboard::Clipboard;

use crate::capture::buffer::{accept_buffer, Frame, RawBuffer};
use crate::i18n;

/// 本地图片文件贴图的单边分辨率安全上限（8K），超出时等比降采样。
pub const MAX_IMAGE_FILE_SIDE: u32 = 8192;
/// 本地图片文件读取字节上限（128 MiB），防止恶意/损坏巨型文件耗尽内存。
const MAX_IMAGE_FILE_BYTES: u64 = 128 * 1024 * 1024;

#[derive(Debug, Clone)]
pub enum ClipboardContent {
    Image(Frame),
    /// 从剪贴板文件列表/URI 解码得到的本地图片；`downsampled` 表示超出 8K 已安全降采样。
    ImageFile {
        frame: Frame,
        downsampled: bool,
    },
    Text(String),
    /// 剪贴板有内容,但既不是可解码图片也不是非空文本。
    Unsupported,
    /// 剪贴板为空(或只有空白文本)。
    Empty,
}

/// `Frame` 不实现 `PartialEq`(避免改动采集缓冲类型);判定/测试按像素比较。
impl PartialEq for ClipboardContent {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Image(left), Self::Image(right)) => {
                left.width == right.width
                    && left.height == right.height
                    && left.rgba == right.rgba
                    && left.scale == right.scale
            }
            (
                Self::ImageFile {
                    frame: left,
                    downsampled: ld,
                },
                Self::ImageFile {
                    frame: right,
                    downsampled: rd,
                },
            ) => {
                ld == rd
                    && left.width == right.width
                    && left.height == right.height
                    && left.rgba == right.rgba
                    && left.scale == right.scale
            }
            (Self::Text(left), Self::Text(right)) => left == right,
            (Self::Empty, Self::Empty) | (Self::Unsupported, Self::Unsupported) => true,
            _ => false,
        }
    }
}

/// 纯判定(可单测):图片优先于文本;空白文本按空处理,与「无文本」区分。
pub fn classify(image: Option<Frame>, text: Option<String>) -> ClipboardContent {
    if let Some(frame) = image.filter(is_valid_frame) {
        return ClipboardContent::Image(frame);
    }
    match text {
        Some(text) if !text.trim().is_empty() => ClipboardContent::Text(text),
        Some(_) => ClipboardContent::Empty,
        None => ClipboardContent::Unsupported,
    }
}

fn is_valid_frame(frame: &Frame) -> bool {
    frame.width > 0 && frame.height > 0 && !frame.rgba.is_empty()
}

/// 读取当前剪贴板内容;宿主不可用(无显示会话/被占用等)返回可展示文案。
pub fn read_content() -> Result<ClipboardContent, String> {
    let mut clipboard = Clipboard::new().map_err(|_| unavailable_message())?;
    let image = clipboard.get_image().ok().and_then(image_to_frame);
    let text = clipboard.get_text().ok();
    // 先释放 arboard 的剪贴板句柄,Windows 兜底再以同一把锁读取 CF_DIB / CF_HDROP。
    drop(clipboard);
    let image = image.or_else(platform_fallback_image);
    if let Some(frame) = image.filter(is_valid_frame) {
        return Ok(ClipboardContent::Image(frame));
    }
    if let Some((frame, downsampled)) = read_platform_image_file(text.as_deref()) {
        return Ok(ClipboardContent::ImageFile { frame, downsampled });
    }
    Ok(classify(None, text))
}

/// 判断扩展名是否为支持解码的常见静态图片格式。
pub fn is_supported_image_path(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            matches!(
                ext.to_ascii_lowercase().as_str(),
                "png" | "jpg" | "jpeg" | "webp"
            )
        })
}

/// 读取并解码本地图片文件；超出 [`MAX_IMAGE_FILE_SIDE`] 时等比降采样并返回 `downsampled = true`。
pub fn load_image_file(path: &Path) -> Result<(Frame, bool), String> {
    if !is_supported_image_path(path) {
        return Err(i18n::t("clipboard.hint.unsupported"));
    }
    let meta = std::fs::metadata(path).map_err(|err| err.to_string())?;
    if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_IMAGE_FILE_BYTES {
        return Err(i18n::t("clipboard.hint.unsupported"));
    }
    let bytes = std::fs::read(path).map_err(|err| err.to_string())?;
    decode_image_file_bytes(&bytes, path)
}

pub(crate) fn decode_image_file_bytes(bytes: &[u8], path: &Path) -> Result<(Frame, bool), String> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let (width, height, rgba) = if ext == "webp" {
        let mut decoder = image_webp::WebPDecoder::new(std::io::Cursor::new(bytes))
            .map_err(|err| err.to_string())?;
        let (width, height) = decoder.dimensions();
        let has_alpha = decoder.has_alpha();
        let buf_size = decoder.output_buffer_size().ok_or_else(|| "webp size overflow".to_owned())?;
        let mut raw = vec![0u8; buf_size];
        decoder.read_image(&mut raw).map_err(|err| err.to_string())?;
        let rgba = if has_alpha {
            raw
        } else {
            let mut out = Vec::with_capacity((width as usize) * (height as usize) * 4);
            for chunk in raw.chunks_exact(3) {
                out.extend_from_slice(&[chunk[0], chunk[1], chunk[2], 255]);
            }
            out
        };
        (width, height, rgba)
    } else {
        let decoded = image::load_from_memory(bytes)
            .map_err(|err| err.to_string())?
            .to_rgba8();
        let (width, height) = decoded.dimensions();
        (width, height, decoded.into_raw())
    };
    downsample_if_needed(width, height, rgba, MAX_IMAGE_FILE_SIDE)
}

/// 若宽高任一边超出 `max_side`，按比例安全降采样。
pub(crate) fn downsample_if_needed(
    width: u32,
    height: u32,
    rgba: Vec<u8>,
    max_side: u32,
) -> Result<(Frame, bool), String> {
    if width == 0 || height == 0 || max_side == 0 {
        return Err(i18n::t("clipboard.hint.unsupported"));
    }
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|n| n.checked_mul(4))
        .ok_or_else(|| i18n::t("clipboard.hint.unsupported"))?;
    if rgba.len() != expected {
        return Err(i18n::t("clipboard.hint.unsupported"));
    }
    let max_dim = width.max(height);
    if max_dim <= max_side {
        let frame = accept_buffer(RawBuffer::ready(width, height, rgba))
            .map_err(|err| err.user_message())?;
        return Ok((frame, false));
    }
    let ratio = f64::from(max_side) / f64::from(max_dim);
    let target_w = ((f64::from(width) * ratio).round() as u32).clamp(1, max_side);
    let target_h = ((f64::from(height) * ratio).round() as u32).clamp(1, max_side);
    let img = image::RgbaImage::from_raw(width, height, rgba)
        .ok_or_else(|| i18n::t("clipboard.hint.unsupported"))?;
    let resized = image::imageops::resize(
        &img,
        target_w,
        target_h,
        image::imageops::FilterType::Triangle,
    );
    let frame = accept_buffer(RawBuffer::ready(target_w, target_h, resized.into_raw()))
        .map_err(|err| err.user_message())?;
    Ok((frame, true))
}

/// 从 `text/uri-list` 或换行分隔的 `file://` URI 文本中解析本地文件路径列表。
pub(crate) fn parse_file_uri_paths(text: &str) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(rest) = line.strip_prefix("file://") {
            if let Some(path) = decode_file_uri_body(rest) {
                paths.push(path);
            }
        }
    }
    paths
}

fn decode_file_uri_body(rest: &str) -> Option<PathBuf> {
    let path_part = if let Some(after_localhost) = rest.strip_prefix("localhost/") {
        format!("/{after_localhost}")
    } else if rest.starts_with('/') {
        rest.to_owned()
    } else {
        return None;
    };
    let decoded = percent_decode(&path_part)?;
    // Windows 形式 `file:///C:/foo/bar.png` 去掉前导 `/`
    #[cfg(windows)]
    let normalized = {
        let bytes = decoded.as_bytes();
        if bytes.len() >= 3 && bytes[0] == b'/' && bytes[1].is_ascii_alphabetic() && bytes[2] == b':' {
            &decoded[1..]
        } else {
            decoded.as_str()
        }
    };
    #[cfg(not(windows))]
    let normalized = decoded.as_str();
    Some(PathBuf::from(normalized))
}

fn percent_decode(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return None;
            }
            let hi = (bytes[i + 1] as char).to_digit(16)? as u8;
            let lo = (bytes[i + 2] as char).to_digit(16)? as u8;
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn read_platform_image_file(clipboard_text: Option<&str>) -> Option<(Frame, bool)> {
    let mut paths = platform_clipboard_file_paths();
    if paths.is_empty() {
        if let Some(text) = clipboard_text {
            paths = parse_file_uri_paths(text);
        }
    }
    for path in paths {
        if is_supported_image_path(&path) {
            if let Ok(loaded) = load_image_file(&path) {
                return Some(loaded);
            }
        }
    }
    None
}

#[cfg(windows)]
fn platform_clipboard_file_paths() -> Vec<PathBuf> {
    use clipboard_win::{formats, get_clipboard};
    let Ok(list) = get_clipboard::<Vec<String>, _>(formats::FileList) else {
        return Vec::new();
    };
    list.into_iter().map(PathBuf::from).collect()
}

#[cfg(target_os = "macos")]
fn platform_clipboard_file_paths() -> Vec<PathBuf> {
    use objc2_app_kit::{NSPasteboard, NSPasteboardTypeFileURL};
    use objc2_foundation::NSURL;

    let pasteboard = NSPasteboard::generalPasteboard();
    let Some(items) = pasteboard.pasteboardItems() else {
        return Vec::new();
    };
    let mut paths = Vec::new();
    for item in items.iter() {
        // SAFETY: `NSPasteboardTypeFileURL` 是 AppKit 导出的全局常量 NSString。
        let file_url_type = unsafe { NSPasteboardTypeFileURL };
        let Some(url_str) = item.stringForType(file_url_type) else {
            continue;
        };
        let Some(url) = NSURL::URLWithString(&url_str) else {
            continue;
        };
        if let Some(path) = url
            .filePathURL()
            .and_then(|resolved| resolved.path())
            .or_else(|| url.path())
        {
            paths.push(PathBuf::from(path.to_string()));
        }
    }
    paths
}

#[cfg(target_os = "linux")]
fn platform_clipboard_file_paths() -> Vec<PathBuf> {
    // X11 下尝试读取 CLIPBOARD 的 text/uri-list；Wayland 或无 DISPLAY 时回退文本 URI 解析。
    if std::env::var_os("DISPLAY").is_none() {
        return Vec::new();
    }
    use x11rb::connection::Connection;
    use x11rb::protocol::xproto::{self, AtomEnum, ConnectionExt as XprotoExt};
    let Ok((conn, screen_num)) = x11rb::connect(None) else {
        return Vec::new();
    };
    let Some(screen) = conn.setup().roots.get(screen_num) else {
        return Vec::new();
    };
    let intern = |name: &[u8]| -> Option<u32> {
        conn.intern_atom(false, name)
            .ok()?
            .reply()
            .ok()
            .map(|r| r.atom)
            .filter(|a| *a != 0)
    };
    let (Some(clipboard), Some(uri_list), Some(prop)) = (
        intern(b"CLIPBOARD"),
        intern(b"text/uri-list"),
        intern(b"CROPMARK_URI_LIST"),
    ) else {
        return Vec::new();
    };
    let Ok(win) = conn.generate_id() else {
        return Vec::new();
    };
    if conn
        .create_window(
            0,
            win,
            screen.root,
            0,
            0,
            1,
            1,
            0,
            xproto::WindowClass::INPUT_ONLY,
            0,
            &xproto::CreateWindowAux::new(),
        )
        .is_err()
    {
        return Vec::new();
    }
    let _ = conn.convert_selection(win, clipboard, uri_list, prop, x11rb::CURRENT_TIME);
    let _ = conn.flush();
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(120);
    let mut paths = Vec::new();
    while std::time::Instant::now() < deadline {
        if let Ok(Some(x11rb::protocol::Event::SelectionNotify(ev))) = conn.poll_for_event() {
            if ev.property != u32::from(AtomEnum::NONE) {
                if let Ok(cookie) = conn.get_property(true, win, prop, AtomEnum::ANY, 0, 65536) {
                    if let Ok(reply) = cookie.reply() {
                        if let Ok(text) = std::str::from_utf8(&reply.value) {
                            paths = parse_file_uri_paths(text);
                        }
                    }
                }
            }
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let _ = conn.destroy_window(win);
    let _ = conn.flush();
    paths
}

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
fn platform_clipboard_file_paths() -> Vec<PathBuf> {
    Vec::new()
}

fn image_to_frame(image: arboard::ImageData<'_>) -> Option<Frame> {
    let width = u32::try_from(image.width).ok()?;
    let height = u32::try_from(image.height).ok()?;
    accept_buffer(RawBuffer::ready(width, height, image.bytes.into_owned())).ok()
}

fn unavailable_message() -> String {
    #[cfg(target_os = "linux")]
    {
        if wayland_session() {
            return i18n::t("clipboard.hint.wayland");
        }
    }
    i18n::t("clipboard.hint.unavailable")
}

#[cfg(target_os = "linux")]
fn wayland_session() -> bool {
    std::env::var("WAYLAND_DISPLAY")
        .map(|value| !value.trim().is_empty())
        .unwrap_or(false)
        || std::env::var("XDG_SESSION_TYPE")
            .map(|value| value.trim().eq_ignore_ascii_case("wayland"))
            .unwrap_or(false)
}

/// Windows 兜底:arboard 只读 PNG 注册格式与 CF_DIBV5,传统应用常常只提供
/// CF_DIB(40 字节 BITMAPINFOHEADER);此处按同一剪贴板锁读取并自行解码。
#[cfg(windows)]
fn platform_fallback_image() -> Option<Frame> {
    use clipboard_win::formats;
    let _clipboard = clipboard_win::Clipboard::new().ok()?;
    if !clipboard_win::raw::is_format_avail(formats::CF_DIB) {
        return None;
    }
    let mut data = Vec::new();
    clipboard_win::raw::get_vec(formats::CF_DIB, &mut data).ok()?;
    parse_dib_rgba(&data)
}

#[cfg(not(windows))]
fn platform_fallback_image() -> Option<Frame> {
    None
}

/// 把 CF_DIB 缓冲区(header + 像素)解码为 RGBA。支持 24/32bpp、
/// BI_RGB 与 BI_BITFIELDS、正/负高度(下/上对齐);其余形态返回 None。
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn parse_dib_rgba(bytes: &[u8]) -> Option<Frame> {
    if bytes.len() < 40 {
        return None;
    }
    let header_size = read_u32(bytes, 0)? as usize;
    if header_size < 40 || header_size > bytes.len() {
        return None;
    }
    let width = read_i32(bytes, 4)?;
    let height = read_i32(bytes, 8)?;
    let planes = read_u16(bytes, 12)?;
    let bit_count = read_u16(bytes, 14)?;
    let compression = read_u32(bytes, 16)?;
    if planes != 1 || width <= 0 || height == 0 {
        return None;
    }
    if !matches!(bit_count, 24 | 32) || !matches!(compression, 0 | 3) {
        return None;
    }
    let (red_mask, green_mask, blue_mask, alpha_mask) = if compression == 3 {
        if header_size < 52 {
            return None;
        }
        (
            read_u32(bytes, 40)?,
            read_u32(bytes, 44)?,
            read_u32(bytes, 48)?,
            if header_size >= 56 {
                read_u32(bytes, 52)?
            } else {
                0
            },
        )
    } else {
        // BI_RGB:24bpp 为 BGR;32bpp 的高字节按规范未定义,不当作 alpha。
        (0x00FF_0000, 0x0000_FF00, 0x0000_00FF, 0)
    };
    if red_mask == 0 || green_mask == 0 || blue_mask == 0 {
        return None;
    }
    let width = width as usize;
    let height = height.unsigned_abs() as usize;
    let top_down = height_is_top_down(read_i32(bytes, 8)?);
    let bytes_per_pixel = bit_count as usize / 8;
    let stride = (width * bit_count as usize).div_ceil(32) * 4;
    let data_offset = header_size;
    let needed = data_offset.checked_add(stride.checked_mul(height)?)?;
    if bytes.len() < needed {
        return None;
    }
    let mut rgba = vec![0u8; width.checked_mul(height)?.checked_mul(4)?];
    for row in 0..height {
        let source_row = data_offset + row * stride;
        let target_row = if top_down { row } else { height - 1 - row };
        for column in 0..width {
            let source = source_row + column * bytes_per_pixel;
            let value = match bit_count {
                24 => u32::from_le_bytes([bytes[source], bytes[source + 1], bytes[source + 2], 0]),
                _ => u32::from_le_bytes([
                    bytes[source],
                    bytes[source + 1],
                    bytes[source + 2],
                    bytes[source + 3],
                ]),
            };
            let target = (target_row * width + column) * 4;
            rgba[target] = mask_channel(value, red_mask);
            rgba[target + 1] = mask_channel(value, green_mask);
            rgba[target + 2] = mask_channel(value, blue_mask);
            rgba[target + 3] = if alpha_mask == 0 {
                255
            } else {
                mask_channel(value, alpha_mask)
            };
        }
    }
    Some(Frame {
        width: width as u32,
        height: height as u32,
        rgba,
        scale: 1.0,
    })
}

#[cfg_attr(not(windows), allow(dead_code))]
fn height_is_top_down(height: i32) -> bool {
    height < 0
}

#[cfg_attr(not(windows), allow(dead_code))]
fn read_u32(bytes: &[u8], offset: usize) -> Option<u32> {
    Some(u32::from_le_bytes(
        bytes.get(offset..offset + 4)?.try_into().ok()?,
    ))
}

#[cfg_attr(not(windows), allow(dead_code))]
fn read_i32(bytes: &[u8], offset: usize) -> Option<i32> {
    Some(i32::from_le_bytes(
        bytes.get(offset..offset + 4)?.try_into().ok()?,
    ))
}

#[cfg_attr(not(windows), allow(dead_code))]
fn read_u16(bytes: &[u8], offset: usize) -> Option<u16> {
    Some(u16::from_le_bytes(
        bytes.get(offset..offset + 2)?.try_into().ok()?,
    ))
}

/// 位域通道取 8bit:按 mask 的位移与位宽缩放,标准 24/32bpp 掩码得到原值。
#[cfg_attr(not(windows), allow(dead_code))]
fn mask_channel(value: u32, mask: u32) -> u8 {
    if mask == 0 {
        return 0;
    }
    let shift = mask.trailing_zeros();
    let bits = mask.count_ones();
    let raw = u64::from((value & mask) >> shift);
    let max = if bits >= 32 {
        u64::from(u32::MAX)
    } else {
        (1u64 << bits) - 1
    };
    ((raw * 255 + max / 2) / max) as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(width: u32, height: u32, rgba: Vec<u8>) -> Frame {
        Frame {
            width,
            height,
            rgba,
            scale: 1.0,
        }
    }

    #[test]
    fn image_prefers_over_text() {
        let image = frame(1, 1, vec![1, 2, 3, 4]);
        let content = classify(Some(image.clone()), Some("hello".into()));
        assert_eq!(content, ClipboardContent::Image(image));
    }

    #[test]
    fn text_content_is_classified_when_non_blank() {
        assert_eq!(
            classify(None, Some("hello\nworld".into())),
            ClipboardContent::Text("hello\nworld".into())
        );
    }

    #[test]
    fn blank_text_is_empty_and_missing_content_is_unsupported() {
        assert_eq!(
            classify(None, Some("  \n\t".into())),
            ClipboardContent::Empty
        );
        assert_eq!(classify(None, None), ClipboardContent::Unsupported);
        // 空图片缓冲不可用时按文本/空继续判定,不当作图片。
        assert_eq!(
            classify(Some(frame(0, 0, Vec::new())), None),
            ClipboardContent::Unsupported
        );
        assert_eq!(
            classify(Some(frame(1, 1, Vec::new())), Some("x".into())),
            ClipboardContent::Text("x".into())
        );
    }

    fn dib_32(width: i32, height: i32, pixels: &[[u8; 4]]) -> Vec<u8> {
        let mut bytes = vec![0u8; 40];
        bytes[0..4].copy_from_slice(&40u32.to_le_bytes());
        bytes[4..8].copy_from_slice(&width.to_le_bytes());
        bytes[8..12].copy_from_slice(&height.to_le_bytes());
        bytes[12..14].copy_from_slice(&1u16.to_le_bytes());
        bytes[14..16].copy_from_slice(&32u16.to_le_bytes());
        for pixel in pixels {
            bytes.extend_from_slice(pixel);
        }
        bytes
    }

    #[test]
    fn dib_32_bgr_is_decoded_and_bi_rgb_forces_opaque_alpha() {
        // 底行(先存)蓝、白;顶行(后存)红、绿;BI_RGB 高字节 0 不当透明。
        let dib = dib_32(
            2,
            2,
            &[
                [255, 0, 0, 0],
                [255, 255, 255, 0],
                [0, 0, 255, 0],
                [0, 255, 0, 0],
            ],
        );
        let frame = parse_dib_rgba(&dib).expect("valid DIB");
        assert_eq!((frame.width, frame.height), (2, 2));
        assert_eq!(&frame.rgba[0..4], &[255, 0, 0, 255]);
        assert_eq!(&frame.rgba[4..8], &[0, 255, 0, 255]);
        assert_eq!(&frame.rgba[8..12], &[0, 0, 255, 255]);
        assert_eq!(&frame.rgba[12..16], &[255, 255, 255, 255]);
    }

    #[test]
    fn dib_32_top_down_keeps_row_order() {
        // BGRA:顶行(先存)蓝、绿;正高度下同样输入会按底行处理。
        let dib = dib_32(1, -2, &[[255, 0, 0, 0], [0, 255, 0, 0]]);
        let frame = parse_dib_rgba(&dib).expect("valid DIB");
        assert_eq!(&frame.rgba[0..4], &[0, 0, 255, 255]);
        assert_eq!(&frame.rgba[4..8], &[0, 255, 0, 255]);
    }

    #[test]
    fn dib_24_reads_padded_stride() {
        let mut bytes = vec![0u8; 40];
        bytes[0..4].copy_from_slice(&40u32.to_le_bytes());
        bytes[4..8].copy_from_slice(&2i32.to_le_bytes());
        bytes[8..12].copy_from_slice(&1i32.to_le_bytes());
        bytes[12..14].copy_from_slice(&1u16.to_le_bytes());
        bytes[14..16].copy_from_slice(&24u16.to_le_bytes());
        // BGR 红、绿 + 2 字节行填充。
        bytes.extend_from_slice(&[0, 0, 255, 0, 255, 0, 9, 9]);
        let frame = parse_dib_rgba(&bytes).expect("valid 24bpp DIB");
        assert_eq!((frame.width, frame.height), (2, 1));
        assert_eq!(&frame.rgba[0..4], &[255, 0, 0, 255]);
        assert_eq!(&frame.rgba[4..8], &[0, 255, 0, 255]);
    }

    #[test]
    fn dib_rejects_unsupported_and_truncated_headers() {
        assert!(parse_dib_rgba(&[]).is_none());
        assert!(parse_dib_rgba(&[0u8; 39]).is_none());
        let mut sixteen = dib_32(1, 1, &[[0, 0, 0, 0]]);
        sixteen[14..16].copy_from_slice(&16u16.to_le_bytes());
        assert!(parse_dib_rgba(&sixteen).is_none());
        let mut compressed = dib_32(1, 1, &[[0, 0, 0, 0]]);
        compressed[16..20].copy_from_slice(&1u32.to_le_bytes());
        assert!(parse_dib_rgba(&compressed).is_none());
        let mut truncated = dib_32(2, 2, &[[0, 0, 0, 0]; 4]);
        truncated.truncate(48);
        assert!(parse_dib_rgba(&truncated).is_none());
    }

    #[test]
    fn mask_channel_scales_partial_bitfields() {
        assert_eq!(mask_channel(0x00FF_0000, 0x00FF_0000), 255);
        assert_eq!(mask_channel(0, 0x00FF_0000), 0);
        // 5bit 蓝通道全满映射到 255,半值映射到中间值。
        assert_eq!(mask_channel(0x1F, 0x1F), 255);
        assert_eq!(mask_channel(0x10, 0x1F), 132);
    }

    #[test]
    fn downsample_if_needed_preserves_small_and_caps_oversized_proportionally() {
        let small = vec![100u8; 40 * 20 * 4];
        let (frame, downsampled) = downsample_if_needed(40, 20, small, 64).unwrap();
        assert!(!downsampled);
        assert_eq!((frame.width, frame.height), (40, 20));

        let large = vec![200u8; 200 * 100 * 4];
        let (frame, downsampled) = downsample_if_needed(200, 100, large, 100).unwrap();
        assert!(downsampled);
        assert_eq!((frame.width, frame.height), (100, 50));
    }

    #[test]
    fn load_image_file_decodes_png_and_rejects_non_image() {
        let dir = std::env::temp_dir().join(format!("cropmark-clip-img-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let src = frame(3, 2, vec![255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 1, 2, 3, 255, 4, 5, 6, 255, 7, 8, 9, 255]);
        let png_path = dir.join("sample.png");
        let png = crate::capture::buffer::encode_png(&src).unwrap();
        std::fs::write(&png_path, png).unwrap();

        let (loaded, downsampled) = load_image_file(&png_path).unwrap();
        assert!(!downsampled);
        assert_eq!((loaded.width, loaded.height), (3, 2));
        assert_eq!(loaded.rgba, src.rgba);

        let txt_path = dir.join("notes.txt");
        std::fs::write(&txt_path, b"hello").unwrap();
        assert!(load_image_file(&txt_path).is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parse_file_uri_paths_decodes_percent_encoding_and_ignores_comments() {
        let paths = parse_file_uri_paths("# comment\nfile:///tmp/my%20shot.png\nhttps://example.com/a.png\n");
        assert_eq!(paths.len(), 1);
        assert!(paths[0].to_string_lossy().ends_with("my shot.png"));
    }

    /// 真机 Win32 剪贴板往返:覆盖 PNG/CF_DIBV5、纯文本与只放 CF_DIB 的
    /// 传统应用兜底路径。会覆盖当前剪贴板内容,仅在需要实测时手动运行:
    /// `cargo test --locked --ignored native_clipboard_read_roundtrip`
    #[cfg(windows)]
    #[test]
    #[ignore = "writes the real Windows clipboard; run manually"]
    fn native_clipboard_read_roundtrip() {
        let frame = Frame {
            width: 2,
            height: 2,
            scale: 1.0,
            rgba: vec![255, 0, 0, 255, 0, 255, 0, 128, 0, 0, 255, 64, 10, 20, 30, 0],
        };
        crate::clipboard::copy_frame_with_png(
            &frame,
            &crate::capture::buffer::encode_png(&frame).unwrap(),
        )
        .unwrap();
        match read_content().expect("clipboard readable") {
            ClipboardContent::Image(read) => {
                assert_eq!((read.width, read.height), (2, 2));
                assert_eq!(read.rgba, frame.rgba);
            }
            other => panic!("expected an image, got {other:?}"),
        }

        crate::clipboard::copy_text("第一行\n#f00").unwrap();
        assert_eq!(
            read_content().expect("clipboard readable"),
            ClipboardContent::Text("第一行\n#f00".into())
        );

        let dib = dib_32(2, 1, &[[255, 0, 0, 0], [0, 255, 0, 0]]);
        {
            let _clipboard = clipboard_win::Clipboard::new().unwrap();
            clipboard_win::raw::empty().unwrap();
            clipboard_win::raw::set_without_clear(clipboard_win::formats::CF_DIB, &dib).unwrap();
        }
        match read_content().expect("clipboard readable") {
            ClipboardContent::Image(read) => {
                assert_eq!((read.width, read.height), (2, 1));
                assert_eq!(&read.rgba[0..4], &[0, 0, 255, 255]);
                assert_eq!(&read.rgba[4..8], &[0, 255, 0, 255]);
            }
            other => panic!("expected the CF_DIB fallback image, got {other:?}"),
        }
    }
}
