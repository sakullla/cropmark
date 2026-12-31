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

/// 水平翻转（左右镜像）:像素 (x, y) → (w-1-x, y),尺寸不变。
pub fn flip_frame_horizontal(frame: &Frame) -> Frame {
    let (width, height) = (frame.width as usize, frame.height as usize);
    if width == 0 || height == 0 || frame.rgba.len() != width.saturating_mul(height).saturating_mul(4)
    {
        return frame.clone();
    }
    let mut rgba = vec![0u8; width * height * 4];
    for y in 0..height {
        let row = y * width;
        for x in 0..width {
            let src = (row + x) * 4;
            let dst = (row + (width - 1 - x)) * 4;
            rgba[dst..dst + 4].copy_from_slice(&frame.rgba[src..src + 4]);
        }
    }
    Frame {
        width: frame.width,
        height: frame.height,
        rgba,
        scale: frame.scale,
    }
}

/// 垂直翻转（上下镜像）:像素 (x, y) → (x, h-1-y),尺寸不变。
pub fn flip_frame_vertical(frame: &Frame) -> Frame {
    let (width, height) = (frame.width as usize, frame.height as usize);
    if width == 0 || height == 0 || frame.rgba.len() != width.saturating_mul(height).saturating_mul(4)
    {
        return frame.clone();
    }
    let row_bytes = width * 4;
    let mut rgba = vec![0u8; row_bytes * height];
    for y in 0..height {
        let src = y * row_bytes;
        let dst = (height - 1 - y) * row_bytes;
        rgba[dst..dst + row_bytes].copy_from_slice(&frame.rgba[src..src + row_bytes]);
    }
    Frame {
        width: frame.width,
        height: frame.height,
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

/// 按 HiDPI 缩放倍数推导 PNG `pHYs` 块的每米像素数（以 72×scale DPI 换算）。
pub fn png_phys_pixels_per_meter(scale: f64) -> u32 {
    let effective = if scale.is_finite() && scale > 0.0 {
        scale.clamp(0.25, 16.0)
    } else {
        1.0
    };
    ((72.0 * effective) / 0.0254).round().clamp(1.0, u32::MAX as f64) as u32
}

/// 编码带 `pHYs` DPI 元数据块的 PNG，使支持 HiDPI/Retina 逻辑尺寸的应用按 `72 * scale` DPI 解析物理尺寸。
pub fn encode_png_with_scale(frame: &Frame, scale: f64) -> Result<Vec<u8>, CaptureError> {
    let png = encode_png(frame)?;
    let ppm = png_phys_pixels_per_meter(scale);
    Ok(insert_png_phys_chunk(png, ppm))
}

fn insert_png_phys_chunk(png: Vec<u8>, ppm: u32) -> Vec<u8> {
    const PNG_SIG: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
    if png.len() < 33 || &png[..8] != PNG_SIG || &png[12..16] != b"IHDR" {
        return png;
    }
    let ihdr_len = u32::from_be_bytes([png[8], png[9], png[10], png[11]]) as usize;
    let insert_pos = 8usize
        .saturating_add(4)
        .saturating_add(4)
        .saturating_add(ihdr_len)
        .saturating_add(4);
    if insert_pos > png.len() {
        return png;
    }
    let mut chunk_body = [0u8; 13];
    chunk_body[..4].copy_from_slice(b"pHYs");
    chunk_body[4..8].copy_from_slice(&ppm.to_be_bytes());
    chunk_body[8..12].copy_from_slice(&ppm.to_be_bytes());
    chunk_body[12] = 1; // unit = meter
    let crc = png_crc32(&chunk_body);

    let mut out = Vec::with_capacity(png.len() + 21);
    out.extend_from_slice(&png[..insert_pos]);
    out.extend_from_slice(&9u32.to_be_bytes());
    out.extend_from_slice(&chunk_body);
    out.extend_from_slice(&crc.to_be_bytes());
    out.extend_from_slice(&png[insert_pos..]);
    out
}

fn png_crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in bytes {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            if crc & 1 != 0 {
                crc = (crc >> 1) ^ 0xEDB8_8320;
            } else {
                crc >>= 1;
            }
        }
    }
    !crc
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
    resize_rgba_with_filter(frame, width, height, image::imageops::FilterType::Triangle)
}

/// 高质量 Lanczos3 重采样，适用于 HiDPI 1× 逻辑分辨率降采样与导出缩放。
pub fn resize_rgba_lanczos3(frame: &Frame, width: u32, height: u32) -> Result<Frame, CaptureError> {
    resize_rgba_with_filter(frame, width, height, image::imageops::FilterType::Lanczos3)
}

/// 当 `frame.scale > 1.0` 时按 Lanczos3 高质量降采样为 1× 逻辑分辨率（`scale = 1.0`）；
/// 非高分屏原样返回克隆。
pub fn downsample_to_logical_1x(frame: &Frame) -> Result<Frame, CaptureError> {
    validate_frame(frame)?;
    if !frame.scale.is_finite() || frame.scale <= 1.0 {
        return Ok(frame.clone());
    }
    let target_w = ((f64::from(frame.width) / frame.scale).round() as u32).max(1);
    let target_h = ((f64::from(frame.height) / frame.scale).round() as u32).max(1);
    let mut resized = resize_rgba_lanczos3(frame, target_w, target_h)?;
    resized.scale = 1.0;
    Ok(resized)
}

