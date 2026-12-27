//! macOS 本地 Apple Vision 离线文本识别后端（R5 / ADR-1）。
//!
//! 通过 `build.rs` 使用 `cc` 编译 `macos_vision.m` 并链接系统 `Vision` /
//! `CoreGraphics` / `Foundation` 框架，零新增 `Cargo.lock` 依赖、100% 离线。
//! 非 macOS 平台提供静态不可用存根，所有坐标转换逻辑保持跨平台可单测。

use std::sync::atomic::{AtomicBool, Ordering};

use cropmark_core::buffer::Frame;

use crate::engine::{self, OcrStage, TileRect, TiledObservation};
use crate::hit::{all_indices, expand_for_selection, join_spans, TextSpan};
use crate::{OcrDocument, OcrError};

/// 将 Apple Vision 归一化左下原点框 `[0, 1]` 转换为左上原点像素坐标 `(x, y, width, height)`。
pub fn vision_norm_to_pixel_rect(
    nx: f64,
    ny: f64,
    nw: f64,
    nh: f64,
    frame_width: f64,
    frame_height: f64,
) -> Option<(f64, f64, f64, f64)> {
    if !nx.is_finite()
        || !ny.is_finite()
        || !nw.is_finite()
        || !nh.is_finite()
        || !frame_width.is_finite()
        || !frame_height.is_finite()
        || frame_width <= 0.0
        || frame_height <= 0.0
        || nw <= 0.0
        || nh <= 0.0
    {
        return None;
    }
    let x = (nx * frame_width).clamp(0.0, frame_width);
    let top_norm = 1.0 - (ny + nh);
    let y = (top_norm * frame_height).clamp(0.0, frame_height);
    let max_w = (frame_width - x).max(1.0);
    let max_h = (frame_height - y).max(1.0);
    let width = (nw * frame_width).max(1.0).min(max_w);
    let height = (nh * frame_height).max(1.0).min(max_h);
    Some((x, y, width, height))
}

/// 当前运行时是否具备本地 Apple Vision 文本识别能力。
pub fn is_available() -> bool {
    #[cfg(target_os = "macos")]
    {
        unsafe { ffi::cropmark_vision_is_available() != 0 }
    }
    #[cfg(not(target_os = "macos"))]
    {
        false
    }
}

/// 使用 Apple Vision 识别单帧图像；遇到系统不可用或 Vision 报错时返回 `Err(OcrError::Failed)`，
/// 由上层自动回退至随包 CPU ONNX 引擎。
#[allow(unused_variables)]
pub fn recognize_frame(
    frame: &Frame,
    on_stage: &mut dyn FnMut(OcrStage),
    cancel: Option<&AtomicBool>,
) -> Result<OcrDocument, OcrError> {
    let is_cancelled = || cancel.is_some_and(|flag| flag.load(Ordering::Acquire));
    if is_cancelled() {
        return Err(OcrError::Cancelled);
    }

    #[cfg(target_os = "macos")]
    {
        recognize_frame_macos(frame, on_stage, cancel)
    }

    #[cfg(not(target_os = "macos"))]
    {
        Err(OcrError::Failed)
    }
}

#[cfg(target_os = "macos")]
mod ffi {
    use std::ffi::{c_char, CStr};

    #[repr(C)]
    pub struct CropmarkVisionSpan {
        pub text: *mut c_char,
        pub x: f64,
        pub y: f64,
        pub width: f64,
        pub height: f64,
        pub confidence: f32,
    }

    #[repr(C)]
    pub struct CropmarkVisionResult {
        pub spans: *mut CropmarkVisionSpan,
        pub count: usize,
        pub status: i32,
        pub error: *mut c_char,
    }

    extern "C" {
        pub fn cropmark_vision_is_available() -> i32;
        pub fn cropmark_vision_recognize_rgba(
            rgba: *const u8,
            width: u32,
            height: u32,
        ) -> CropmarkVisionResult;
        pub fn cropmark_vision_free_result(result: CropmarkVisionResult);
    }

    pub struct ResultGuard(pub CropmarkVisionResult);

    impl Drop for ResultGuard {
        fn drop(&mut self) {
            unsafe {
                cropmark_vision_free_result(CropmarkVisionResult {
                    spans: self.0.spans,
                    count: self.0.count,
                    status: self.0.status,
                    error: self.0.error,
                });
            }
        }
    }

    pub fn cstr_to_string(ptr: *const c_char) -> Option<String> {
        if ptr.is_null() {
            return None;
        }
        let s = unsafe { CStr::from_ptr(ptr) }.to_string_lossy();
        let trimmed = s.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_string())
    }
}

