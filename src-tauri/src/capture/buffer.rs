use super::error::CaptureError;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameInit {
    Ready,
    Uninitialized,
}

#[derive(Debug, Clone)]
pub struct RawBuffer {
    pub width: u32,
    pub height: u32,
    pub bytes: Vec<u8>,
    pub init: FrameInit,
}

#[derive(Debug, Clone)]
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    pub scale: f64,
}

impl RawBuffer {
    pub fn ready(width: u32, height: u32, bytes: Vec<u8>) -> Self {
        Self {
            width,
            height,
            bytes,
            init: FrameInit::Ready,
        }
    }

    #[cfg(test)]
    pub fn uninitialized() -> Self {
        Self {
            width: 0,
            height: 0,
            bytes: Vec::new(),
            init: FrameInit::Uninitialized,
        }
    }

    #[cfg(test)]
    pub fn is_all_black(&self) -> bool {
        if self.bytes.len() < 4 {
            return false;
        }
        self.bytes
            .chunks_exact(4)
            .all(|px| px[0] == 0 && px[1] == 0 && px[2] == 0)
    }
}

pub fn accept_buffer(raw: RawBuffer) -> Result<Frame, CaptureError> {
    if raw.init == FrameInit::Uninitialized {
        return Err(CaptureError::invalid_buffer(
            "error.capture.buffer_uninitialized",
        ));
    }
    if raw.width == 0 || raw.height == 0 {
        return Err(CaptureError::invalid_buffer(
            "error.capture.buffer_zero_size",
        ));
    }
    if raw.bytes.is_empty() {
        return Err(CaptureError::invalid_buffer("error.capture.buffer_empty"));
    }
    let expected = (raw.width as usize)
        .checked_mul(raw.height as usize)
        .and_then(|pixels| pixels.checked_mul(4));
    if expected != Some(raw.bytes.len()) {
        return Err(CaptureError::invalid_buffer("error.capture.buffer_empty"));
    }
    Ok(Frame {
        width: raw.width,
        height: raw.height,
        rgba: raw.bytes,
        scale: 1.0,
    })
}

pub fn crop_rgba(
    frame: &Frame,
    x: u32,
    y: u32,
    width: u32,
    height: u32,
) -> Result<Frame, CaptureError> {
    if width == 0 || height == 0 {
        return Err(CaptureError::invalid_buffer(
            "error.capture.buffer_zero_size",
        ));
    }
    if x.saturating_add(width) > frame.width || y.saturating_add(height) > frame.height {
        return Err(CaptureError::api("error.capture.region_out_of_bounds"));
    }
    let mut rgba = vec![0u8; width as usize * height as usize * 4];
    for row in 0..height as usize {
        let src = ((y as usize + row) * frame.width as usize + x as usize) * 4;
        let dst = row * width as usize * 4;
        rgba[dst..dst + width as usize * 4]
            .copy_from_slice(&frame.rgba[src..src + width as usize * 4]);
    }
    Ok(Frame {
        width,
        height,
        rgba,
        scale: frame.scale,
    })
}

/// 顺时针旋转 90°:像素 (x, y) → (h-1-y, x),宽高互换。
/// R6:预览旋转与贴图旋转共用同一原语,保证像素与坐标映射的几何一致。
pub fn rotate_frame_cw(frame: &Frame) -> Frame {
    let (width, height) = (frame.width as usize, frame.height as usize);
    if width == 0 || height == 0 {
        return frame.clone();
    }
    let mut rgba = vec![0u8; width * height * 4];
    for y in 0..height {
        for x in 0..width {
            let src = (y * width + x) * 4;
            let dst = (x * height + (height - 1 - y)) * 4;
            rgba[dst..dst + 4].copy_from_slice(&frame.rgba[src..src + 4]);
        }
    }
    Frame {
        width: frame.height,
        height: frame.width,
        rgba,
        scale: frame.scale,
    }
}

/// 逆时针旋转 90°:像素 (x, y) → (y, w-1-x),宽高互换。
pub fn rotate_frame_ccw(frame: &Frame) -> Frame {
    let (width, height) = (frame.width as usize, frame.height as usize);
    if width == 0 || height == 0 {
        return frame.clone();
    }
    let mut rgba = vec![0u8; width * height * 4];
    for y in 0..height {
        for x in 0..width {
            let src = (y * width + x) * 4;
            let dst = ((width - 1 - x) * height + y) * 4;
            rgba[dst..dst + 4].copy_from_slice(&frame.rgba[src..src + 4]);
        }
    }
    Frame {
        width: frame.height,
        height: frame.width,
        rgba,
        scale: frame.scale,
    }
}