fn resize_rgba_with_filter(
    frame: &Frame,
    width: u32,
    height: u32,
    filter: image::imageops::FilterType,
) -> Result<Frame, CaptureError> {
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
    let resized = image::imageops::resize(&source, width, height, filter);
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
    let mut scratch = vec![0.0f32; total_pixels];
    shadow_box_blur_in_place(&mut mask, &mut scratch, w, h, blur_radius);
    shadow_box_blur_in_place(&mut mask, &mut scratch, w, h, blur_radius);
    drop(scratch);

    let mut rgba = vec![0u8; total_bytes];
    const SHADOW_OPACITY: f32 = 0.34;
    for (i, &shade) in mask.iter().enumerate() {
        let a = (shade * SHADOW_OPACITY * 255.0).round().clamp(0.0, 255.0) as u8;
        rgba[i * 4 + 3] = a;
    }
    drop(mask);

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

fn shadow_box_blur_in_place(
    buf: &mut [f32],
    scratch: &mut [f32],
    width: usize,
    height: usize,
    radius: usize,
) {
    if radius == 0 || width == 0 || height == 0 {
        return;
    }
    // 水平通：按行滑窗写入 scratch（连续内存访问，无额外分配）。
    for y in 0..height {
        let row = y * width;
        let src_row = &buf[row..row + width];
        let dst_row = &mut scratch[row..row + width];
        let init_end = radius.min(width - 1);
        let mut sum = 0.0f32;
        for &v in &src_row[..=init_end] {
            sum += v;
        }
        for x in 0..width {
            let left = x.saturating_sub(radius);
            let right = (x + radius).min(width - 1);
            dst_row[x] = sum / (right - left + 1) as f32;
            if x >= radius {
                sum -= src_row[x - radius];
            }
            let next_right = x + radius + 1;
            if next_right < width {
                sum += src_row[next_right];
            }
        }
    }
    // 垂直通：按行推进列累加器写回 buf，消除按列跨步缓存未命中。
    let mut col_sums = vec![0.0f32; width];
    let init_end = radius.min(height - 1);
    for y in 0..=init_end {
        let src_row = &scratch[y * width..(y + 1) * width];
        for x in 0..width {
            col_sums[x] += src_row[x];
        }
    }
    for y in 0..height {
        let top = y.saturating_sub(radius);
        let bottom = (y + radius).min(height - 1);
        let inv_count = 1.0 / (bottom - top + 1) as f32;
        let dst_row = &mut buf[y * width..(y + 1) * width];
        for x in 0..width {
            dst_row[x] = col_sums[x] * inv_count;
        }
        if y >= radius {
            let remove_row = &scratch[(y - radius) * width..(y - radius + 1) * width];
            for x in 0..width {
                col_sums[x] -= remove_row[x];
            }
        }
        let next_bottom = y + radius + 1;
        if next_bottom < height {
            let add_row = &scratch[next_bottom * width..(next_bottom + 1) * width];
            for x in 0..width {
                col_sums[x] += add_row[x];
            }
        }
    }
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

    fn find_png_phys(png: &[u8]) -> Option<(u32, u32, u8)> {
        let mut pos = 8usize;
        while pos + 12 <= png.len() {
            let len = u32::from_be_bytes([png[pos], png[pos + 1], png[pos + 2], png[pos + 3]])
                as usize;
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

    #[test]
    fn flip_phys_dpi_and_lanczos_downsample() {
        let mut rgba = Vec::with_capacity(3 * 2 * 4);
        for y in 0..2u8 {
            for x in 0..3u8 {
                rgba.extend_from_slice(&[x + 1, y + 10, 42, 255]);
            }
        }
        let mut frame = accept_buffer(RawBuffer::ready(3, 2, rgba)).expect("frame");
        frame.scale = 2.0;

        let fh = flip_frame_horizontal(&frame);
        assert_eq!((fh.width, fh.height, fh.scale), (3, 2, 2.0));
        // (0,0) gets old (2,0) = [3, 10, 42, 255]
        assert_eq!(&fh.rgba[0..4], &[3, 10, 42, 255]);
        // (2,1) gets old (0,1) = [1, 11, 42, 255]
        let br = 5 * 4;
        assert_eq!(&fh.rgba[br..br + 4], &[1, 11, 42, 255]);
        assert_eq!(flip_frame_horizontal(&fh).rgba, frame.rgba);

        let fv = flip_frame_vertical(&frame);
        assert_eq!((fv.width, fv.height, fv.scale), (3, 2, 2.0));
        // (0,0) gets old (0,1) = [1, 11, 42, 255]
        assert_eq!(&fv.rgba[0..4], &[1, 11, 42, 255]);
        // (2,1) gets old (2,0) = [3, 10, 42, 255]
        assert_eq!(&fv.rgba[br..br + 4], &[3, 10, 42, 255]);
        assert_eq!(flip_frame_vertical(&fv).rgba, frame.rgba);

        // 1x & 2x pHYs chunks + valid CRC roundtrip via decode_png
        let png_1x = encode_png_with_scale(&frame, 1.0).expect("png 1x");
        assert_eq!(find_png_phys(&png_1x), Some((2835, 2835, 1)));
        assert_eq!(decode_png(&png_1x).expect("decode 1x").rgba, frame.rgba);

        let png_2x = encode_png_with_scale(&frame, 2.0).expect("png 2x");
        assert_eq!(find_png_phys(&png_2x), Some((5669, 5669, 1)));
        assert_eq!(decode_png(&png_2x).expect("decode 2x").rgba, frame.rgba);

        // Lanczos3 1x logical downsample
        let hi = Frame {
            width: 80,
            height: 60,
            rgba: vec![120u8; 80 * 60 * 4],
            scale: 2.0,
        };
        let lo = downsample_to_logical_1x(&hi).expect("downsample 2x");
        assert_eq!((lo.width, lo.height), (40, 30));
        assert_eq!(lo.scale, 1.0);

        let unchanged = downsample_to_logical_1x(&lo).expect("downsample 1x noop");
        assert_eq!((unchanged.width, unchanged.height), (40, 30));
    }
}
