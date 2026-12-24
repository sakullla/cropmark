use image::{imageops, ImageBuffer, Rgba};

/// 单次直接模糊的像素预算：8K 全屏（约 3300 万像素）超过该阈值时先整数倍
/// 降采样、按比例缩小 sigma 模糊后再升采样回原尺寸，保持交互与导出均在毫秒级。
const MAX_BLUR_PIXELS: usize = 512 * 1024;

/// 3 遍盒子模糊近似高斯分布的各遍半径（Kovesi 准则）。
/// 当 `sigma > 0` 时保证至少第一遍半径 >= 1，避免微小 sigma 退化为无变化。
pub(crate) fn box_blur_radii_for_sigma(sigma: f32) -> [usize; 3] {
    if !sigma.is_finite() || sigma <= 0.0 {
        return [0, 0, 0];
    }
    let ideal = ((12.0 * sigma * sigma / 3.0) + 1.0).sqrt();
    let mut wl = ideal.floor() as usize;
    if wl % 2 == 0 {
        wl = wl.saturating_sub(1);
    }
    wl = wl.max(1);
    let wu = wl + 2;
    let wl_f = wl as f32;
    let m_ideal =
        (12.0 * sigma * sigma - 3.0 * wl_f * wl_f - 12.0 * wl_f - 9.0) / (-4.0 * wl_f - 4.0);
    let m = m_ideal.round().clamp(0.0, 3.0) as usize;
    let mut radii = [0usize; 3];
    for (i, slot) in radii.iter_mut().enumerate() {
        let w = if i < m { wl } else { wu };
        *slot = (w.saturating_sub(1)) / 2;
    }
    if radii == [0, 0, 0] {
        radii[0] = 1;
    }
    radii
}

/// 复用工作缓冲区的 3 遍平滑 RGBA 模糊（近似高斯模糊，零逐行/逐列堆分配）。
pub(crate) fn blur_rgba_buffer(rgba: &mut [u8], width: usize, height: usize, sigma: f32) {
    if width < 2 || height < 2 || !sigma.is_finite() || sigma <= 0.0 {
        return;
    }
    let expected = match width.checked_mul(height).and_then(|n| n.checked_mul(4)) {
        Some(len) if len <= rgba.len() => len,
        _ => return,
    };
    let radii = box_blur_radii_for_sigma(sigma);
    if radii.iter().all(|&r| r == 0) {
        return;
    }
    let mut scratch = vec![0u8; expected];
    let mut col_sums = vec![[0u32; 4]; width];
    let buf = &mut rgba[..expected];
    for r in radii {
        if r == 0 {
            continue;
        }
        blur_rgba_horizontal(buf, &mut scratch, width, height, r);
        blur_rgba_vertical(&scratch, buf, &mut col_sums, width, height, r);
    }
}

fn blur_rgba_horizontal(src: &[u8], dst: &mut [u8], width: usize, height: usize, radius: usize) {
    let init_right = radius.min(width - 1);
    for y in 0..height {
        let row = y * width;
        let mut sum = [0u32; 4];
        for x in 0..=init_right {
            let i = (row + x) * 4;
            sum[0] += u32::from(src[i]);
            sum[1] += u32::from(src[i + 1]);
            sum[2] += u32::from(src[i + 2]);
            sum[3] += u32::from(src[i + 3]);
        }
        let mut left = 0usize;
        let mut right = init_right;
        let mut count = (right - left + 1) as u32;
        for x in 0..width {
            let out = (row + x) * 4;
            let half = count / 2;
            dst[out] = ((sum[0] + half) / count) as u8;
            dst[out + 1] = ((sum[1] + half) / count) as u8;
            dst[out + 2] = ((sum[2] + half) / count) as u8;
            dst[out + 3] = ((sum[3] + half) / count) as u8;

            let next_x = x + 1;
            if next_x >= width {
                break;
            }
            let next_left = next_x.saturating_sub(radius);
            if next_left > left {
                let rem = (row + left) * 4;
                sum[0] -= u32::from(src[rem]);
                sum[1] -= u32::from(src[rem + 1]);
                sum[2] -= u32::from(src[rem + 2]);
                sum[3] -= u32::from(src[rem + 3]);
                left = next_left;
                count -= 1;
            }
            let next_right = (next_x + radius).min(width - 1);
            if next_right > right {
                right = next_right;
                let add = (row + right) * 4;
                sum[0] += u32::from(src[add]);
                sum[1] += u32::from(src[add + 1]);
                sum[2] += u32::from(src[add + 2]);
                sum[3] += u32::from(src[add + 3]);
                count += 1;
            }
        }
    }
}