#[cfg(any(target_os = "linux", test))]
pub fn crop_desktop_to_monitor(
    frame: Frame,
    monitor: &super::geometry::MonitorGeom,
    desktop_origin_x: i32,
    desktop_origin_y: i32,
) -> Result<Frame, CaptureError> {
    if frame.width == monitor.physical_width && frame.height == monitor.physical_height {
        let mut frame = frame;
        frame.scale = monitor.scale;
        return Ok(frame);
    }
    let x = monitor.physical_x - desktop_origin_x;
    let y = monitor.physical_y - desktop_origin_y;
    if x < 0 || y < 0 {
        return Err(CaptureError::api("error.capture.crop_pointer_monitor"));
    }
    let mut cropped = crop_rgba(
        &frame,
        x as u32,
        y as u32,
        monitor.physical_width,
        monitor.physical_height,
    )?;
    cropped.scale = monitor.scale;
    Ok(cropped)
}

pub fn encode_png(frame: &Frame) -> Result<Vec<u8>, CaptureError> {
    use image::ImageEncoder;
    validate_frame(frame)?;
    let mut bytes = Vec::new();
    image::codecs::png::PngEncoder::new(&mut bytes)
        .write_image(
            &frame.rgba,
            frame.width,
            frame.height,
            image::ExtendedColorType::Rgba8,
        )
        .map_err(|_| CaptureError::api("error.capture.encode_png"))?;
    Ok(bytes)
}

pub fn validate_frame(frame: &Frame) -> Result<(), CaptureError> {
    let expected = (frame.width as usize)
        .checked_mul(frame.height as usize)
        .and_then(|pixels| pixels.checked_mul(4));
    if frame.width == 0 || frame.height == 0 || expected != Some(frame.rgba.len()) {
        return Err(CaptureError::invalid_buffer(
            "error.capture.buffer_mismatch",
        ));
    }
    Ok(())
}

/// RGBA 合成到白底后的 RGB 缓冲(R3):JPEG/WebP 无可用透明通道,
/// alpha=0 的像素必须变白而不是保留原始黑/彩色像素。
pub fn flatten_rgba_over_white(frame: &Frame) -> Result<Vec<u8>, CaptureError> {
    validate_frame(frame)?;
    let mut rgb = Vec::with_capacity(frame.width as usize * frame.height as usize * 3);
    for pixel in frame.rgba.chunks_exact(4) {
        let alpha = u32::from(pixel[3]);
        let blend =
            |channel: u8| ((u32::from(channel) * alpha + 255 * (255 - alpha) + 127) / 255) as u8;
        rgb.extend_from_slice(&[blend(pixel[0]), blend(pixel[1]), blend(pixel[2])]);
    }
    Ok(rgb)
}

pub fn encode_jpeg(frame: &Frame, quality: u8) -> Result<Vec<u8>, CaptureError> {
    let rgb = flatten_rgba_over_white(frame)?;
    let mut jpeg = Vec::new();
    let mut encoder =
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, quality.clamp(1, 100));
    encoder
        .encode(
            &rgb,
            frame.width,
            frame.height,
            image::ExtendedColorType::Rgb8,
        )
        .map_err(|_| CaptureError::api("error.capture.encode_jpeg"))?;
    if jpeg.is_empty() {
        return Err(CaptureError::invalid_buffer("error.capture.buffer_empty"));
    }
    Ok(jpeg)
}

/// 有损 WebP(R1/R3):走 libwebp(webp crate) 按质量档位压缩。
/// 帧含透明/半透明像素时使用 `from_rgba` 保留真实 Alpha 通道（窗口投影、透明背景美化等）；
/// 全不透明帧走 `from_rgb` 保持更小体积。
pub fn encode_webp(frame: &Frame, quality: u8) -> Result<Vec<u8>, CaptureError> {
    validate_frame(frame)?;
    let has_alpha = frame.rgba.chunks_exact(4).any(|px| px[3] < 255);
    let q = f32::from(quality.clamp(1, 100));
    let memory = if has_alpha {
        webp::Encoder::from_rgba(&frame.rgba, frame.width, frame.height)
            .encode_simple(false, q)
            .map_err(|_| CaptureError::api("error.capture.encode_webp"))?
    } else {
        let rgb = flatten_rgba_over_white(frame)?;
        webp::Encoder::from_rgb(&rgb, frame.width, frame.height)
            .encode_simple(false, q)
            .map_err(|_| CaptureError::api("error.capture.encode_webp"))?
    };
    let bytes: &[u8] = &memory;
    if bytes.is_empty() {
        return Err(CaptureError::invalid_buffer("error.capture.buffer_empty"));
    }
    Ok(bytes.to_vec())
}

