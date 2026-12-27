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

/// 判断扩展名是否为支持解码的常见静态图片格式（含 BMP、GIF 首帧与 TIFF，R10）。
pub fn is_supported_image_path(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            matches!(
                ext.to_ascii_lowercase().as_str(),
                "png" | "jpg" | "jpeg" | "webp" | "bmp" | "gif" | "tif" | "tiff"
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
    } else if ext == "gif" {
        decode_gif_first_frame(bytes)?
    } else {
        let decoded = image::load_from_memory(bytes)
            .map_err(|err| err.to_string())?
            .to_rgba8();
        let (width, height) = decoded.dimensions();
        (width, height, decoded.into_raw())
    };
    downsample_if_needed(width, height, rgba, MAX_IMAGE_FILE_SIDE)
}

/// 解码 GIF 首帧为完整画布 RGBA8（复用已锁定的 `gif` crate，零新依赖，R10）。
fn decode_gif_first_frame(bytes: &[u8]) -> Result<(u32, u32, Vec<u8>), String> {
    let mut options = gif::DecodeOptions::new();
    options.set_color_output(gif::ColorOutput::RGBA);
    let mut decoder = options
        .read_info(std::io::Cursor::new(bytes))
        .map_err(|err| err.to_string())?;
    let canvas_w = u32::from(decoder.width());
    let canvas_h = u32::from(decoder.height());
    if canvas_w == 0 || canvas_h == 0 {
        return Err("gif has zero dimensions".to_owned());
    }
    let frame = decoder
        .read_next_frame()
        .map_err(|err| err.to_string())?
        .ok_or_else(|| "gif contains no frames".to_owned())?;
    let total = (canvas_w as usize)
        .checked_mul(canvas_h as usize)
        .and_then(|n| n.checked_mul(4))
        .ok_or_else(|| "gif size overflow".to_owned())?;
    let mut rgba = vec![0u8; total];
    let fx = usize::from(frame.left);
    let fy = usize::from(frame.top);
    let fw = usize::from(frame.width);
    let fh = usize::from(frame.height);
    for row in 0..fh {
        let dst_y = fy + row;
        if dst_y >= canvas_h as usize {
            break;
        }
        for col in 0..fw {
            let dst_x = fx + col;
            if dst_x >= canvas_w as usize {
                break;
            }
            let src_idx = (row * fw + col) * 4;
            let dst_idx = (dst_y * canvas_w as usize + dst_x) * 4;
            if src_idx + 4 <= frame.buffer.len() && dst_idx + 4 <= rgba.len() {
                rgba[dst_idx..dst_idx + 4].copy_from_slice(&frame.buffer[src_idx..src_idx + 4]);
            }
        }
    }
    Ok((canvas_w, canvas_h, rgba))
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
        Frame { width, height, rgba, scale: 1.0 }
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
    fn clipboard_content_classification_dib_downsample_and_file_uri() {
        let img = frame(1, 1, vec![1, 2, 3, 4]);
        assert_eq!(classify(Some(img.clone()), Some("hello".into())), ClipboardContent::Image(img));
        assert_eq!(classify(None, Some("hello\nworld".into())), ClipboardContent::Text("hello\nworld".into()));
        assert_eq!(classify(None, Some("  \n\t".into())), ClipboardContent::Empty);
        assert_eq!(classify(None, None), ClipboardContent::Unsupported);
        assert_eq!(classify(Some(frame(0, 0, Vec::new())), None), ClipboardContent::Unsupported);

        // 32bpp bottom-up / top-down DIB、24bpp 行填充、以及非法/截断头拒绝
        let dib = dib_32(2, 2, &[[255, 0, 0, 0], [255, 255, 255, 0], [0, 0, 255, 0], [0, 255, 0, 0]]);
        let decoded = parse_dib_rgba(&dib).expect("valid DIB");
        assert_eq!((decoded.width, decoded.height), (2, 2));
        assert_eq!(&decoded.rgba[0..4], &[255, 0, 0, 255]);
        assert_eq!(&decoded.rgba[8..12], &[0, 0, 255, 255]);
        let top_down = parse_dib_rgba(&dib_32(1, -2, &[[255, 0, 0, 0], [0, 255, 0, 0]])).unwrap();
        assert_eq!(&top_down.rgba[0..4], &[0, 0, 255, 255]);
        assert!(parse_dib_rgba(&[]).is_none());
        assert!(parse_dib_rgba(&dib[..44]).is_none());
        assert_eq!(mask_channel(0x1F, 0x1F), 255);

        let (small, downsampled) = downsample_if_needed(40, 20, vec![100u8; 40 * 20 * 4], 64).unwrap();
        assert!(!downsampled && (small.width, small.height) == (40, 20));
        let (capped, downsampled) = downsample_if_needed(200, 100, vec![200u8; 200 * 100 * 4], 100).unwrap();
        assert!(downsampled && (capped.width, capped.height) == (100, 50));

        let dir = tempfile::tempdir().unwrap();
        let src = frame(3, 2, vec![255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 1, 2, 3, 255, 4, 5, 6, 255, 7, 8, 9, 255]);
        let png_path = dir.path().join("sample.png");
        std::fs::write(&png_path, crate::capture::buffer::encode_png(&src).unwrap()).unwrap();
        let (loaded, ds) = load_image_file(&png_path).unwrap();
        assert!(!ds && loaded.rgba == src.rgba);
        let txt_path = dir.path().join("notes.txt");
        std::fs::write(&txt_path, b"hello").unwrap();
        assert!(load_image_file(&txt_path).is_err());

        let paths = parse_file_uri_paths("# comment\nfile:///tmp/my%20shot.png\nhttps://example.com/a.png\n");
        assert_eq!(paths.len(), 1);
        assert!(paths[0].to_string_lossy().ends_with("my shot.png"));
    }

    #[allow(clippy::too_many_arguments)]
    fn build_tiff(
        little: bool,
        width: u32,
        height: u32,
        bits_per_sample: u16,
        compression: u16,
        photometric: u16,
        spp: u16,
        predictor: u16,
        strip: &[u8],
    ) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(if little { b"II" } else { b"MM" });
        let push_u16 = |buf: &mut Vec<u8>, v: u16| {
            buf.extend_from_slice(&if little { v.to_le_bytes() } else { v.to_be_bytes() });
        };
        let push_u32 = |buf: &mut Vec<u8>, v: u32| {
            buf.extend_from_slice(&if little { v.to_le_bytes() } else { v.to_be_bytes() });
        };
        push_u16(&mut out, 42);
        push_u32(&mut out, 8); // IFD at offset 8

        let mut tags: Vec<(u16, u16, u32, Vec<u8>)> = Vec::new();
        let make_u16 = |v: u16| if little { v.to_le_bytes().to_vec() } else { v.to_be_bytes().to_vec() };
        let make_u32 = |v: u32| if little { v.to_le_bytes().to_vec() } else { v.to_be_bytes().to_vec() };
        tags.push((256, 4, 1, make_u32(width)));
        tags.push((257, 4, 1, make_u32(height)));
        let mut bps = Vec::new();
        for _ in 0..spp {
            bps.extend_from_slice(&make_u16(bits_per_sample));
        }
        tags.push((258, 3, u32::from(spp), bps));
        tags.push((259, 3, 1, make_u16(compression)));
        tags.push((262, 3, 1, make_u16(photometric)));
        tags.push((273, 4, 1, make_u32(0))); // placeholder strip offset
        tags.push((277, 3, 1, make_u16(spp)));
        tags.push((278, 4, 1, make_u32(height)));
        tags.push((279, 4, 1, make_u32(strip.len() as u32)));
        tags.push((317, 3, 1, make_u16(predictor)));
        tags.sort_by_key(|(t, _, _, _)| *t);

        let ifd_size = 2 + tags.len() * 12 + 4;
        let mut payload_offset = 8 + ifd_size;
        let mut extra_payload = Vec::new();
        let mut strip_offset_pos = 0usize;

        push_u16(&mut out, tags.len() as u16);
        for (tag, ty, count, data) in tags {
            push_u16(&mut out, tag);
            push_u16(&mut out, ty);
            push_u32(&mut out, count);
            if tag == 273 {
                strip_offset_pos = out.len();
                push_u32(&mut out, 0);
            } else if data.len() <= 4 {
                out.extend_from_slice(&data);
                out.resize(out.len() + (4 - data.len()), 0);
            } else {
                push_u32(&mut out, payload_offset as u32);
                payload_offset += data.len();
                extra_payload.extend_from_slice(&data);
            }
        }
        push_u32(&mut out, 0); // next IFD = 0
        out.extend_from_slice(&extra_payload);
        let strip_off = out.len() as u32;
        let off_bytes = if little {
            strip_off.to_le_bytes()
        } else {
            strip_off.to_be_bytes()
        };
        out[strip_offset_pos..strip_offset_pos + 4].copy_from_slice(&off_bytes);
        out.extend_from_slice(strip);
        out
    }

    /// TIFF 6.0 MSB-first 9-bit LZW 编码辅助（仅用于单测构造小尺寸 LZW TIFF）。
    fn encode_tiff_lzw_9bit(data: &[u8]) -> Vec<u8> {
        use std::collections::HashMap;
        let mut out = Vec::new();
        let mut acc: u32 = 0;
        let mut bits: u32 = 0;
        let mut push_code = |code: u16| {
            acc = (acc << 9) | u32::from(code);
            bits += 9;
            while bits >= 8 {
                bits -= 8;
                out.push(((acc >> bits) & 0xFF) as u8);
            }
        };
        push_code(256); // Clear
        let mut dict: HashMap<Vec<u8>, u16> = (0u16..=255).map(|b| (vec![b as u8], b)).collect();
        let mut next_code: u16 = 258;
        if let Some((&first, rest)) = data.split_first() {
            let mut w = vec![first];
            for &k in rest {
                let mut wk = w.clone();
                wk.push(k);
                if dict.contains_key(&wk) {
                    w = wk;
                } else {
                    push_code(dict[&w]);
                    if next_code < 511 {
                        dict.insert(wk, next_code);
                        next_code += 1;
                    }
                    w = vec![k];
                }
            }
            push_code(dict[&w]);
        }
        push_code(257); // EOI
        if bits > 0 {
            out.push(((acc << (8 - bits)) & 0xFF) as u8);
        }
        out
    }

    #[test]
    fn clipboard_read_supports_bmp_gif_first_frame_and_tiff_variants() {
        let dir = tempfile::tempdir().unwrap();

        // 1. BMP roundtrip via image::codecs::bmp
        let bmp_path = dir.path().join("sample.bmp");
        let img = image::RgbaImage::from_raw(
            2,
            2,
            vec![
                200, 10, 20, 255, 30, 210, 40, 255, 50, 60, 220, 255, 250, 240, 10, 255,
            ],
        )
        .unwrap();
        img.save(&bmp_path).unwrap();
        assert!(is_supported_image_path(&bmp_path));
        let (loaded_bmp, ds) = load_image_file(&bmp_path).expect("load bmp");
        assert!(!ds && (loaded_bmp.width, loaded_bmp.height) == (2, 2));
        assert_eq!(&loaded_bmp.rgba[0..4], &[200, 10, 20, 255]);

        // 2. Multi-frame GIF decodes first frame
        let gif_path = dir.path().join("anim.gif");
        {
            let mut buf = Vec::new();
            let palette = [255, 0, 0, 0, 255, 0];
            let mut enc = gif::Encoder::new(&mut buf, 2, 2, &palette).unwrap();
            let f1 = gif::Frame::from_indexed_pixels(2, 2, vec![0, 0, 0, 0], None);
            let f2 = gif::Frame::from_indexed_pixels(2, 2, vec![1, 1, 1, 1], None);
            enc.write_frame(&f1).unwrap();
            enc.write_frame(&f2).unwrap();
            drop(enc);
            std::fs::write(&gif_path, buf).unwrap();
        }
        assert!(is_supported_image_path(&gif_path));
        let (loaded_gif, _) = load_image_file(&gif_path).expect("load gif");
        assert_eq!((loaded_gif.width, loaded_gif.height), (2, 2));
        assert_eq!(&loaded_gif.rgba[0..4], &[255, 0, 0, 255]);

        // 3. Standard RGBA TIFF roundtrip via image::codecs::tiff
        let tiff_path = dir.path().join("rgba.tiff");
        img.save(&tiff_path).unwrap();
        assert!(is_supported_image_path(&tiff_path));
        let (loaded_tiff, _) = load_image_file(&tiff_path).expect("load tiff rgba");
        assert_eq!((loaded_tiff.width, loaded_tiff.height), (2, 2));
        assert_eq!(&loaded_tiff.rgba[0..4], &[200, 10, 20, 255]);

        // 4. LZW-compressed RGB TIFF (compression=5, macOS Preview.app 默认格式)
        let lzw_pixels = [
            12u8, 34, 56, 12, 34, 56, 90, 80, 70, 12, 34, 56,
        ];
        let lzw_strip = encode_tiff_lzw_9bit(&lzw_pixels);
        let tiff_lzw = build_tiff(true, 4, 1, 8, 5, 2, 3, 1, &lzw_strip);
        let lzw_path = dir.path().join("preview_lzw.tif");
        std::fs::write(&lzw_path, &tiff_lzw).unwrap();
        assert!(is_supported_image_path(&lzw_path));
        let (loaded_lzw, _) = load_image_file(&lzw_path).expect("load lzw tiff");
        assert_eq!((loaded_lzw.width, loaded_lzw.height), (4, 1));
        assert_eq!(
            loaded_lzw.rgba,
            vec![
                12, 34, 56, 255, 12, 34, 56, 255, 90, 80, 70, 255, 12, 34, 56, 255,
            ]
        );

        // 5. 16-bit RGB TIFF
        let mut strip_16 = Vec::new();
        for &val in &[0xFFFFu16, 0x0000, 0x8000] {
            strip_16.extend_from_slice(&val.to_le_bytes());
        }
        let tiff_16 = build_tiff(true, 1, 1, 16, 1, 2, 3, 1, &strip_16);
        let (loaded_16, _) =
            decode_image_file_bytes(&tiff_16, Path::new("deep.tiff")).expect("load 16-bit tiff");
        assert_eq!((loaded_16.width, loaded_16.height), (1, 1));
        assert_eq!(loaded_16.rgba[0], 255);
        assert_eq!(loaded_16.rgba[1], 0);
        assert!((i16::from(loaded_16.rgba[2]) - 128).abs() <= 1);
        assert_eq!(loaded_16.rgba[3], 255);

        // 6. Big-endian PackBits grayscale TIFF
        let tiff_pb = build_tiff(false, 3, 1, 8, 32773, 1, 1, 1, &[0xFE, 0x40]);
        let (loaded_pb, _) =
            decode_image_file_bytes(&tiff_pb, Path::new("pb.tiff")).expect("load packbits tiff");
        assert_eq!((loaded_pb.width, loaded_pb.height), (3, 1));
        assert_eq!(
            loaded_pb.rgba,
            vec![64, 64, 64, 255, 64, 64, 64, 255, 64, 64, 64, 255]
        );

        // 7. Planar RGB TIFF (PlanarConfiguration = 2, R/G/B 三平面分条带)
        let tiff_planar = {
            let mut out = Vec::new();
            out.extend_from_slice(b"II");
            out.extend_from_slice(&42u16.to_le_bytes());
            out.extend_from_slice(&8u32.to_le_bytes());
            let r_plane = [10u8, 40];
            let g_plane = [20u8, 50];
            let b_plane = [30u8, 60];
            let tags: Vec<(u16, u16, u32, Vec<u8>)> = vec![
                (256, 4, 1, 2u32.to_le_bytes().to_vec()),
                (257, 4, 1, 1u32.to_le_bytes().to_vec()),
                (258, 3, 3, [8u16, 8, 8].iter().flat_map(|v| v.to_le_bytes()).collect()),
                (259, 3, 1, 1u16.to_le_bytes().to_vec()),
                (262, 3, 1, 2u16.to_le_bytes().to_vec()),
                (273, 4, 3, vec![0u8; 12]), // placeholder StripOffsets
                (277, 3, 1, 3u16.to_le_bytes().to_vec()),
                (278, 4, 1, 1u32.to_le_bytes().to_vec()),
                (279, 4, 3, [2u32, 2, 2].iter().flat_map(|v| v.to_le_bytes()).collect()),
                (284, 3, 1, 2u16.to_le_bytes().to_vec()), // PlanarConfiguration = 2
            ];
            let ifd_size = 2 + tags.len() * 12 + 4;
            let mut payload_offset = 8 + ifd_size;
            let mut extra = Vec::new();
            let mut strip_offsets_pos_in_extra = 0usize;
            out.extend_from_slice(&(tags.len() as u16).to_le_bytes());
            for (tag, ty, count, data) in tags {
                out.extend_from_slice(&tag.to_le_bytes());
                out.extend_from_slice(&ty.to_le_bytes());
                out.extend_from_slice(&count.to_le_bytes());
                if data.len() <= 4 {
                    out.extend_from_slice(&data);
                    out.resize(out.len() + (4 - data.len()), 0);
                } else {
                    if tag == 273 {
                        strip_offsets_pos_in_extra = extra.len();
                    }
                    out.extend_from_slice(&(payload_offset as u32).to_le_bytes());
                    payload_offset += data.len();
                    extra.extend_from_slice(&data);
                }
            }
            out.extend_from_slice(&0u32.to_le_bytes());
            let extra_base = out.len();
            out.extend_from_slice(&extra);
            let r_off = out.len() as u32;
            out.extend_from_slice(&r_plane);
            let g_off = out.len() as u32;
            out.extend_from_slice(&g_plane);
            let b_off = out.len() as u32;
            out.extend_from_slice(&b_plane);
            let patch = extra_base + strip_offsets_pos_in_extra;
            out[patch..patch + 4].copy_from_slice(&r_off.to_le_bytes());
            out[patch + 4..patch + 8].copy_from_slice(&g_off.to_le_bytes());
            out[patch + 8..patch + 12].copy_from_slice(&b_off.to_le_bytes());
            out
        };
        let (loaded_planar, _) = decode_image_file_bytes(&tiff_planar, Path::new("planar.tiff"))
            .expect("load planar tiff");
        assert_eq!((loaded_planar.width, loaded_planar.height), (2, 1));
        assert_eq!(loaded_planar.rgba, vec![10, 20, 30, 255, 40, 50, 60, 255]);

        // 8. Malformed TIFF rejected safely
        assert!(decode_image_file_bytes(b"not a tiff", Path::new("bad.tiff")).is_err());
        assert!(decode_image_file_bytes(&tiff_lzw[..10], Path::new("trunc.tiff")).is_err());
    }
}
