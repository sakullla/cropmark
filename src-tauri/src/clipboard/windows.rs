use std::os::windows::ffi::OsStrExt;
use std::path::Path;

use crate::capture::buffer::{validate_frame, Frame};
use crate::capture::error::CaptureError;

// A positive-height BITMAPV5HEADER plus bottom-up BGRA pixels is accepted by
// legacy Windows applications as well as clients that prefer registered PNG.
fn dib_v5(frame: &Frame) -> Result<Vec<u8>, CaptureError> {
    validate_frame(frame)?;
    if frame.width > i32::MAX as u32
        || frame.height > i32::MAX as u32
        || frame.rgba.len() > u32::MAX as usize
    {
        return Err(CaptureError::invalid_buffer(
            "error.capture.image_too_large",
        ));
    }
    const HEADER: usize = 124;
    let mut dib = vec![0; HEADER + frame.rgba.len()];
    for (offset, value) in [
        (0, HEADER as u32),
        (4, frame.width),
        (8, frame.height),
        (16, 3), // BI_BITFIELDS
        (20, frame.rgba.len() as u32),
        (40, 0x00ff0000),
        (44, 0x0000ff00),
        (48, 0x000000ff),
        (52, 0xff000000),
        (56, 0x73524742), // LCS_sRGB
        (108, 4),         // LCS_GM_IMAGES
    ] {
        dib[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }
    dib[12..14].copy_from_slice(&1u16.to_le_bytes());
    dib[14..16].copy_from_slice(&32u16.to_le_bytes());
    let stride = frame.width as usize * 4;
    for (src, dst) in frame
        .rgba
        .chunks_exact(stride)
        .rev()
        .zip(dib[HEADER..].chunks_exact_mut(stride))
    {
        for (rgba, bgra) in src.chunks_exact(4).zip(dst.chunks_exact_mut(4)) {
            bgra.copy_from_slice(&[rgba[2], rgba[1], rgba[0], rgba[3]]);
        }
    }
    Ok(dib)
}

pub(super) fn copy_frame_with_png(frame: &Frame, png: &[u8]) -> Result<(), CaptureError> {
    let started = std::time::Instant::now();
    // Prepare both representations before acquiring the global clipboard lock.
    let dib = dib_v5(frame)?;
    let prepared_at = started.elapsed();
    if !png.starts_with(b"\x89PNG\r\n\x1a\n") {
        log::warn!("clipboard image failed kind=InvalidBuffer");
        return Err(CaptureError::invalid_buffer("error.capture.png_invalid"));
    }
    let fail = |_error| {
        log::warn!("clipboard write failed kind=image");
        CaptureError::api("error.capture.clipboard_image")
    };
    let format = match clipboard_win::register_format("PNG") {
        Some(format) => format,
        None => {
            log::warn!("clipboard image failed kind=Api");
            return Err(CaptureError::api("error.capture.clipboard_register"));
        }
    };
    // Match arboard/Chromium's bounded retry for other applications temporarily
    // holding the clipboard. Sleep(0) retries exhaust before its owner releases it.
    let mut attempts = 0;
    let _clipboard = loop {
        match clipboard_win::Clipboard::new() {
            Ok(clipboard) => break clipboard,
            Err(error) if attempts == 5 => return Err(fail(error)),
            Err(_) => {
                attempts += 1;
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        }
    };
    clipboard_win::raw::empty().map_err(fail)?;
    clipboard_win::raw::set_without_clear(format.get(), png).map_err(fail)?;
    clipboard_win::raw::set_without_clear(clipboard_win::formats::CF_DIBV5, &dib).map_err(fail)?;
    log::info!(
        "clipboard image bytes={} size={}x{}",
        png.len(),
        frame.width,
        frame.height
    );
    if std::env::var_os("CROPMARK_CAPTURE_TIMING").is_some() {
        eprintln!(
            "Cropmark clipboard: prepare={:?}, write={:?}",
            prepared_at,
            started.elapsed() - prepared_at
        );
    }
    Ok(())
}

/// 构造 Win32 `CF_HDROP` 所需的 `DROPFILES` 载荷（UTF-16LE，双空字符结尾）。
/// 剪贴板「复制为文件」与 COM `IDataObject` 原生拖出共用此载荷。
pub(crate) fn build_dropfiles_payload(paths: &[&Path]) -> Result<Vec<u8>, CaptureError> {
    if paths.is_empty() {
        return Err(CaptureError::invalid_buffer("error.capture.copy_file_failed"));
    }
    // struct DROPFILES { DWORD pFiles; POINT pt; BOOL fNC; BOOL fWide; } = 20 bytes
    const HEADER_SIZE: u32 = 20;
    let mut payload = Vec::with_capacity(HEADER_SIZE as usize + paths.len() * 64);
    payload.extend_from_slice(&HEADER_SIZE.to_le_bytes()); // pFiles
    payload.extend_from_slice(&0i32.to_le_bytes()); // pt.x
    payload.extend_from_slice(&0i32.to_le_bytes()); // pt.y
    payload.extend_from_slice(&0u32.to_le_bytes()); // fNC
    payload.extend_from_slice(&1u32.to_le_bytes()); // fWide = TRUE (UTF-16LE)

    let mut written = 0usize;
    for path in paths {
        let wide: Vec<u16> = path.as_os_str().encode_wide().collect();
        if wide.is_empty() || wide.contains(&0) {
            continue;
        }
        for unit in wide {
            payload.extend_from_slice(&unit.to_le_bytes());
        }
        payload.extend_from_slice(&0u16.to_le_bytes());
        written += 1;
    }
    if written == 0 {
        return Err(CaptureError::invalid_buffer("error.capture.copy_file_failed"));
    }
    // 双空字符终止列表。
    payload.extend_from_slice(&0u16.to_le_bytes());
    Ok(payload)
}

pub(super) fn copy_files(paths: &[&Path]) -> Result<(), CaptureError> {
    let payload = build_dropfiles_payload(paths)?;
    let fail = |_error| {
        log::warn!("clipboard write failed kind=file");
        CaptureError::api("error.capture.copy_file_failed")
    };
    let mut attempts = 0;
    let _clipboard = loop {
        match clipboard_win::Clipboard::new() {
            Ok(clipboard) => break clipboard,
            Err(error) if attempts == 5 => return Err(fail(error)),
            Err(_) => {
                attempts += 1;
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        }
    };
    clipboard_win::raw::empty().map_err(fail)?;
    clipboard_win::raw::set_without_clear(clipboard_win::formats::CF_HDROP, &payload)
        .map_err(fail)?;
    log::info!("clipboard files count={}", paths.len());
    Ok(())
}