pub fn fit_display(width: u32, height: u32, max_edge: u32) -> (u32, u32) {
    let width = width.max(1);
    let height = height.max(1);
    let long = width.max(height);
    if long <= max_edge {
        return (width, height);
    }
    let scale = max_edge as f64 / long as f64;
    (
        (width as f64 * scale).round().max(1.0) as u32,
        (height as f64 * scale).round().max(1.0) as u32,
    )
}

pub fn resize_rgba(frame: &Frame, width: u32, height: u32) -> Result<Frame, CaptureError> {
    validate_frame(frame)?;
    if width == 0 || height == 0 {
        return Err(CaptureError::invalid_buffer(
            "error.capture.buffer_zero_size",
        ));
    }
    if frame.width == width && frame.height == height {
        return Ok(frame.clone());
    }
    // 借用原始像素,避免每次生成浮层/缩略图都复制完整 4K 冻结帧。
    let source = image::ImageBuffer::<image::Rgba<u8>, _>::from_raw(
        frame.width,
        frame.height,
        frame.rgba.as_slice(),
    )
    .ok_or_else(|| CaptureError::invalid_buffer("error.capture.buffer_uninitialized"))?;
    let resized = image::imageops::resize(
        &source,
        width,
        height,
        image::imageops::FilterType::Triangle,
    );
    Ok(Frame {
        width,
        height,
        rgba: resized.into_raw(),
        scale: frame.scale,
    })
}

/// 任意编码图像字节解码为 RGBA 像素(图标资产解码共用此入口)。
pub fn decode_rgba(bytes: &[u8]) -> Result<(u32, u32, Vec<u8>), CaptureError> {
    if bytes.is_empty() {
        return Err(CaptureError::invalid_buffer("error.capture.buffer_empty"));
    }
    let image = image::load_from_memory(bytes)
        .map_err(|_| CaptureError::api("error.capture.decode"))?
        .to_rgba8();
    Ok((image.width(), image.height(), image.into_raw()))
}

/// 将预乘 Alpha 的 RGBA8 像素原地去预乘还原为 straight-alpha RGBA8。
/// 用于 CoreGraphics 位图输出带半透明阴影或抗锯齿圆角的透明 PNG 时避免阴影边缘发黑。
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
pub fn unpremultiply_rgba(rgba: &mut [u8]) {
    for px in rgba.chunks_exact_mut(4) {
        let a = px[3];
        if a == 0 {
            px[0] = 0;
            px[1] = 0;
            px[2] = 0;
        } else if a < 255 {
            let alpha = u32::from(a);
            let half = alpha / 2;
            px[0] = (((u32::from(px[0]) * 255 + half) / alpha).min(255)) as u8;
            px[1] = (((u32::from(px[1]) * 255 + half) / alpha).min(255)) as u8;
            px[2] = (((u32::from(px[2]) * 255 + half) / alpha).min(255)) as u8;
        }
    }
}

