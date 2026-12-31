use std::path::Path;

use arboard::Clipboard;
#[cfg(not(any(windows, target_os = "macos")))]
use arboard::ImageData;

#[cfg(windows)]
pub(crate) mod windows;

/// R8 剪贴板读取(图片/文本/色块判定),供剪贴板贴图入口使用。
pub mod read;
/// R8 文本/色块贴图的 Rust 排版渲染与原文元数据。
pub mod text_render;

use crate::capture::buffer::Frame;
use crate::capture::error::CaptureError;

pub fn copy_frame(frame: &Frame) -> Result<(), CaptureError> {
    #[cfg(windows)]
    {
        // 与 macOS/PNG 导出保持一致，写入 pHYs 物理分辨率块，确保高分屏截图粘贴到办公/设计软件按逻辑尺寸显示。
        let png = crate::capture::buffer::encode_png_with_scale(frame, frame.scale)?;
        windows::copy_frame_with_png(frame, &png)
    }
    #[cfg(target_os = "macos")]
    {
        copy_frame_macos(frame, None)
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    copy_frame_native(frame)
}

pub fn copy_frame_with_png(frame: &Frame, png: &[u8]) -> Result<(), CaptureError> {
    #[cfg(windows)]
    {
        windows::copy_frame_with_png(frame, png)
    }
    #[cfg(target_os = "macos")]
    {
        copy_frame_macos(frame, Some(png))
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = png;
        copy_frame_native(frame)
    }
}

#[cfg(target_os = "macos")]
fn copy_frame_macos(frame: &Frame, pre_encoded_png: Option<&[u8]>) -> Result<(), CaptureError> {
    if frame.rgba.is_empty() || frame.width == 0 || frame.height == 0 {
        return Err(CaptureError::invalid_buffer("error.capture.buffer_empty"));
    }
    let png = prepare_macos_clipboard_png(frame, pre_encoded_png)?;
    let pasteboard = objc2_app_kit::NSPasteboard::generalPasteboard();
    let result = write_png_to_pasteboard(&pasteboard, &png);
    log_image_result(frame, &result);
    result
}

/// 生成供 macOS 剪贴板写入的 PNG 字节（始终携带匹配 `frame.scale` 的 `pHYs` DPI 块）。
/// 若调用方已预编码不含 `pHYs` 的 PNG，则直接插入 `pHYs` 块避免重复压缩。
#[cfg(target_os = "macos")]
fn prepare_macos_clipboard_png(
    frame: &Frame,
    pre_encoded_png: Option<&[u8]>,
) -> Result<Vec<u8>, CaptureError> {
    let expected_ppm = crate::capture::buffer::png_phys_pixels_per_meter(frame.scale);
    if let Some(png) = pre_encoded_png {
        if let Some((x_ppm, y_ppm, unit)) = find_png_phys(png) {
            if x_ppm == expected_ppm && y_ppm == expected_ppm && unit == 1 {
                return Ok(png.to_vec());
            }
        } else if let Some(with_phys) = insert_png_phys_chunk(png, expected_ppm) {
            return Ok(with_phys);
        }
    }
    crate::capture::buffer::encode_png_with_scale(frame, frame.scale)
}

/// R10：macOS 剪贴板**仅写入 `NSPasteboardTypePNG`（`public.png`）**，
/// 彻底绕开会写 TIFF 的 `arboard::set_image` 且绝不写入 `NSPasteboardTypeTIFF`。
/// 使用 `NSPasteboardItem` + `writeObjects` 直接声明单一 `public.png` 类型项，
/// 让接收应用优先并原生读取带 `pHYs` Retina DPI 的 PNG 数据。
#[cfg(target_os = "macos")]
fn write_png_to_pasteboard(
    pasteboard: &objc2_app_kit::NSPasteboard,
    png: &[u8],
) -> Result<(), CaptureError> {
    use objc2::runtime::ProtocolObject;
    use objc2_app_kit::{
        NSPasteboardItem, NSPasteboardTypePNG, NSPasteboardWriting,
    };
    use objc2_foundation::{NSArray, NSData};

    pasteboard.clearContents();
    let data = NSData::with_bytes(png);
    let item = NSPasteboardItem::new();
    // SAFETY: `NSPasteboardTypePNG` 是 AppKit 导出的全局常量 NSString (`public.png`)。
    let png_type = unsafe { NSPasteboardTypePNG };
    if !item.setData_forType(&data, png_type) {
        return Err(CaptureError::api("error.capture.clipboard_image"));
    }
    let items: [objc2::rc::Retained<ProtocolObject<dyn NSPasteboardWriting>>; 1] =
        [ProtocolObject::from_retained(item)];
    let array = NSArray::from_retained_slice(&items);
    if pasteboard.writeObjects(&array) {
        Ok(())
    } else {
        Err(CaptureError::api("error.capture.clipboard_image"))
    }
}

#[cfg(target_os = "macos")]
fn find_png_phys(png: &[u8]) -> Option<(u32, u32, u8)> {
    const PNG_SIG: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
    if png.len() < 33 || &png[..8] != PNG_SIG {
        return None;
    }
    let mut pos = 8usize;
    while pos + 12 <= png.len() {
        let len = u32::from_be_bytes([png[pos], png[pos + 1], png[pos + 2], png[pos + 3]]) as usize;
        let kind = &png[pos + 4..pos + 8];
        let data_start = pos + 8;
        let data_end = data_start.checked_add(len)?;
        if data_end + 4 > png.len() {
            return None;
        }
        if kind == b"pHYs" && len == 9 {
            let d = &png[data_start..data_end];
            let x = u32::from_be_bytes([d[0], d[1], d[2], d[3]]);
            let y = u32::from_be_bytes([d[4], d[5], d[6], d[7]]);
            return Some((x, y, d[8]));
        }
        pos = data_end + 4;
    }
    None
}

#[cfg(target_os = "macos")]
fn insert_png_phys_chunk(png: &[u8], ppm: u32) -> Option<Vec<u8>> {
    const PNG_SIG: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
    if png.len() < 33 || &png[..8] != PNG_SIG || &png[12..16] != b"IHDR" {
        return None;
    }
    let ihdr_len = u32::from_be_bytes([png[8], png[9], png[10], png[11]]) as usize;
    let insert_pos = 8usize
        .checked_add(4)?
        .checked_add(4)?
        .checked_add(ihdr_len)?
        .checked_add(4)?;
    if insert_pos > png.len() {
        return None;
    }
    let mut chunk_body = [0u8; 13];
    chunk_body[..4].copy_from_slice(b"pHYs");
    chunk_body[4..8].copy_from_slice(&ppm.to_be_bytes());
    chunk_body[8..12].copy_from_slice(&ppm.to_be_bytes());
    chunk_body[12] = 1; // unit = meter
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in &chunk_body {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            if crc & 1 != 0 {
                crc = (crc >> 1) ^ 0xEDB8_8320;
            } else {
                crc >>= 1;
            }
        }
    }
    let crc = !crc;

    let mut out = Vec::with_capacity(png.len() + 21);
    out.extend_from_slice(&png[..insert_pos]);
    out.extend_from_slice(&9u32.to_be_bytes());
    out.extend_from_slice(&chunk_body);
    out.extend_from_slice(&crc.to_be_bytes());
    out.extend_from_slice(&png[insert_pos..]);
    Some(out)
}

