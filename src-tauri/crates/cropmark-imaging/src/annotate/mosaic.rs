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