/// 在透明画布上为单窗帧合成现代柔和外投影与抗锯齿圆角（straight-alpha RGBA8），
/// 供 Windows/Linux 按 `window_shadow` 开关输出与 macOS 一致的透明 PNG 质感。
#[cfg_attr(target_os = "macos", allow(dead_code))]
pub fn apply_window_shadow(frame: &Frame) -> Result<Frame, CaptureError> {
    validate_frame(frame)?;
    let scale = if frame.scale.is_finite() && frame.scale > 0.0 {
        frame.scale
    } else {
        1.0
    };
    let blur_radius = (8.0 * scale).round().clamp(2.0, 32.0) as usize;
    let offset_y = (6.0 * scale).round().clamp(2.0, 24.0) as i32;
    let pad_x = (blur_radius * 2 + (8.0 * scale).round().clamp(4.0, 32.0) as usize) as u32;
    let pad_top = (blur_radius * 2)
        .saturating_sub(offset_y.max(0) as usize)
        .saturating_add((6.0 * scale).round().clamp(4.0, 24.0) as usize) as u32;
    let pad_bottom = (blur_radius * 2 + offset_y.max(0) as usize)
        .saturating_add((8.0 * scale).round().clamp(4.0, 32.0) as usize) as u32;

    let out_w = frame
        .width
        .checked_add(pad_x.saturating_mul(2))
        .ok_or_else(|| CaptureError::invalid_buffer("error.capture.buffer_mismatch"))?;
    let out_h = frame
        .height
        .checked_add(pad_top)
        .and_then(|h| h.checked_add(pad_bottom))
        .ok_or_else(|| CaptureError::invalid_buffer("error.capture.buffer_mismatch"))?;
    let total_pixels = (out_w as usize)
        .checked_mul(out_h as usize)
        .ok_or_else(|| CaptureError::invalid_buffer("error.capture.buffer_mismatch"))?;
    let total_bytes = total_pixels
        .checked_mul(4)
        .ok_or_else(|| CaptureError::invalid_buffer("error.capture.buffer_mismatch"))?;

    let w = out_w as usize;
    let h = out_h as usize;
    let origin_x = pad_x as f32;
    let origin_y = pad_top as f32;
    let fw = frame.width as f32;
    let fh = frame.height as f32;
    let corner_radius = (10.0 * scale as f32).min(fw * 0.5).min(fh * 0.5);

    // 构造窗口圆角阴影掩码（略向下偏移），做两遍可分离盒式模糊近似柔和 Gaussian 投影。
    let mut mask = vec![0.0f32; total_pixels];
    let shadow_origin_y = origin_y + offset_y as f32;
    let mask_y0 = (shadow_origin_y.floor() as isize).max(0) as usize;
    let mask_y1 = ((shadow_origin_y + fh).ceil() as isize).clamp(0, h as isize) as usize;
    let mask_x0 = (origin_x.floor() as isize).max(0) as usize;
    let mask_x1 = ((origin_x + fw).ceil() as isize).clamp(0, w as isize) as usize;
    for y in mask_y0..mask_y1 {
        let ly = y as f32 + 0.5 - shadow_origin_y;
        let row = y * w;
        for x in mask_x0..mask_x1 {
            let lx = x as f32 + 0.5 - origin_x;
            let cov = sdf_round_rect_coverage(lx, ly, fw, fh, corner_radius);
            if cov > 0.0 {
                mask[row + x] = cov;
            }
        }
    }
    let pass1 = shadow_box_blur(&mask, w, h, blur_radius);
    let pass2 = shadow_box_blur(&pass1, w, h, blur_radius);

    // 透明画布底：纯黑直通色 + 柔和阴影 Alpha（不混入白色底，保留 100% 透明背景）。
    let mut rgba = vec![0u8; total_bytes];
    const SHADOW_OPACITY: f32 = 0.34;
    for (i, &shade) in pass2.iter().enumerate() {
        let a = (shade * SHADOW_OPACITY * 255.0).round().clamp(0.0, 255.0) as u8;
        rgba[i * 4 + 3] = a;
    }

    // 将源窗口按圆角覆盖率以 straight-alpha source-over 合成至阴影画布之上。
    let ox = pad_x as usize;
    let oy = pad_top as usize;
    let src_w = frame.width as usize;
    let src_h = frame.height as usize;
    for y in 0..src_h {
        let ly = y as f32 + 0.5;
        let src_row = y * src_w;
        let dst_row = (oy + y) * w + ox;
        let near_vertical_corner = ly < corner_radius + 1.0 || ly > fh - corner_radius - 1.0;
        for x in 0..src_w {
            let cov = if near_vertical_corner {
                let lx = x as f32 + 0.5;
                if lx < corner_radius + 1.0 || lx > fw - corner_radius - 1.0 {
                    sdf_round_rect_coverage(lx, ly, fw, fh, corner_radius)
                } else {
                    1.0
                }
            } else {
                1.0
            };
            if cov <= 0.0 {
                continue;
            }
            let si = (src_row + x) * 4;
            let di = (dst_row + x) * 4;
            let sr = frame.rgba[si];
            let sg = frame.rgba[si + 1];
            let sb = frame.rgba[si + 2];
            let sa = frame.rgba[si + 3];
            if cov >= 1.0 && sa == 255 {
                rgba[di] = sr;
                rgba[di + 1] = sg;
                rgba[di + 2] = sb;
                rgba[di + 3] = 255;
            } else {
                let src_a = (f32::from(sa) / 255.0) * cov.clamp(0.0, 1.0);
                let dst_a = f32::from(rgba[di + 3]) / 255.0;
                let out_a = src_a + dst_a * (1.0 - src_a);
                if out_a > 0.0 {
                    let blend = |s: u8, d: u8| -> u8 {
                        let v = (f32::from(s) / 255.0) * src_a
                            + (f32::from(d) / 255.0) * dst_a * (1.0 - src_a);
                        (v / out_a * 255.0).round().clamp(0.0, 255.0) as u8
                    };
                    rgba[di] = blend(sr, rgba[di]);
                    rgba[di + 1] = blend(sg, rgba[di + 1]);
                    rgba[di + 2] = blend(sb, rgba[di + 2]);
                    rgba[di + 3] = (out_a * 255.0).round().clamp(0.0, 255.0) as u8;
                }
            }
        }
    }

    Ok(Frame {
        width: out_w,
        height: out_h,
        rgba,
        scale: frame.scale,
    })
}