#[cfg(not(any(windows, target_os = "macos")))]
fn copy_frame_native(frame: &Frame) -> Result<(), CaptureError> {
    if frame.rgba.is_empty() || frame.width == 0 || frame.height == 0 {
        return Err(CaptureError::invalid_buffer("error.capture.buffer_empty"));
    }
    let mut clipboard =
        Clipboard::new().map_err(|_| CaptureError::api("error.capture.clipboard_write"))?;
    let result = clipboard
        .set_image(ImageData {
            width: frame.width as usize,
            height: frame.height as usize,
            bytes: std::borrow::Cow::Borrowed(&frame.rgba),
        })
        .map_err(|_| CaptureError::api("error.capture.clipboard_image"));
    log_image_result(frame, &result);
    result
}

pub fn copy_text(text: &str) -> Result<(), CaptureError> {
    let bytes = text.len();
    let mut clipboard = match Clipboard::new() {
        Ok(clipboard) => clipboard,
        Err(_) => {
            log::warn!("clipboard text failed kind=Api");
            return Err(CaptureError::api("error.capture.clipboard_write"));
        }
    };
    let result = clipboard
        .set_text(text)
        .map_err(|_| CaptureError::api("error.capture.clipboard_text"));
    match &result {
        Ok(()) => log::info!("clipboard text bytes={bytes}"),
        Err(error) => log::warn!("clipboard text failed kind={:?}", error.kind),
    }
    result
}