fn blur_rgba_vertical(
    src: &[u8],
    dst: &mut [u8],
    col_sums: &mut [[u32; 4]],
    width: usize,
    height: usize,
    radius: usize,
) {
    col_sums.fill([0u32; 4]);
    let init_bottom = radius.min(height - 1);
    for y in 0..=init_bottom {
        let row = y * width;
        for (x, acc) in col_sums.iter_mut().enumerate().take(width) {
            let i = (row + x) * 4;
            acc[0] += u32::from(src[i]);
            acc[1] += u32::from(src[i + 1]);
            acc[2] += u32::from(src[i + 2]);
            acc[3] += u32::from(src[i + 3]);
        }
    }
    let mut top = 0usize;
    let mut bottom = init_bottom;
    let mut count = (bottom - top + 1) as u32;
    for y in 0..height {
        let row = y * width;
        let half = count / 2;
        for (x, acc) in col_sums.iter().enumerate().take(width) {
            let out = (row + x) * 4;
            dst[out] = ((acc[0] + half) / count) as u8;
            dst[out + 1] = ((acc[1] + half) / count) as u8;
            dst[out + 2] = ((acc[2] + half) / count) as u8;
            dst[out + 3] = ((acc[3] + half) / count) as u8;
        }
        let next_y = y + 1;
        if next_y >= height {
            break;
        }
        let next_top = next_y.saturating_sub(radius);
        if next_top > top {
            let rem_row = top * width;
            for (x, acc) in col_sums.iter_mut().enumerate().take(width) {
                let i = (rem_row + x) * 4;
                acc[0] -= u32::from(src[i]);
                acc[1] -= u32::from(src[i + 1]);
                acc[2] -= u32::from(src[i + 2]);
                acc[3] -= u32::from(src[i + 3]);
            }
            top = next_top;
            count -= 1;
        }
        let next_bottom = (next_y + radius).min(height - 1);
        if next_bottom > bottom {
            bottom = next_bottom;
            let add_row = bottom * width;
            for (x, acc) in col_sums.iter_mut().enumerate().take(width) {
                let i = (add_row + x) * 4;
                acc[0] += u32::from(src[i]);
                acc[1] += u32::from(src[i + 1]);
                acc[2] += u32::from(src[i + 2]);
                acc[3] += u32::from(src[i + 3]);
            }
            count += 1;
        }
    }
}

/// 复用工作缓冲区的单通道 f32 3 遍平滑模糊（供美化柔和阴影共用，零逐行/逐列堆分配）。
pub(crate) fn blur_f32_3pass(data: &mut [f32], width: usize, height: usize, radii: [usize; 3]) {
    if width == 0 || height == 0 || data.len() < width * height {
        return;
    }
    if radii.iter().all(|&r| r == 0) {
        return;
    }
    let len = width * height;
    let buf = &mut data[..len];
    let mut scratch = vec![0f32; len];
    let mut prefix = vec![0f64; width.max(height) + 1];
    for radius in radii {
        if radius == 0 {
            continue;
        }
        blur_f32_horizontal(buf, &mut scratch, &mut prefix[..width + 1], width, height, radius);
        blur_f32_vertical(&scratch, buf, &mut prefix[..height + 1], width, height, radius);
    }
}

fn blur_f32_horizontal(
    src: &[f32],
    dst: &mut [f32],
    prefix: &mut [f64],
    width: usize,
    height: usize,
    radius: usize,
) {
    for y in 0..height {
        let row = y * width;
        prefix[0] = 0.0;
        for x in 0..width {
            prefix[x + 1] = prefix[x] + f64::from(src[row + x]);
        }
        for x in 0..width {
            let left = x.saturating_sub(radius);
            let right = (x + radius).min(width - 1);
            let count = (right - left + 1) as f64;
            dst[row + x] = ((prefix[right + 1] - prefix[left]) / count).max(0.0) as f32;
        }
    }
}

