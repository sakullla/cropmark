use std::path::Path;

use arboard::Clipboard;
#[cfg(not(windows))]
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
        let png = crate::capture::buffer::encode_png(frame)?;
        windows::copy_frame_with_png(frame, &png)
    }
    #[cfg(not(windows))]
    copy_frame_native(frame)
}

pub fn copy_frame_with_png(frame: &Frame, png: &[u8]) -> Result<(), CaptureError> {
    #[cfg(windows)]
    {
        windows::copy_frame_with_png(frame, png)
    }
    #[cfg(not(windows))]
    {
        let _ = png;
        copy_frame_native(frame)
    }
}

#[cfg(not(windows))]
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
#[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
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
#[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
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

#[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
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

    #[cfg(test)]
    pub fn on_cancel(&self) -> bool {
        !self.written
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancel_does_not_write_clipboard() {
        let guard = ClipboardGuard::default();
        assert!(guard.on_cancel());
        assert!(!guard.written);
    }

    #[test]
    fn success_marks_clipboard_written() {
        let mut guard = ClipboardGuard::default();
        guard.commit_success();
        assert!(guard.written);
        assert!(!guard.on_cancel());
    }

    #[test]
    fn uri_list_and_gnome_copied_files_encode_spaces_and_unicode() {
        let p1 = Path::new("/tmp/my shot.png");
        let p2 = Path::new("/tmp/截图.webp");
        let uri_list = format_uri_list(&[p1, p2]);
        assert!(uri_list.starts_with("file:///tmp/my%20shot.png\r\n"));
        assert!(uri_list.contains("file:///tmp/%E6%88%AA%E5%9B%BE.webp\r\n"));

        let gnome = format_gnome_copied_files(&[p1, p2]);
        assert!(gnome.starts_with("copy\nfile:///tmp/my%20shot.png\n"));
        assert!(gnome.ends_with("file:///tmp/%E6%88%AA%E5%9B%BE.webp"));
    }

    #[test]
    fn copy_files_rejects_empty_or_nonexistent_paths() {
        assert!(copy_files(&[]).is_err());
        assert!(copy_file(Path::new("nonexistent-cropmark-file-123456.png")).is_err());
    }
}