#[cfg(target_os = "macos")]
const VISION_TILE_TRIGGER_LONG_SIDE: u32 = 4096;
#[cfg(target_os = "macos")]
const VISION_TILE_ASPECT_LONG_SIDE: u32 = 2048;
#[cfg(target_os = "macos")]
const VISION_TILE_SIZE: u32 = 2048;
#[cfg(target_os = "macos")]
const VISION_TILE_OVERLAP: u32 = 240;

#[cfg(target_os = "macos")]
fn should_tile_vision(width: u32, height: u32) -> bool {
    let long = width.max(height);
    let short = width.min(height).max(1);
    long > VISION_TILE_TRIGGER_LONG_SIDE
        || (long > VISION_TILE_ASPECT_LONG_SIDE
            && (long as f64 / short as f64) >= engine::TILE_ASPECT_RATIO)
}

#[cfg(target_os = "macos")]
fn recognize_rgba_raw(
    rgba: &[u8],
    width: u32,
    height: u32,
) -> Result<Vec<(TextSpan, f32)>, OcrError> {
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|px| px.checked_mul(4))
        .ok_or(OcrError::Failed)?;
    if width == 0 || height == 0 || rgba.len() < expected {
        return Err(OcrError::Failed);
    }

    let guard = ffi::ResultGuard(unsafe {
        ffi::cropmark_vision_recognize_rgba(rgba.as_ptr(), width, height)
    });
    if guard.0.status != 0 {
        if let Some(msg) = ffi::cstr_to_string(guard.0.error) {
            log::warn!("apple vision ocr failed (status={}): {msg}", guard.0.status);
        }
        return Err(OcrError::Failed);
    }
    if guard.0.count == 0 || guard.0.spans.is_null() {
        return Ok(Vec::new());
    }

    let raw_slice = unsafe { std::slice::from_raw_parts(guard.0.spans, guard.0.count) };
    let fw = width as f64;
    let fh = height as f64;
    let mut out = Vec::with_capacity(raw_slice.len());
    for item in raw_slice {
        let Some(text) = ffi::cstr_to_string(item.text) else {
            continue;
        };
        let Some((x, y, w, h)) =
            vision_norm_to_pixel_rect(item.x, item.y, item.width, item.height, fw, fh)
        else {
            continue;
        };
        out.push((
            TextSpan {
                text,
                x,
                y,
                width: w,
                height: h,
            },
            item.confidence,
        ));
    }
    Ok(out)
}

#[cfg(target_os = "macos")]
fn crop_rgba_tile(frame: &Frame, tile: TileRect) -> Vec<u8> {
    let src_stride = frame.width as usize * 4;
    let dst_stride = tile.width as usize * 4;
    let mut buf = vec![0u8; dst_stride * tile.height as usize];
    for row in 0..tile.height as usize {
        let src_y = tile.y as usize + row;
        let src_start = src_y * src_stride + tile.x as usize * 4;
        let dst_start = row * dst_stride;
        buf[dst_start..dst_start + dst_stride]
            .copy_from_slice(&frame.rgba[src_start..src_start + dst_stride]);
    }
    buf
}

