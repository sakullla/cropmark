use crate::error::CaptureError;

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

    pub fn uninitialized() -> Self {
        Self {
            width: 0,
            height: 0,
            bytes: Vec::new(),
            init: FrameInit::Uninitialized,
        }
    }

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

pub fn crop_desktop_to_monitor(
    frame: Frame,
    monitor: &crate::geometry::MonitorGeom,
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

    let mut rgba = vec![0u8; total_bytes];
    const SHADOW_OPACITY: f32 = 0.34;
    for (i, &shade) in pass2.iter().enumerate() {
        let a = (shade * SHADOW_OPACITY * 255.0).round().clamp(0.0, 255.0) as u8;
        rgba[i * 4 + 3] = a;
    }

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

pub fn decode_png(bytes: &[u8]) -> Result<Frame, CaptureError> {
    let (width, height, rgba) = decode_rgba(bytes)?;
    accept_buffer(RawBuffer::ready(width, height, rgba))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::CaptureErrorKind;

    #[test]
    fn buffer_validation_transforms_and_codec_roundtrips() {
        assert_eq!(
            accept_buffer(RawBuffer::uninitialized()).unwrap_err().kind,
            CaptureErrorKind::InvalidBuffer
        );
        assert_eq!(
            accept_buffer(RawBuffer::ready(0, 4, vec![])).unwrap_err().kind,
            CaptureErrorKind::InvalidBuffer
        );
        assert_eq!(
            accept_buffer(RawBuffer::ready(2, 2, vec![0; 12])).unwrap_err().kind,
            CaptureErrorKind::InvalidBuffer
        );

        let mut rgba = Vec::with_capacity(4 * 3 * 4);
        for y in 0..3u8 {
            for x in 0..4u8 {
                rgba.extend_from_slice(&[x * 60, y * 80, 128, if x == 0 && y == 0 { 0 } else { 255 }]);
            }
        }
        let frame = accept_buffer(RawBuffer::ready(4, 3, rgba)).expect("valid buffer");

        let cropped = crop_rgba(&frame, 1, 1, 2, 2).expect("crop");
        assert_eq!((cropped.width, cropped.height), (2, 2));
        assert_eq!(&cropped.rgba[0..4], &[60, 80, 128, 255]);
        assert!(crop_rgba(&frame, 3, 0, 2, 1).is_err());

        let cw = rotate_frame_cw(&frame);
        assert_eq!((cw.width, cw.height), (3, 4));
        let restored = rotate_frame_ccw(&cw);
        assert_eq!(restored.rgba, frame.rgba);

        let png = encode_png(&frame).expect("png");
        let decoded = decode_png(&png).expect("decode png");
        assert_eq!((decoded.width, decoded.height), (4, 3));
        assert_eq!(decoded.rgba, frame.rgba);

        let jpeg = encode_jpeg(&frame, 90).expect("jpeg");
        let jpeg_img = image::load_from_memory(&jpeg).expect("decode jpeg").to_rgb8();
        // Transparent top-left pixel must flatten over white.
        assert!(jpeg_img.get_pixel(0, 0).0[0] > 200);

        let webp_bytes = encode_webp(&frame, 85).expect("webp");
        let decoded_webp = webp::Decoder::new(&webp_bytes).decode().expect("decode webp");
        assert_eq!((decoded_webp.width(), decoded_webp.height()), (4, 3));

        let resized = resize_rgba(&frame, 2, 2).expect("resize");
        assert_eq!((resized.width, resized.height), (2, 2));
        assert_eq!(fit_display(4000, 2000, 1000), (1000, 500));

        let mut premul = [64, 32, 0, 128, 10, 20, 30, 0];
        unpremultiply_rgba(&mut premul);
        assert_eq!(&premul[0..4], &[128, 64, 0, 128]);
        assert_eq!(&premul[4..8], &[0, 0, 0, 0]);

        let shadowed = apply_window_shadow(&Frame {
            width: 24,
            height: 20,
            rgba: vec![200u8; 24 * 20 * 4],
            scale: 1.0,
        })
        .expect("shadow");
        assert!(shadowed.width > 24 && shadowed.height > 20);
        assert_eq!(shadowed.rgba[3], 0);
    }
}