#[cfg_attr(target_os = "macos", allow(dead_code))]
fn sdf_round_rect_coverage(x: f32, y: f32, width: f32, height: f32, radius: f32) -> f32 {
    if width <= 0.0 || height <= 0.0 {
        return 0.0;
    }
    if radius <= 0.0 {
        return if (0.0..width).contains(&x) && (0.0..height).contains(&y) {
            1.0
        } else {
            0.0
        };
    }
    let r = radius.min(width * 0.5).min(height * 0.5);
    let px = x - width * 0.5;
    let py = y - height * 0.5;
    let qx = px.abs() - width * 0.5 + r;
    let qy = py.abs() - height * 0.5 + r;
    let outside = qx.max(0.0).hypot(qy.max(0.0));
    let inside = qx.max(qy).min(0.0);
    (0.5 - (outside + inside - r)).clamp(0.0, 1.0)
}

#[cfg_attr(target_os = "macos", allow(dead_code))]
fn shadow_box_blur(src: &[f32], width: usize, height: usize, radius: usize) -> Vec<f32> {
    if radius == 0 || width == 0 || height == 0 {
        return src.to_vec();
    }
    let mut horiz = vec![0.0f32; src.len()];
    let mut prefix = vec![0.0f32; width.max(height) + 1];
    for y in 0..height {
        let row = y * width;
        prefix[0] = 0.0;
        for x in 0..width {
            prefix[x + 1] = prefix[x] + src[row + x];
        }
        for x in 0..width {
            let left = x.saturating_sub(radius);
            let right = (x + radius).min(width - 1);
            horiz[row + x] = (prefix[right + 1] - prefix[left]) / (right - left + 1) as f32;
        }
    }
    let mut out = vec![0.0f32; src.len()];
    for x in 0..width {
        prefix[0] = 0.0;
        for y in 0..height {
            prefix[y + 1] = prefix[y] + horiz[y * width + x];
        }
        for y in 0..height {
            let top = y.saturating_sub(radius);
            let bottom = (y + radius).min(height - 1);
            out[y * width + x] = (prefix[bottom + 1] - prefix[top]) / (bottom - top + 1) as f32;
        }
    }
    out
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn decode_png(bytes: &[u8]) -> Result<Frame, CaptureError> {
    let (width, height, rgba) = decode_rgba(bytes)?;
    accept_buffer(RawBuffer::ready(width, height, rgba))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn borrowed_resize_matches_owned_pixels_and_preserves_source() {
        let frame = Frame {
            width: 3,
            height: 2,
            rgba: vec![
                255, 0, 0, 255, 0, 255, 0, 128, 0, 0, 255, 0, 20, 40, 60, 255, 200, 80, 40, 255, 5,
                10, 15, 255,
            ],
            scale: 1.5,
        };
        let original = frame.rgba.clone();
        let owned = image::RgbaImage::from_raw(3, 2, original.clone()).unwrap();
        let expected = image::imageops::resize(&owned, 2, 1, image::imageops::FilterType::Triangle);
        let resized = resize_rgba(&frame, 2, 1).unwrap();
        assert_eq!(resized.rgba, expected.into_raw());
        assert_eq!(resized.scale, 1.5);
        assert_eq!(frame.rgba, original);
    }

    #[test]
    fn png_roundtrip_keeps_native_dimensions_and_every_rgba_pixel() {
        let mut frame = accept_buffer(solid(37, 19, [4, 50, 240, 255])).unwrap();
        frame.scale = 1.5;
        frame.rgba[0..4].copy_from_slice(&[255, 10, 20, 128]);
        let decoded = decode_png(&encode_png(&frame).unwrap()).unwrap();
        assert_eq!((decoded.width, decoded.height), (37, 19));
        assert_eq!(decoded.rgba, frame.rgba);
    }

    #[test]
    fn png_rejects_invalid_pixel_lengths_without_panicking() {
        let frame = Frame {
            width: 2,
            height: 2,
            rgba: vec![0; 4],
            scale: 1.0,
        };
        assert!(encode_png(&frame).is_err());
    }

    #[test]
    #[ignore = "manual capture encoding benchmark; run with --ignored --nocapture"]
    fn benchmark_capture_encoding() {
        use std::time::Instant;
        for (width, height) in [(1920, 1080), (3840, 2160)] {
            let mut frame = accept_buffer(solid(width, height, [245, 245, 245, 255])).unwrap();
            for (i, pixel) in frame.rgba.chunks_exact_mut(4).enumerate() {
                let x = i as u32 % width;
                let y = i as u32 / width;
                pixel[0] = (x / 8 + y / 16) as u8;
                pixel[1] = (x / 16 + y / 8) as u8;
                pixel[2] = if y % 24 < 3 { 30 } else { 235 };
            }
            let started = Instant::now();
            let png = encode_png(&frame).unwrap();
            eprintln!(
                "{width}x{height} current PNG: {:?}, {} bytes",
                started.elapsed(),
                png.len()
            );
            assert_eq!(decode_png(&png).unwrap().rgba, frame.rgba);
        }
    }

    fn solid(width: u32, height: u32, rgba: [u8; 4]) -> RawBuffer {
        let mut bytes = Vec::with_capacity((width * height * 4) as usize);
        for _ in 0..width * height {
            bytes.extend_from_slice(&rgba);
        }
        RawBuffer::ready(width, height, bytes)
    }

    #[test]
    fn all_black_valid_buffer_is_success() {
        let raw = solid(8, 8, [0, 0, 0, 255]);
        assert!(raw.is_all_black());
        let frame = accept_buffer(raw).expect("authorized black frame is success");
        assert_eq!(frame.width, 8);
        assert_eq!(frame.height, 8);
        assert!(encode_png(&frame).unwrap().starts_with(&[137, 80, 78, 71]));
    }

    #[test]
    fn empty_buffer_is_failure() {
        let error = accept_buffer(RawBuffer::ready(10, 10, Vec::new())).unwrap_err();
        assert_eq!(
            error.kind,
            super::super::error::CaptureErrorKind::InvalidBuffer
        );
        assert!(error.message.contains("空"));
    }

    #[test]
    fn zero_size_is_failure_even_with_bytes() {
        let error = accept_buffer(RawBuffer::ready(0, 12, vec![0; 4])).unwrap_err();
        assert!(error.message.contains("0"));
    }

    #[test]
    fn uninitialized_is_failure() {
        let error = accept_buffer(RawBuffer::uninitialized()).unwrap_err();
        assert!(error.message.contains("未初始化"));
    }

    #[test]
    fn length_mismatch_is_invalid_buffer() {
        let error = accept_buffer(RawBuffer::ready(2, 2, vec![1, 2, 3])).unwrap_err();
        assert_eq!(
            error.kind,
            super::super::error::CaptureErrorKind::InvalidBuffer
        );
    }

    #[test]
    fn dimensions_whose_size_overflows_are_rejected_without_panicking() {
        let error = accept_buffer(RawBuffer::ready(u32::MAX, u32::MAX, vec![0; 4])).unwrap_err();
        assert_eq!(
            error.kind,
            super::super::error::CaptureErrorKind::InvalidBuffer
        );
    }

    #[test]
    fn crop_copies_physical_pixels() {
        let mut bytes = vec![0u8; 4 * 4 * 4];
        bytes[20..24].copy_from_slice(&[1, 2, 3, 4]);
        let frame = accept_buffer(RawBuffer::ready(4, 4, bytes)).unwrap();
        let cropped = crop_rgba(&frame, 1, 1, 1, 1).unwrap();
        assert_eq!(cropped.rgba, vec![1, 2, 3, 4]);
    }

    #[test]
    fn rotate_frame_cw_moves_left_pixel_up_and_swaps_dimensions() {
        // 2x1 左红右蓝 → 顺时针 90° 后 1x2 上红下蓝。
        let frame =
            accept_buffer(RawBuffer::ready(2, 1, vec![255, 0, 0, 255, 0, 0, 255, 255])).unwrap();
        let rotated = rotate_frame_cw(&frame);
        assert_eq!((rotated.width, rotated.height), (1, 2));
        assert_eq!(&rotated.rgba[0..4], &[255, 0, 0, 255]);
        assert_eq!(&rotated.rgba[4..8], &[0, 0, 255, 255]);
    }

    #[test]
    fn rotate_frame_ccw_moves_left_pixel_down_and_swaps_dimensions() {
        // 2x1 左红右蓝 → 逆时针 90° 后 1x2 上蓝下红。
        let frame =
            accept_buffer(RawBuffer::ready(2, 1, vec![255, 0, 0, 255, 0, 0, 255, 255])).unwrap();
        let rotated = rotate_frame_ccw(&frame);
        assert_eq!((rotated.width, rotated.height), (1, 2));
        assert_eq!(&rotated.rgba[0..4], &[0, 0, 255, 255]);
        assert_eq!(&rotated.rgba[4..8], &[255, 0, 0, 255]);
    }

    #[test]
    fn opposite_rotations_round_trip_and_four_quarters_are_identity() {
        let mut frame = noisy(5, 3);
        frame.scale = 1.75;
        let round_trip = rotate_frame_ccw(&rotate_frame_cw(&frame));
        assert_eq!((round_trip.width, round_trip.height), (5, 3));
        assert_eq!(round_trip.rgba, frame.rgba);
        assert_eq!(round_trip.scale, frame.scale);

        let mut rotated = frame.clone();
        for _ in 0..4 {
            rotated = rotate_frame_cw(&rotated);
        }
        assert_eq!(rotated.rgba, frame.rgba);
    }

    #[test]
    fn fit_display_caps_long_edge() {
        assert_eq!(fit_display(3840, 2160, 1280), (1280, 720));
        assert_eq!(fit_display(800, 600, 1280), (800, 600));
    }

    #[test]
    fn resize_rgba_keeps_requested_display_size() {
        let frame = accept_buffer(solid(8, 4, [10, 20, 30, 255])).unwrap();
        let resized = resize_rgba(&frame, 4, 2).unwrap();
        assert_eq!(resized.width, 4);
        assert_eq!(resized.height, 2);
        assert_eq!(resized.rgba.len(), 4 * 2 * 4);
    }

    fn noisy(width: u32, height: u32) -> Frame {
        let mut bytes = Vec::with_capacity((width * height * 4) as usize);
        for y in 0..height {
            for x in 0..width {
                bytes.extend_from_slice(&[
                    ((x * 37 + y * 11) % 256) as u8,
                    ((x * 5 + y * 83) % 256) as u8,
                    ((x * 149 + y * 29) % 256) as u8,
                    255,
                ]);
            }
        }
        accept_buffer(RawBuffer::ready(width, height, bytes)).unwrap()
    }

    #[test]
    fn jpeg_encodes_alpha_over_white_instead_of_black() {
        let frame = accept_buffer(RawBuffer::ready(4, 4, vec![0u8; 4 * 4 * 4])).unwrap();
        let jpeg = encode_jpeg(&frame, 90).unwrap();
        assert!(jpeg.starts_with(&[0xFF, 0xD8]));
        let decoded = image::load_from_memory(&jpeg).unwrap().to_rgb8();
        for pixel in decoded.pixels() {
            assert!(
                pixel[0] > 245 && pixel[1] > 245 && pixel[2] > 245,
                "transparent pixel must flatten to white, got {pixel:?}"
            );
        }
    }

    #[test]
    fn jpeg_quality_tier_changes_file_size() {
        let frame = noisy(64, 64);
        let high = encode_jpeg(&frame, 90).unwrap();
        let low = encode_jpeg(&frame, 30).unwrap();
        assert!(
            high.len() > low.len(),
            "quality must change jpeg size: high={} low={}",
            high.len(),
            low.len()
        );
    }

    #[test]
    fn webp_quality_tier_changes_file_size_and_decodes() {
        let frame = noisy(64, 64);
        let high = encode_webp(&frame, 90).unwrap();
        let low = encode_webp(&frame, 30).unwrap();
        assert!(high.starts_with(b"RIFF") && &high[8..12] == b"WEBP");
        assert!(
            high.len() > low.len(),
            "quality must change webp size: high={} low={}",
            high.len(),
            low.len()
        );
        let decoded = webp::Decoder::new(&high).decode().expect("webp decode");
        assert_eq!((decoded.width(), decoded.height()), (64, 64));
        assert!(!decoded.is_alpha());
    }

    #[test]
    fn webp_preserves_alpha_for_transparent_frames() {
        // 半透明与全透明混合帧应保留 Alpha 通道，不再强行压白。
        let mut rgba = vec![0u8; 4 * 4 * 4];
        // 左半全透明 (0,0,0,0)，右半不透明红色 (220,30,40,255)，中间一像素半透明 (20,180,90,128)
        for y in 0..4 {
            for x in 2..4 {
                let i = (y * 4 + x) * 4;
                rgba[i..i + 4].copy_from_slice(&[220, 30, 40, 255]);
            }
        }
        let semi_idx = 5 * 4;
        rgba[semi_idx..semi_idx + 4].copy_from_slice(&[20, 180, 90, 128]);
        let frame = accept_buffer(RawBuffer::ready(4, 4, rgba)).unwrap();
        let webp = encode_webp(&frame, 95).unwrap();
        let decoded = webp::Decoder::new(&webp).decode().expect("webp decode");
        assert!(decoded.is_alpha(), "transparent WebP must keep alpha channel");
        let bytes: &[u8] = &decoded;
        // (0,0) 保持透明
        assert_eq!(bytes[3], 0, "fully transparent pixel must remain alpha=0");
        // (1,1) 保持半透明
        let semi_a = bytes[semi_idx + 3];
        assert!(
            semi_a > 60 && semi_a < 200,
            "semi-transparent pixel must stay semi-transparent, got alpha={semi_a}"
        );
        // (3,0) 保持不透明
        assert_eq!(bytes[3 * 4 + 3], 255);
    }

    #[test]
    fn portal_desktop_crops_to_pointer_monitor() {
        let mut bytes = vec![0u8; 4 * 2 * 4];
        bytes[8..12].copy_from_slice(&[9, 8, 7, 6]);
        let frame = accept_buffer(RawBuffer::ready(4, 2, bytes)).unwrap();
        let monitor = super::super::geometry::MonitorGeom::from_physical("right", 2, 0, 2, 2, 1.0);
        let cropped = crop_desktop_to_monitor(frame, &monitor, 0, 0).unwrap();
        assert_eq!(cropped.width, 2);
        assert_eq!(cropped.height, 2);
        assert_eq!(&cropped.rgba[0..4], &[9, 8, 7, 6]);
    }

    #[test]
    fn unpremultiply_rgba_restores_straight_alpha_without_darkening() {
        let mut pixels = vec![
            100, 150, 200, 255, // 不透明像素不变
            50, 25, 0, 0,       // 全透明像素归零
            64, 32, 16, 128,    // 半透明预乘像素还原为 straight-alpha
        ];
        unpremultiply_rgba(&mut pixels);
        assert_eq!(&pixels[0..4], &[100, 150, 200, 255]);
        assert_eq!(&pixels[4..8], &[0, 0, 0, 0]);
        assert_eq!(&pixels[8..12], &[128, 64, 32, 128]);
    }

    #[test]
    fn apply_window_shadow_creates_transparent_canvas_with_soft_shadow_and_intact_center() {
        let mut frame = accept_buffer(solid(60, 40, [240, 220, 200, 255])).unwrap();
        frame.scale = 1.0;
        let shadowed = apply_window_shadow(&frame).unwrap();
        assert!(shadowed.width > frame.width);
        assert!(shadowed.height > frame.height);
        assert_eq!(shadowed.scale, 1.0);

        let pixel = |x: u32, y: u32| -> [u8; 4] {
            let idx = (y as usize * shadowed.width as usize + x as usize) * 4;
            [
                shadowed.rgba[idx],
                shadowed.rgba[idx + 1],
                shadowed.rgba[idx + 2],
                shadowed.rgba[idx + 3],
            ]
        };

        // 四个最外侧边角保持 100% 透明，绝不出现硬切阴影边
        assert_eq!(pixel(0, 0), [0, 0, 0, 0]);
        assert_eq!(pixel(shadowed.width - 1, 0), [0, 0, 0, 0]);
        assert_eq!(pixel(0, shadowed.height - 1), [0, 0, 0, 0]);
        assert_eq!(pixel(shadowed.width - 1, shadowed.height - 1), [0, 0, 0, 0]);

        // 窗口正中心保持原始像素无损不透明
        let pad_x = (shadowed.width - frame.width) / 2;
        let center_x = pad_x + frame.width / 2;
        let center_y = shadowed.height / 2 - 4;
        assert_eq!(pixel(center_x, center_y), [240, 220, 200, 255]);

        // 窗口正下方应有柔和的半透明黑色阴影（0 < alpha < 120）
        let below_y = shadowed.height - 20;
        let shadow_px = pixel(center_x, below_y);
        assert_eq!(&shadow_px[0..3], &[0, 0, 0]);
        assert!(
            shadow_px[3] > 0 && shadow_px[3] < 120,
            "expected soft shadow alpha, got {shadow_px:?}"
        );

        // 2x 缩放输出比 1x 具有更大的阴影画布留白
        let mut retina = frame.clone();
        retina.scale = 2.0;
        let shadowed_2x = apply_window_shadow(&retina).unwrap();
        assert!(shadowed_2x.width > shadowed.width);
        assert!(shadowed_2x.height > shadowed.height);

        // PNG 编码与解码往返保持完整 Alpha 通道
        let png = encode_png(&shadowed).unwrap();
        let decoded = decode_png(&png).unwrap();
        assert_eq!(decoded.rgba, shadowed.rgba);
    }

    #[test]
    fn apply_window_shadow_rejects_invalid_frame() {
        let invalid = Frame {
            width: 10,
            height: 10,
            rgba: vec![0; 4],
            scale: 1.0,
        };
        assert!(apply_window_shadow(&invalid).is_err());
    }
}
