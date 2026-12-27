#[allow(clippy::too_many_arguments)]
pub fn pixelate(
    rgba: &mut [u8],
    width: u32,
    height: u32,
    x: u32,
    y: u32,
    region_width: u32,
    region_height: u32,
    block: u32,
) {
    if width == 0 || height == 0 || region_width == 0 || region_height == 0 {
        return;
    }
    let expected = width as usize * height as usize * 4;
    if rgba.len() < expected {
        return;
    }
    let block = block.max(2);
    let x1 = x.saturating_add(region_width).min(width);
    let y1 = y.saturating_add(region_height).min(height);
    if x >= x1 || y >= y1 {
        return;
    }
    let mut by = y;
    while by < y1 {
        let bh = block.min(y1 - by);
        let mut bx = x;
        while bx < x1 {
            let bw = block.min(x1 - bx);
            let mut sum = [0u64; 3];
            let mut count = 0u64;
            for py in by..by + bh {
                for px in bx..bx + bw {
                    let i = ((py * width + px) * 4) as usize;
                    sum[0] += u64::from(rgba[i]);
                    sum[1] += u64::from(rgba[i + 1]);
                    sum[2] += u64::from(rgba[i + 2]);
                    count += 1;
                }
            }
            if count > 0 {
                let avg = [
                    sum[0].checked_div(count).unwrap_or_default() as u8,
                    sum[1].checked_div(count).unwrap_or_default() as u8,
                    sum[2].checked_div(count).unwrap_or_default() as u8,
                ];
                for py in by..by + bh {
                    for px in bx..bx + bw {
                        let i = ((py * width + px) * 4) as usize;
                        rgba[i] = avg[0];
                        rgba[i + 1] = avg[1];
                        rgba[i + 2] = avg[2];
                        rgba[i + 3] = 255;
                    }
                }
            }
            bx += block;
        }
        by += block;
    }
}

/// 沿局部覆盖掩码执行自由路径马赛克（R3）：掩码值为 0 的像素保持原样，
/// 非零像素按覆盖度与网格对齐的马赛克缓冲混合。
#[allow(clippy::too_many_arguments)]
pub fn pixelate_masked(
    rgba: &mut [u8],
    width: u32,
    height: u32,
    bx0: u32,
    by0: u32,
    mw: u32,
    mh: u32,
    mask: &[u8],
    block: u32,
) {
    if width == 0 || height == 0 || mw == 0 || mh == 0 {
        return;
    }
    let expected = width as usize * height as usize * 4;
    if rgba.len() < expected || mask.len() < mw as usize * mh as usize {
        return;
    }
    if bx0.saturating_add(mw) > width || by0.saturating_add(mh) > height {
        return;
    }
    let blk = block.max(2);
    let gx0 = (bx0 / blk) * blk;
    let gy0 = (by0 / blk) * blk;
    let gx1 = (bx0 + mw).div_ceil(blk).saturating_mul(blk).min(width);
    let gy1 = (by0 + mh).div_ceil(blk).saturating_mul(blk).min(height);
    let gw = gx1.saturating_sub(gx0);
    let gh = gy1.saturating_sub(gy0);
    if gw == 0 || gh == 0 {
        return;
    }
    let row_bytes = gw as usize * 4;
    let mut temp = Vec::with_capacity(row_bytes * gh as usize);
    for py in gy0..gy1 {
        let start = ((py * width + gx0) * 4) as usize;
        temp.extend_from_slice(&rgba[start..start + row_bytes]);
    }
    pixelate(&mut temp, gw, gh, 0, 0, gw, gh, blk);
    let ox = (bx0 - gx0) as usize;
    let oy = (by0 - gy0) as usize;
    for my in 0..mh as usize {
        for mx in 0..mw as usize {
            let cover = mask[my * mw as usize + mx];
            if cover == 0 {
                continue;
            }
            let si = ((oy + my) * gw as usize + (ox + mx)) * 4;
            let di = ((by0 as usize + my) * width as usize + (bx0 as usize + mx)) * 4;
            if cover == 255 {
                rgba[di..di + 4].copy_from_slice(&temp[si..si + 4]);
            } else {
                let a = f32::from(cover) / 255.0;
                for c in 0..3 {
                    let s = f32::from(temp[si + c]);
                    let d = f32::from(rgba[di + c]);
                    rgba[di + c] = (d * (1.0 - a) + s * a).round() as u8;
                }
                rgba[di + 3] = rgba[di + 3].max(temp[si + 3]);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mosaic_pixelates_region_and_isolates_outside() {
        let (w, h) = (16u32, 16u32);
        let mut rgba = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let i = ((y * w + x) * 4) as usize;
                rgba[i..i + 4].copy_from_slice(&[if (x + y) % 2 == 0 { 200 } else { 40 }, 100, 50, 255]);
            }
        }
        let before = rgba.clone();
        pixelate(&mut rgba, w, h, 4, 4, 8, 8, 4);
        assert_eq!(&rgba[0..4], &before[0..4]);
        let p0 = ((4 * w + 4) * 4) as usize;
        let p1 = ((4 * w + 5) * 4) as usize;
        assert_eq!(&rgba[p0..p0 + 4], &rgba[p1..p1 + 4]);
        assert!((rgba[p0] as i32 - 120).abs() <= 2);
    }
}