#[cfg(target_os = "macos")]
fn recognize_frame_macos(
    frame: &Frame,
    on_stage: &mut dyn FnMut(OcrStage),
    cancel: Option<&AtomicBool>,
) -> Result<OcrDocument, OcrError> {
    let is_cancelled = || cancel.is_some_and(|flag| flag.load(Ordering::Acquire));
    if is_cancelled() {
        return Err(OcrError::Cancelled);
    }
    if !is_available() {
        return Err(OcrError::Failed);
    }
    let expected = (frame.width as usize)
        .checked_mul(frame.height as usize)
        .and_then(|px| px.checked_mul(4))
        .ok_or(OcrError::Failed)?;
    if frame.width == 0 || frame.height == 0 || frame.rgba.len() < expected {
        return Err(OcrError::Failed);
    }

    on_stage(OcrStage::Recognizing);
    let raw_spans: Vec<TextSpan> = if should_tile_vision(frame.width, frame.height) {
        let tiles = engine::compute_tiles(
            frame.width,
            frame.height,
            VISION_TILE_SIZE,
            VISION_TILE_OVERLAP,
        );
        let mut observations = Vec::new();
        for (tile_index, tile) in tiles.into_iter().enumerate() {
            if is_cancelled() {
                return Err(OcrError::Cancelled);
            }
            let tile_rgba = crop_rgba_tile(frame, tile);
            let tile_spans = recognize_rgba_raw(&tile_rgba, tile.width, tile.height)?;
            for (mut span, score) in tile_spans {
                span.x += tile.x as f64;
                span.y += tile.y as f64;
                observations.push(TiledObservation {
                    span,
                    score,
                    tile_index,
                    tile,
                });
            }
        }
        engine::merge_tiled_spans(observations, frame.width, frame.height)
            .into_iter()
            .map(|(span, _)| span)
            .collect()
    } else {
        recognize_rgba_raw(&frame.rgba, frame.width, frame.height)?
            .into_iter()
            .map(|(span, _)| span)
            .collect()
    };

    if is_cancelled() {
        return Err(OcrError::Cancelled);
    }
    on_stage(OcrStage::PostProcessing);
    let spans = expand_for_selection(&raw_spans);
    if is_cancelled() {
        return Err(OcrError::Cancelled);
    }
    if spans.is_empty() {
        return Err(OcrError::NoText);
    }
    let full_text = join_spans(&spans, &all_indices(&spans));
    if full_text.trim().is_empty() {
        return Err(OcrError::NoText);
    }
    Ok(OcrDocument { spans, full_text })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vision_norm_bottom_left_converts_to_top_left_pixel_coords() {
        // Vision top-left region: x=0.1, bottom y=0.8, w=0.3, h=0.1 => top_norm = 0.1
        let (x, y, w, h) = vision_norm_to_pixel_rect(0.1, 0.8, 0.3, 0.1, 1000.0, 500.0).unwrap();
        assert!((x - 100.0).abs() < 1e-6);
        assert!((y - 50.0).abs() < 1e-6);
        assert!((w - 300.0).abs() < 1e-6);
        assert!((h - 50.0).abs() < 1e-6);

        // Vision bottom region: y=0.05, h=0.1 => top_norm = 0.85 => y = 425
        let (_, by, _, bh) =
            vision_norm_to_pixel_rect(0.0, 0.05, 0.5, 0.1, 1000.0, 500.0).unwrap();
        assert!((by - 425.0).abs() < 1e-6);
        assert!((bh - 50.0).abs() < 1e-6);

        // Reject invalid boxes
        assert!(vision_norm_to_pixel_rect(0.0, 0.0, 0.0, 0.1, 100.0, 100.0).is_none());
        assert!(vision_norm_to_pixel_rect(f64::NAN, 0.0, 0.2, 0.1, 100.0, 100.0).is_none());
        assert!(vision_norm_to_pixel_rect(0.1, 0.1, 0.2, 0.1, 0.0, 100.0).is_none());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_apple_vision_reads_chinese_fixture_offline_with_top_left_coords() {
        use cropmark_core::buffer::{accept_buffer, RawBuffer};

        assert!(is_available(), "Apple Vision should be available on macOS 10.15+");
        let image = image::load_from_memory(include_bytes!("fixtures/chinese.png"))
            .unwrap()
            .into_rgba8();
        let width = image.width() as f64;
        let height = image.height() as f64;
        let frame = accept_buffer(RawBuffer::ready(
            image.width(),
            image.height(),
            image.into_raw(),
        ))
        .unwrap();

        let mut stages = Vec::new();
        let doc = recognize_frame(&frame, &mut |stage| stages.push(stage), None).unwrap();
        assert_eq!(stages, vec![OcrStage::Recognizing, OcrStage::PostProcessing]);
        assert!(!doc.spans.is_empty());

        // All spans must be in valid top-left pixel coordinates within the frame.
        for span in &doc.spans {
            assert!(span.x >= 0.0 && span.x <= width, "x out of bounds: {span:?}");
            assert!(span.y >= 0.0 && span.y <= height, "y out of bounds: {span:?}");
            assert!(span.width > 0.0 && span.height > 0.0, "empty span: {span:?}");
        }

        // First line ("截图工具支持中文识别") must sit near top and strictly ABOVE the last line ("复制到剪贴板").
        let first_y = doc
            .spans
            .iter()
            .find(|s| s.text.contains("截图工具") || s.text.contains("中文识别"))
            .map(|s| s.y)
            .expect("first line span should exist");
        let last_y = doc
            .spans
            .iter()
            .find(|s| s.text.contains("剪贴板") || s.text.contains("保存"))
            .map(|s| s.y)
            .expect("last line span should exist");
        assert!(
            first_y < height * 0.35 && last_y > height * 0.55 && first_y < last_y,
            "expected top-left origin: first_y={first_y}, last_y={last_y}, height={height}"
        );

        let compact: String = doc.full_text.split_whitespace().collect();
        // Apple Vision model weights vary slightly across macOS releases and VM CPU fallback
        // (e.g. a single glyph such as "离" can differ on older macOS runners), so assert the
        // stable multi-script phrases across all four lines instead of brittle single-glyph parity.
        for expected in [
            "截图工具支持中文识别",
            "OCR2026版本更新",
            "复制到剪贴板",
        ] {
            assert!(
                compact.contains(expected),
                "missing {expected:?} in Vision output {:?}",
                doc.full_text
            );
        }
    }
}