/// 将单个本地文件路径以系统文件对象写入剪贴板（R2「复制为文件」）。
pub fn copy_file(path: &Path) -> Result<(), CaptureError> {
    copy_files(&[path])
}

/// 将一个或多个本地文件路径以系统文件列表写入剪贴板：
/// - Windows：`CF_HDROP` (`DROPFILES` UTF-16LE)
/// - macOS：`NSPasteboard` `NSPasteboardTypeFileURL` (`NSURL`)
/// - Linux X11：`CLIPBOARD` 提供 `text/uri-list` + `x-special/gnome-copied-files`
/// - Linux 纯 Wayland：优雅降级提示（不崩溃）
pub fn copy_files(paths: &[&Path]) -> Result<(), CaptureError> {
    if paths.is_empty() || paths.iter().any(|path| !path.is_file()) {
        return Err(CaptureError::invalid_buffer(
            "error.capture.copy_file_failed",
        ));
    }
    #[cfg(windows)]
    {
        windows::copy_files(paths)
    }
    #[cfg(target_os = "macos")]
    {
        copy_files_macos(paths)
    }
    #[cfg(target_os = "linux")]
    {
        copy_files_linux(paths)
    }
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    {
        let _ = paths;
        Err(CaptureError::unavailable("error.capture.copy_file_failed"))
    }
}

/// 将本地文件路径列表编码为 RFC 2483 `text/uri-list`（CRLF 分隔，`file://` 百分号编码）。
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn format_uri_list(paths: &[&Path]) -> String {
    let mut out = String::new();
    for path in paths {
        if let Some(uri) = path_to_file_uri(path) {
            out.push_str(&uri);
            out.push_str("\r\n");
        }
    }
    out
}