fn blur_f32_vertical(
    src: &[f32],
    dst: &mut [f32],
    prefix: &mut [f64],
    width: usize,
    height: usize,
    radius: usize,
) {
    for x in 0..width {
        prefix[0] = 0.0;
        for y in 0..height {
            prefix[y + 1] = prefix[y] + f64::from(src[y * width + x]);
        }
        for y in 0..height {
            let top = y.saturating_sub(radius);
            let bottom = (y + radius).min(height - 1);
            let count = (bottom - top + 1) as f64;
            dst[y * width + x] = ((prefix[bottom + 1] - prefix[top]) / count).max(0.0) as f32;
        }
    }
}

/// 对 RGBA 缓冲的指定区域做 3 遍平滑近似高斯模糊，区域外保持原样。
/// 与马赛克一致：区域先按帧边界裁剪；小于 2px 或 sigma 非正/非有限时
/// 不处理，保证极小选区或空图不产生无效标注。
#[allow(clippy::too_many_arguments)]
pub fn gaussian(
    rgba: &mut [u8],
    width: u32,
    height: u32,
    x: u32,
    y: u32,
    region_width: u32,
    region_height: u32,
    sigma: f64,
) {
    if width == 0 || height == 0 || region_width == 0 || region_height == 0 {
        return;
    }
    if !sigma.is_finite() || sigma <= 0.0 {
        return;
    }
    let expected = width as usize * height as usize * 4;
    if rgba.len() < expected {
        return;
    }
    let x1 = x.saturating_add(region_width).min(width);
    let y1 = y.saturating_add(region_height).min(height);
    if x >= x1 || y >= y1 {
        return;
    }
    let region_width = x1 - x;
    let region_height = y1 - y;
    // 2px 以下区域模糊后与原始像素无异，直接跳过避免无效处理。
    if region_width < 2 || region_height < 2 {
        return;
    }
    let row_bytes = region_width as usize * 4;
    let mut region = Vec::with_capacity(row_bytes * region_height as usize);
    for py in y..y1 {
        let start = ((py * width + x) * 4) as usize;
        region.extend_from_slice(&rgba[start..start + row_bytes]);
    }
    let sigma = sigma.clamp(super::MIN_BLUR_SIGMA, super::MAX_BLUR_SIGMA) as f32;
    let pixels = region_width as usize * region_height as usize;
    if pixels <= MAX_BLUR_PIXELS {
        blur_rgba_buffer(&mut region, region_width as usize, region_height as usize, sigma);
        for (row, py) in (y..y1).enumerate() {
            let source = &region[row * row_bytes..(row + 1) * row_bytes];
            let start = ((py * width + x) * 4) as usize;
            rgba[start..start + row_bytes].copy_from_slice(source);
        }
        return;
    }
    let Some(img) =
        ImageBuffer::<Rgba<u8>, Vec<u8>>::from_raw(region_width, region_height, region)
    else {
        return;
    };
    let factor = ((pixels as f64 / MAX_BLUR_PIXELS as f64).sqrt()).ceil() as u32;
    let small_width = (region_width / factor).max(2);
    let small_height = (region_height / factor).max(2);
    let small = imageops::resize(
        &img,
        small_width,
        small_height,
        imageops::FilterType::Triangle,
    );
    let mut small_raw = small.into_raw();
    let small_sigma = (sigma / factor as f32).max(0.5);
    blur_rgba_buffer(
        &mut small_raw,
        small_width as usize,
        small_height as usize,
        small_sigma,
    );
    let Some(blurred_small) =
        ImageBuffer::<Rgba<u8>, Vec<u8>>::from_raw(small_width, small_height, small_raw)
    else {
        return;
    };
    let blurred = imageops::resize(
        &blurred_small,
        region_width,
        region_height,
        imageops::FilterType::Triangle,
    );
    for (row, py) in (y..y1).enumerate() {
        let source = &blurred.as_raw()[row * row_bytes..(row + 1) * row_bytes];
        let start = ((py * width + x) * 4) as usize;
        rgba[start..start + row_bytes].copy_from_slice(source);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn checker(width: u32, height: u32) -> Vec<u8> {
        let mut rgba = vec![0u8; (width * height * 4) as usize];
        for y in 0..height {
            for x in 0..width {
                let i = ((y * width + x) * 4) as usize;
                let value = if (x + y) % 2 == 0 { 255 } else { 0 };
                rgba[i..i + 4].copy_from_slice(&[value, value, value, 255]);
            }
        }
        rgba
    }

    fn luma(rgba: &[u8], width: u32, x: u32, y: u32) -> u8 {
        rgba[((y * width + x) * 4) as usize]
    }

    #[test]
    fn uniform_region_is_unchanged_by_blur() {
        let mut rgba = vec![128u8; 8 * 8 * 4];
        gaussian(&mut rgba, 8, 8, 0, 0, 8, 8, 3.0);
        for px in rgba.chunks_exact(4) {
            for channel in px {
                assert!(
                    (i32::from(*channel) - 128).abs() <= 1,
                    "uniform channel drifted to {channel}"
                );
            }
        }
    }

    #[test]
    fn blur_removes_sharp_checker_contrast_inside_region_only() {
        let width = 16u32;
        let height = 16u32;
        let mut rgba = checker(width, height);
        gaussian(&mut rgba, width, height, 4, 4, 8, 8, 2.0);
        assert_eq!(luma(&rgba, width, 0, 0), 255);
        assert_eq!(luma(&rgba, width, 1, 0), 0);
        assert_eq!(luma(&rgba, width, 15, 15), 255);
        let mut max_delta = 0i32;
        for y in 5..11u32 {
            for x in 5..11u32 {
                let delta =
                    i32::from(luma(&rgba, width, x, y)) - i32::from(luma(&rgba, width, x + 1, y));
                max_delta = max_delta.max(delta.abs());
            }
        }
        assert!(
            max_delta < 60,
            "blurred neighbors should lose the 255 contrast, got {max_delta}"
        );
    }

    #[test]
    fn tiny_or_invalid_regions_are_noops() {
        let mut rgba = checker(8, 8);
        let before = rgba.clone();
        gaussian(&mut rgba, 8, 8, 0, 0, 1, 1, 3.0);
        assert_eq!(rgba, before);
        gaussian(&mut rgba, 8, 8, 0, 0, 8, 8, 0.0);
        assert_eq!(rgba, before);
        gaussian(&mut rgba, 8, 8, 0, 0, 8, 8, f64::NAN);
        assert_eq!(rgba, before);
        gaussian(&mut rgba, 8, 8, 4, 4, 100, 100, 2.0);
        assert_eq!(luma(&rgba, 8, 0, 0), 255);
    }

    #[test]
    fn empty_buffer_is_ignored() {
        let mut rgba: Vec<u8> = Vec::new();
        gaussian(&mut rgba, 4, 4, 0, 0, 4, 4, 2.0);
        assert!(rgba.is_empty());
    }

    #[test]
    fn large_region_blur_uses_bounded_path_and_removes_contrast() {
        let width = 1500u32;
        let height = 400u32;
        assert!(width as usize * height as usize > MAX_BLUR_PIXELS);
        let mut rgba = checker(width, height);
        gaussian(&mut rgba, width, height, 0, 0, width, height, 12.0);
        assert!(
            luma(&rgba, width, 0, 0) < 200,
            "corner checker pixel should be averaged away"
        );
        let mut max_delta = 0i32;
        for y in [10u32, 100, 200, 390] {
            for x in 10..width - 11 {
                let delta =
                    i32::from(luma(&rgba, width, x, y)) - i32::from(luma(&rgba, width, x + 1, y));
                max_delta = max_delta.max(delta.abs());
            }
        }
        assert!(
            max_delta < 40,
            "bounded blur should smooth the checker, got {max_delta}"
        );
    }

    #[test]
    fn three_pass_f32_blur_produces_smooth_monotonic_falloff() {
        let size = 32usize;
        let mut mask = vec![0f32; size * size];
        for y in 12..20 {
            for x in 12..20 {
                mask[y * size + x] = 1.0;
            }
        }
        blur_f32_3pass(&mut mask, size, size, [2, 2, 2]);
        let center = mask[16 * size + 16];
        let mid = mask[16 * size + 20];
        let far = mask[16 * size + 24];
        let corner = mask[0];
        assert!(center > mid && mid > far && far > corner);
        assert!(corner >= 0.0);
    }
}