/// 将本地文件路径列表编码为 GNOME/GTK/Nautilus 兼容的 `x-special/gnome-copied-files`。
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn format_gnome_copied_files(paths: &[&Path]) -> String {
    let mut out = String::from("copy");
    for path in paths {
        if let Some(uri) = path_to_file_uri(path) {
            out.push('\n');
            out.push_str(&uri);
        }
    }
    out
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn path_to_file_uri(path: &Path) -> Option<String> {
    let raw = path.to_str()?;
    if raw.is_empty() {
        return None;
    }
    let normalized = raw.replace('\\', "/");
    let mut uri = String::from("file://");
    if !normalized.starts_with('/') {
        uri.push('/');
    }
    for byte in normalized.as_bytes() {
        let keep = byte.is_ascii_alphanumeric()
            || matches!(byte, b'/' | b'-' | b'_' | b'.' | b'~' | b':');
        if keep {
            uri.push(*byte as char);
        } else {
            uri.push_str(&format!("%{:02X}", byte));
        }
    }
    Some(uri)
}

#[cfg(target_os = "macos")]
fn copy_files_macos(paths: &[&Path]) -> Result<(), CaptureError> {
    use objc2::runtime::ProtocolObject;
    use objc2_app_kit::{
        NSPasteboard, NSPasteboardItem, NSPasteboardTypeFileURL, NSPasteboardWriting,
    };
    use objc2_foundation::{NSArray, NSString, NSURL};

    let pasteboard = NSPasteboard::generalPasteboard();
    pasteboard.clearContents();
    let mut items: Vec<objc2::rc::Retained<ProtocolObject<dyn NSPasteboardWriting>>> =
        Vec::with_capacity(paths.len());
    for path in paths {
        let Some(text) = path.to_str() else {
            continue;
        };
        let ns_path = NSString::from_str(text);
        let url = NSURL::fileURLWithPath(&ns_path);
        let Some(url_str) = url.absoluteString() else {
            continue;
        };
        let item = NSPasteboardItem::new();
        // SAFETY: `NSPasteboardTypeFileURL` 是 AppKit 导出的全局常量 NSString。
        let file_url_type = unsafe { NSPasteboardTypeFileURL };
        let _ = item.setString_forType(&url_str, file_url_type);
        items.push(ProtocolObject::from_retained(item));
    }
    if items.is_empty() {
        return Err(CaptureError::api("error.capture.copy_file_failed"));
    }
    let array = NSArray::from_retained_slice(&items);
    if pasteboard.writeObjects(&array) {
        log::info!("clipboard files count={}", items.len());
        Ok(())
    } else {
        log::warn!("clipboard write failed kind=file");
        Err(CaptureError::api("error.capture.copy_file_failed"))
    }
}

#[cfg(target_os = "linux")]
fn copy_files_linux(paths: &[&Path]) -> Result<(), CaptureError> {
    if std::env::var_os("DISPLAY").is_none() {
        return Err(CaptureError::unavailable(
            "error.capture.copy_file_wayland_unsupported",
        ));
    }
    use std::sync::atomic::{AtomicU64, Ordering};
    use x11rb::connection::Connection;
    use x11rb::protocol::xproto::{self, AtomEnum, ConnectionExt as XprotoExt, PropMode};
    use x11rb::protocol::Event;
    use x11rb::wrapper::ConnectionExt as WrapperExt;

    static OWNER_GEN: AtomicU64 = AtomicU64::new(0);
    let uri_list = format_uri_list(paths);
    let gnome_files = format_gnome_copied_files(paths);
    if uri_list.is_empty() {
        return Err(CaptureError::api("error.capture.copy_file_failed"));
    }
    let (conn, screen_num) =
        x11rb::connect(None).map_err(|_| CaptureError::api("error.capture.copy_file_failed"))?;
    let screen = conn
        .setup()
        .roots
        .get(screen_num)
        .ok_or_else(|| CaptureError::api("error.capture.copy_file_failed"))?;
    let root = screen.root;
    let intern = |name: &[u8]| -> Option<u32> {
        conn.intern_atom(false, name)
            .ok()?
            .reply()
            .ok()
            .map(|r| r.atom)
            .filter(|a| *a != 0)
    };
    let (Some(clipboard), Some(targets), Some(uri_atom), Some(gnome_atom), Some(utf8_atom)) = (
        intern(b"CLIPBOARD"),
        intern(b"TARGETS"),
        intern(b"text/uri-list"),
        intern(b"x-special/gnome-copied-files"),
        intern(b"UTF8_STRING"),
    ) else {
        return Err(CaptureError::api("error.capture.copy_file_failed"));
    };
    let win = conn
        .generate_id()
        .map_err(|_| CaptureError::api("error.capture.copy_file_failed"))?;
    conn.create_window(
        0,
        win,
        root,
        0,
        0,
        1,
        1,
        0,
        xproto::WindowClass::INPUT_ONLY,
        0,
        &xproto::CreateWindowAux::new(),
    )
    .map_err(|_| CaptureError::api("error.capture.copy_file_failed"))?;
    conn.set_selection_owner(win, clipboard, x11rb::CURRENT_TIME)
        .map_err(|_| CaptureError::api("error.capture.copy_file_failed"))?;
    let _ = conn.flush();

    let gen = OWNER_GEN.fetch_add(1, Ordering::SeqCst) + 1;
    let plain_text = paths
        .iter()
        .map(|p| p.display().to_string())
        .collect::<Vec<_>>()
        .join("\n");
    std::thread::Builder::new()
        .name("cropmark-x11-clipfile".into())
        .spawn(move || {
            let target_atoms = [targets, uri_atom, gnome_atom, utf8_atom];
            while OWNER_GEN.load(Ordering::SeqCst) == gen {
                let Ok(event) = conn.wait_for_event() else {
                    break;
                };
                match event {
                    Event::SelectionClear(ev) if ev.selection == clipboard => break,
                    Event::SelectionRequest(req) if req.selection == clipboard => {
                        let property = if req.property == 0 {
                            req.target
                        } else {
                            req.property
                        };
                        let served = if req.target == targets {
                            conn.change_property32(
                                PropMode::REPLACE,
                                req.requestor,
                                property,
                                AtomEnum::ATOM,
                                &target_atoms,
                            )
                            .is_ok()
                        } else if req.target == uri_atom {
                            conn.change_property8(
                                PropMode::REPLACE,
                                req.requestor,
                                property,
                                uri_atom,
                                uri_list.as_bytes(),
                            )
                            .is_ok()
                        } else if req.target == gnome_atom {
                            conn.change_property8(
                                PropMode::REPLACE,
                                req.requestor,
                                property,
                                gnome_atom,
                                gnome_files.as_bytes(),
                            )
                            .is_ok()
                        } else if req.target == utf8_atom {
                            conn.change_property8(
                                PropMode::REPLACE,
                                req.requestor,
                                property,
                                utf8_atom,
                                plain_text.as_bytes(),
                            )
                            .is_ok()
                        } else {
                            false
                        };
                        let notify = xproto::SelectionNotifyEvent {
                            response_type: xproto::SELECTION_NOTIFY_EVENT,
                            sequence: 0,
                            time: req.time,
                            requestor: req.requestor,
                            selection: req.selection,
                            target: req.target,
                            property: if served { property } else { 0 },
                        };
                        let _ = conn.send_event(false, req.requestor, xproto::EventMask::NO_EVENT, notify);
                        let _ = conn.flush();
                    }
                    _ => {}
                }
            }
            let _ = conn.destroy_window(win);
            let _ = conn.flush();
        })
        .map_err(|_| CaptureError::api("error.capture.copy_file_failed"))?;
    log::info!("clipboard files count={}", paths.len());
    Ok(())
}

#[cfg(not(windows))]
pub(crate) fn log_image_result(frame: &Frame, result: &Result<(), CaptureError>) {
    match result {
        Ok(()) => log::info!(
            "clipboard image bytes={} size={}x{}",
            frame.rgba.len(),
            frame.width,
            frame.height
        ),
        Err(error) => log::warn!("clipboard image failed kind={:?}", error.kind),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ClipboardGuard {
    pub written: bool,
}

impl ClipboardGuard {
    pub fn commit_success(&mut self) {
        self.written = true;
    }
}

#[cfg(all(test, target_os = "macos"))]
mod macos_tests {
    use super::*;
    use crate::capture::buffer::{decode_png, encode_png};
    use objc2_app_kit::{NSPasteboard, NSPasteboardTypePNG};

    #[test]
    fn macos_clipboard_writes_only_png_with_retina_phys_and_no_tiff() {
        let mut frame = Frame {
            width: 4,
            height: 2,
            rgba: vec![
                255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 0, 255,
                10, 20, 30, 255, 40, 50, 60, 255, 70, 80, 90, 255, 100, 110, 120, 255,
            ],
            scale: 2.0,
        };

        // 1. Fresh encoding includes 2x pHYs (144 DPI -> 5669 px/m)
        let png_2x = prepare_macos_clipboard_png(&frame, None).expect("png 2x");
        assert_eq!(find_png_phys(&png_2x), Some((5669, 5669, 1)));
        assert_eq!(decode_png(&png_2x).expect("decode 2x").rgba, frame.rgba);

        // 2. Pre-encoded PNG without pHYs gets pHYs inserted without losing pixels
        let plain = encode_png(&frame).expect("plain png");
        assert_eq!(find_png_phys(&plain), None);
        let patched = prepare_macos_clipboard_png(&frame, Some(&plain)).expect("patched png");
        assert_eq!(find_png_phys(&patched), Some((5669, 5669, 1)));
        assert_eq!(decode_png(&patched).expect("decode patched").rgba, frame.rgba);

        // 3. 1x scale produces 72 DPI (2835 px/m)
        frame.scale = 1.0;
        let png_1x = prepare_macos_clipboard_png(&frame, None).expect("png 1x");
        assert_eq!(find_png_phys(&png_1x), Some((2835, 2835, 1)));

        // 4. Isolated NSPasteboard receives ONLY public.png (no public.tiff / NeXT TIFF!)
        let pb = NSPasteboard::pasteboardWithUniqueName();
        write_png_to_pasteboard(&pb, &png_2x).expect("write png to unique pasteboard");
        let item_types: Vec<String> = pb
            .pasteboardItems()
            .map(|items| {
                items
                    .iter()
                    .flat_map(|item| item.types().iter().map(|t| t.to_string()).collect::<Vec<_>>())
                    .collect()
            })
            .unwrap_or_default();
        assert_eq!(item_types, vec!["public.png".to_string()]);
        assert!(
            !item_types
                .iter()
                .any(|t| t.to_ascii_lowercase().contains("tiff")),
            "pasteboard item must not contain any TIFF type: {item_types:?}"
        );
        // Top-level pasteboard types: public.png must be the primary (first) type.
        let top_types: Vec<String> = pb
            .types()
            .map(|arr| arr.iter().map(|t| t.to_string()).collect())
            .unwrap_or_default();
        assert_eq!(top_types.first().map(String::as_str), Some("public.png"));

        let png_type = unsafe { NSPasteboardTypePNG };
        let read_back = pb.dataForType(png_type).expect("png data on pasteboard");
        assert_eq!(read_back.to_vec(), png_2x);
        pb.clearContents();
    }
}
