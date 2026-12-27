use serde::Serialize;

#[derive(Debug, Clone, PartialEq)]
pub struct MonitorGeom {
    pub id: String,
    pub logical_x: i32,
    pub logical_y: i32,
    pub logical_width: u32,
    pub logical_height: u32,
    pub physical_x: i32,
    pub physical_y: i32,
    pub physical_width: u32,
    pub physical_height: u32,
    pub scale: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LogicalRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PhysicalRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl MonitorGeom {
    pub fn from_logical(
        id: impl Into<String>,
        logical_x: i32,
        logical_y: i32,
        logical_width: u32,
        logical_height: u32,
        scale: f64,
    ) -> Self {
        let scale = if scale.is_finite() && scale > 0.0 {
            scale
        } else {
            1.0
        };
        Self {
            id: id.into(),
            logical_x,
            logical_y,
            logical_width,
            logical_height,
            physical_x: scale_i32(logical_x, scale),
            physical_y: scale_i32(logical_y, scale),
            physical_width: scale_u32(logical_width, scale),
            physical_height: scale_u32(logical_height, scale),
            scale,
        }
    }

    pub fn from_physical(
        id: impl Into<String>,
        physical_x: i32,
        physical_y: i32,
        physical_width: u32,
        physical_height: u32,
        scale: f64,
    ) -> Self {
        let scale = if scale.is_finite() && scale > 0.0 {
            scale
        } else {
            1.0
        };
        Self {
            id: id.into(),
            logical_x: unscale_i32(physical_x, scale),
            logical_y: unscale_i32(physical_y, scale),
            logical_width: unscale_u32(physical_width, scale),
            logical_height: unscale_u32(physical_height, scale),
            physical_x,
            physical_y,
            physical_width,
            physical_height,
            scale,
        }
    }

    pub fn contains_physical(&self, x: i32, y: i32) -> bool {
        x >= self.physical_x
            && y >= self.physical_y
            && x < self.physical_x + self.physical_width as i32
            && y < self.physical_y + self.physical_height as i32
    }

    pub fn contains_logical(&self, x: i32, y: i32) -> bool {
        x >= self.logical_x
            && y >= self.logical_y
            && x < self.logical_x + self.logical_width as i32
            && y < self.logical_y + self.logical_height as i32
    }

    /// 顶原点全局逻辑坐标下的显示器矩形（macOS 为 CoreGraphics 顶原点逻辑点空间）。
    pub fn top_origin_logical_rect(&self) -> LogicalRect {
        let scale = if self.scale.is_finite() && self.scale > 0.0 {
            self.scale
        } else {
            1.0
        };
        LogicalRect {
            x: (f64::from(self.physical_x) / scale).round(),
            y: (f64::from(self.physical_y) / scale).round(),
            width: f64::from(self.logical_width),
            height: f64::from(self.logical_height),
        }
    }
}

/// AppKit 底原点全局点 → CoreGraphics 顶原点全局点（以主屏逻辑高度翻转 Y）。
pub fn appkit_point_to_cg(x: f64, y: f64, primary_height: f64) -> (f64, f64) {
    (x, primary_height - y)
}

/// AppKit 底原点逻辑矩形 → CoreGraphics 顶原点逻辑矩形。
pub fn appkit_rect_to_cg(rect: LogicalRect, primary_height: f64) -> LogicalRect {
    LogicalRect {
        x: rect.x,
        y: primary_height - (rect.y + rect.height),
        width: rect.width,
        height: rect.height,
    }
}

/// CoreGraphics 顶原点逻辑矩形 → AppKit 底原点逻辑矩形。
pub fn cg_rect_to_appkit(rect: LogicalRect, primary_height: f64) -> LogicalRect {
    LogicalRect {
        x: rect.x,
        y: primary_height - (rect.y + rect.height),
        width: rect.width,
        height: rect.height,
    }
}

/// 将顶原点全局逻辑空间中的窗口矩形投影并裁剪到目标显示器的冻结帧物理像素内。
pub fn project_logical_rect_to_frame(
    window: LogicalRect,
    monitor_logical: LogicalRect,
    frame_width: u32,
    frame_height: u32,
) -> Option<PhysicalRect> {
    if !window.x.is_finite()
        || !window.y.is_finite()
        || !window.width.is_finite()
        || !window.height.is_finite()
        || window.width <= 0.0
        || window.height <= 0.0
        || !monitor_logical.x.is_finite()
        || !monitor_logical.y.is_finite()
        || !monitor_logical.width.is_finite()
        || !monitor_logical.height.is_finite()
        || monitor_logical.width <= 0.0
        || monitor_logical.height <= 0.0
        || frame_width == 0
        || frame_height == 0
    {
        return None;
    }
    let rel_left = (window.x - monitor_logical.x).max(0.0);
    let rel_top = (window.y - monitor_logical.y).max(0.0);
    let rel_right = (window.x + window.width - monitor_logical.x).min(monitor_logical.width);
    let rel_bottom = (window.y + window.height - monitor_logical.y).min(monitor_logical.height);
    if rel_right - rel_left <= 0.0 || rel_bottom - rel_top <= 0.0 {
        return None;
    }
    let scale_x = f64::from(frame_width) / monitor_logical.width;
    let scale_y = f64::from(frame_height) / monitor_logical.height;
    let px_left = (rel_left * scale_x).round().clamp(0.0, f64::from(frame_width)) as u32;
    let px_top = (rel_top * scale_y).round().clamp(0.0, f64::from(frame_height)) as u32;
    let px_right = (rel_right * scale_x).round().clamp(0.0, f64::from(frame_width)) as u32;
    let px_bottom = (rel_bottom * scale_y).round().clamp(0.0, f64::from(frame_height)) as u32;
    if px_right <= px_left || px_bottom <= px_top {
        return None;
    }
    Some(PhysicalRect {
        x: px_left,
        y: px_top,
        width: px_right - px_left,
        height: px_bottom - px_top,
    })
}

pub fn monitor_at_physical(monitors: &[MonitorGeom], x: i32, y: i32) -> Option<&MonitorGeom> {
    monitors
        .iter()
        .find(|monitor| monitor.contains_physical(x, y))
}

pub fn normalize_logical_rect(x0: f64, y0: f64, x1: f64, y1: f64) -> LogicalRect {
    let x = x0.min(x1);
    let y = y0.min(y1);
    LogicalRect {
        x,
        y,
        width: (x0.max(x1) - x).max(0.0),
        height: (y0.max(y1) - y).max(0.0),
    }
}

/// AppKit 全局坐标(主屏左下原点,Y 向上,逻辑点)→ 引擎物理像素(窗口内容区左上原点,Y 向下).
pub fn appkit_global_to_physical(
    screen_x: f64,
    screen_y: f64,
    frame_x: f64,
    frame_y: f64,
    frame_height: f64,
    scale: f64,
) -> (i32, i32) {
    let scale = if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    };
    let x = ((screen_x - frame_x) * scale).round() as i32;
    let y = ((frame_y + frame_height - screen_y) * scale).round() as i32;
    (x, y)
}

/// 视图 backing 像素(左下原点)→ 引擎像素(左上原点)。
pub fn backing_to_engine(
    backing_x: f64,
    backing_y_from_bottom: f64,
    backing_width: f64,
    backing_height: f64,
    engine_width: f64,
    engine_height: f64,
) -> (i32, i32) {
    let bw = if backing_width.is_finite() && backing_width > 0.0 {
        backing_width
    } else {
        1.0
    };
    let bh = if backing_height.is_finite() && backing_height > 0.0 {
        backing_height
    } else {
        1.0
    };
    let ew = if engine_width.is_finite() && engine_width > 0.0 {
        engine_width
    } else {
        1.0
    };
    let eh = if engine_height.is_finite() && engine_height > 0.0 {
        engine_height
    } else {
        1.0
    };
    let x = (backing_x / bw * ew).round() as i32;
    let y = ((bh - backing_y_from_bottom) / bh * eh).round() as i32;
    (x, y)
}

pub fn crop_from_logical(
    scale: f64,
    rect: LogicalRect,
    frame_w: u32,
    frame_h: u32,
) -> PhysicalRect {
    let scale = if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    };
    let x = (rect.x * scale).round().max(0.0) as u32;
    let y = (rect.y * scale).round().max(0.0) as u32;
    let width = (rect.width * scale).round().max(0.0) as u32;
    let height = (rect.height * scale).round().max(0.0) as u32;
    PhysicalRect {
        x: x.min(frame_w),
        y: y.min(frame_h),
        width: width.min(frame_w.saturating_sub(x)),
        height: height.min(frame_h.saturating_sub(y)),
    }
}

fn scale_i32(value: i32, scale: f64) -> i32 {
    (value as f64 * scale).round() as i32
}

fn scale_u32(value: u32, scale: f64) -> u32 {
    (value as f64 * scale).round() as u32
}

fn unscale_i32(value: i32, scale: f64) -> i32 {
    (value as f64 / scale).round() as i32
}

fn unscale_u32(value: u32, scale: f64) -> u32 {
    (value as f64 / scale).round() as u32
}

/// 拼接画布像素上限(约 384MB RGBA)。超出则明确失败,不分配半成品。
pub const STITCH_MAX_PIXELS: u64 = 96_000_000;

/// 多屏不对齐时的空白填充。不透明深灰,与屏幕内容可区分。
pub const STITCH_BACKGROUND: [u8; 4] = [32, 32, 36, 255];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CanvasFault {
    Empty,
    TooLarge,
}

/// 全部显示器物理矩形的包围盒。原点可以是负的(主屏左侧/上方的屏)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VirtualCanvas {
    pub origin_x: i32,
    pub origin_y: i32,
    pub width: u32,
    pub height: u32,
}

/// 托盘项与采集时重新枚举共用的稳定键:身份 + 物理几何。
pub fn monitor_key(monitor: &MonitorGeom) -> String {
    format!(
        "{}|{}|{}|{}|{}",
        monitor.id,
        monitor.physical_x,
        monitor.physical_y,
        monitor.physical_width,
        monitor.physical_height
    )
}

pub fn virtual_canvas(monitors: &[MonitorGeom]) -> Result<VirtualCanvas, CanvasFault> {
    if monitors.is_empty() {
        return Err(CanvasFault::Empty);
    }
    let mut min_x = i64::MAX;
    let mut min_y = i64::MAX;
    let mut max_x = i64::MIN;
    let mut max_y = i64::MIN;
    for monitor in monitors {
        if monitor.physical_width == 0 || monitor.physical_height == 0 {
            return Err(CanvasFault::Empty);
        }
        let x = i64::from(monitor.physical_x);
        let y = i64::from(monitor.physical_y);
        let right = x + i64::from(monitor.physical_width);
        let bottom = y + i64::from(monitor.physical_height);
        min_x = min_x.min(x);
        min_y = min_y.min(y);
        max_x = max_x.max(right);
        max_y = max_y.max(bottom);
    }
    let width = max_x - min_x;
    let height = max_y - min_y;
    if width <= 0 || height <= 0 || width > i64::from(u32::MAX) || height > i64::from(u32::MAX) {
        return Err(CanvasFault::TooLarge);
    }
    let width = width as u32;
    let height = height as u32;
    if u64::from(width) * u64::from(height) > STITCH_MAX_PIXELS {
        return Err(CanvasFault::TooLarge);
    }
    let origin_x = i32::try_from(min_x).map_err(|_| CanvasFault::TooLarge)?;
    let origin_y = i32::try_from(min_y).map_err(|_| CanvasFault::TooLarge)?;
    Ok(VirtualCanvas {
        origin_x,
        origin_y,
        width,
        height,
    })
}

pub fn monitor_dest(canvas: &VirtualCanvas, monitor: &MonitorGeom) -> (i32, i32) {
    (
        monitor.physical_x.saturating_sub(canvas.origin_x),
        monitor.physical_y.saturating_sub(canvas.origin_y),
    )
}

pub struct RgbaView<'a> {
    pub width: u32,
    pub height: u32,
    pub rgba: &'a [u8],
}

/// 按物理原点把各屏贴进包围盒。尺寸不符或越界返回 None,不写出半张图。
pub fn stitch_views(
    canvas: &VirtualCanvas,
    layers: &[(i32, i32, RgbaView<'_>)],
    background: [u8; 4],
) -> Option<Vec<u8>> {
    let pixels = (canvas.width as usize).checked_mul(canvas.height as usize)?;
    let bytes = pixels.checked_mul(4)?;
    let mut rgba = vec![0u8; bytes];
    for pixel in rgba.chunks_exact_mut(4) {
        pixel.copy_from_slice(&background);
    }
    for (dest_x, dest_y, view) in layers {
        blit_opaque(
            canvas.width,
            canvas.height,
            &mut rgba,
            *dest_x,
            *dest_y,
            view,
        )?;
    }
    Some(rgba)
}

fn blit_opaque(
    dst_w: u32,
    dst_h: u32,
    dst: &mut [u8],
    dest_x: i32,
    dest_y: i32,
    src: &RgbaView<'_>,
) -> Option<()> {
    let expected = (src.width as usize)
        .checked_mul(src.height as usize)?
        .checked_mul(4)?;
    if src.rgba.len() != expected || src.width == 0 || src.height == 0 {
        return None;
    }
    if dest_x < 0 || dest_y < 0 {
        return None;
    }
    let dest_x = dest_x as u32;
    let dest_y = dest_y as u32;
    if dest_x.checked_add(src.width)? > dst_w || dest_y.checked_add(src.height)? > dst_h {
        return None;
    }
    for row in 0..src.height as usize {
        let src_off = row * src.width as usize * 4;
        let dst_off = ((dest_y as usize + row) * dst_w as usize + dest_x as usize) * 4;
        let len = src.width as usize * 4;
        dst[dst_off..dst_off + len].copy_from_slice(&src.rgba[src_off..src_off + len]);
    }
    Some(())
}

/// 指针热点是否落在帧的屏幕矩形内(含左上,不含右下)。
pub fn cursor_anchor_inside(
    frame_x: i32,
    frame_y: i32,
    frame_w: u32,
    frame_h: u32,
    hot_x: i32,
    hot_y: i32,
) -> bool {
    let Some(right) = frame_x.checked_add(i32::try_from(frame_w).unwrap_or(i32::MAX)) else {
        return false;
    };
    let Some(bottom) = frame_y.checked_add(i32::try_from(frame_h).unwrap_or(i32::MAX)) else {
        return false;
    };
    hot_x >= frame_x && hot_y >= frame_y && hot_x < right && hot_y < bottom
}

/// 预乘 ARGB(0xAARRGGBB)光标。热点在帧外时不改像素并返回 false。
pub struct CursorBlit<'a> {
    pub hot_x: i32,
    pub hot_y: i32,
    pub sprite_x: i32,
    pub sprite_y: i32,
    pub width: u32,
    pub height: u32,
    pub argb: &'a [u32],
}

/// 把光标贴到帧上。精灵可部分伸出帧外,只画相交部分。
pub fn composite_premul_cursor(
    frame_w: u32,
    frame_h: u32,
    frame: &mut [u8],
    frame_x: i32,
    frame_y: i32,
    cursor: CursorBlit<'_>,
) -> bool {
    if !cursor_anchor_inside(
        frame_x,
        frame_y,
        frame_w,
        frame_h,
        cursor.hot_x,
        cursor.hot_y,
    ) {
        return false;
    }
    let sprite_w = cursor.width;
    let sprite_h = cursor.height;
    let expected = (sprite_w as usize).saturating_mul(sprite_h as usize);
    if sprite_w == 0 || sprite_h == 0 || cursor.argb.len() != expected {
        return false;
    }
    let frame_bytes = (frame_w as usize).saturating_mul(frame_h as usize) * 4;
    if frame.len() != frame_bytes {
        return false;
    }
    let dest_x = cursor.sprite_x - frame_x;
    let dest_y = cursor.sprite_y - frame_y;
    for row in 0..sprite_h as i32 {
        let dy = dest_y + row;
        if dy < 0 || dy >= frame_h as i32 {
            continue;
        }
        for col in 0..sprite_w as i32 {
            let dx = dest_x + col;
            if dx < 0 || dx >= frame_w as i32 {
                continue;
            }
            let pixel = cursor.argb[row as usize * sprite_w as usize + col as usize];
            let alpha = (pixel >> 24) as u8;
            if alpha == 0 {
                continue;
            }
            let offset = (dy as usize * frame_w as usize + dx as usize) * 4;
            let dst = &mut frame[offset..offset + 4];
            if alpha == 255 {
                dst[0] = (pixel >> 16) as u8;
                dst[1] = (pixel >> 8) as u8;
                dst[2] = pixel as u8;
                dst[3] = 255;
                continue;
            }
            let inv = 255 - u32::from(alpha);
            let blend = |src: u8, dst: u8| -> u8 {
                ((u32::from(src) + u32::from(dst) * inv / 255).min(255)) as u8
            };
            dst[0] = blend((pixel >> 16) as u8, dst[0]);
            dst[1] = blend((pixel >> 8) as u8, dst[1]);
            dst[2] = blend(pixel as u8, dst[2]);
            dst[3] = 255;
        }
    }
    true
}

/// SCK/NSScreen 点坐标矩形,用于和逻辑矩形对齐。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DisplayFrame {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

/// 主屏逻辑高度(点)。
pub fn primary_points_height(monitors: &[MonitorGeom]) -> i32 {
    if let Some(primary) = monitors
        .iter()
        .find(|monitor| monitor.logical_x == 0 && monitor.logical_y == 0)
    {
        return primary.logical_height as i32;
    }
    monitors
        .iter()
        .map(|monitor| {
            monitor
                .logical_y
                .saturating_add(monitor.logical_height as i32)
        })
        .max()
        .unwrap_or(0)
}

/// 把目标显示器配到一份 SCK 帧列表。
pub fn match_sck_display(
    target: &MonitorGeom,
    displays: &[DisplayFrame],
    primary_points_height: i32,
) -> Option<usize> {
    let logical = DisplayFrame {
        x: target.logical_x,
        y: target.logical_y,
        width: target.logical_width,
        height: target.logical_height,
    };
    if let Some(index) = exact_display(displays, logical) {
        return Some(index);
    }
    let flipped_y = primary_points_height
        .saturating_sub(target.logical_y)
        .saturating_sub(target.logical_height as i32);
    let flipped = DisplayFrame {
        x: target.logical_x,
        y: flipped_y,
        width: target.logical_width,
        height: target.logical_height,
    };
    if let Some(index) = exact_display(displays, flipped) {
        return Some(index);
    }
    let same_size: Vec<usize> = displays
        .iter()
        .enumerate()
        .filter(|(_, display)| display.width == logical.width && display.height == logical.height)
        .map(|(index, _)| index)
        .collect();
    if same_size.len() == 1 {
        Some(same_size[0])
    } else {
        None
    }
}

fn exact_display(displays: &[DisplayFrame], wanted: DisplayFrame) -> Option<usize> {
    let hits: Vec<usize> = displays
        .iter()
        .enumerate()
        .filter(|(_, display)| **display == wanted)
        .map(|(index, _)| index)
        .collect();
    if hits.len() == 1 {
        Some(hits[0])
    } else {
        None
    }
}

/// XFixes GetCursorImage 回复(连接已换成主机字节序)。供 Linux 合成与单测共用。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct XFixesCursorImage {
    pub x: i16,
    pub y: i16,
    pub width: u16,
    pub height: u16,
    pub x_hot: u16,
    pub y_hot: u16,
    pub argb: Vec<u32>,
}

pub fn parse_xfixes_cursor_image(bytes: &[u8]) -> Option<(XFixesCursorImage, &[u8])> {
    if bytes.first().copied() != Some(1) || bytes.len() < 32 {
        return None;
    }
    let length = u32::from_ne_bytes(bytes[4..8].try_into().ok()?);
    let x = i16::from_ne_bytes(bytes[8..10].try_into().ok()?);
    let y = i16::from_ne_bytes(bytes[10..12].try_into().ok()?);
    let width = u16::from_ne_bytes(bytes[12..14].try_into().ok()?);
    let height = u16::from_ne_bytes(bytes[14..16].try_into().ok()?);
    let x_hot = u16::from_ne_bytes(bytes[16..18].try_into().ok()?);
    let y_hot = u16::from_ne_bytes(bytes[18..20].try_into().ok()?);
    let pixels = usize::from(width).checked_mul(usize::from(height))?;
    let pixel_bytes = pixels.checked_mul(4)?;
    let body = bytes.get(32..32 + pixel_bytes)?;
    let mut argb = Vec::with_capacity(pixels);
    for chunk in body.chunks_exact(4) {
        argb.push(u32::from_ne_bytes(chunk.try_into().ok()?));
    }
    let consumed = 32usize.saturating_add((length as usize).saturating_mul(4));
    let rest = bytes
        .get(consumed)
        .map(|_| &bytes[consumed..])
        .unwrap_or(&[]);
    Some((
        XFixesCursorImage {
            x,
            y,
            width,
            height,
            x_hot,
            y_hot,
            argb,
        },
        rest,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn geometry_heterogeneous_dpi_projection_and_virtual_canvas() {
        let left = MonitorGeom::from_physical("left", -1920, 0, 1920, 1080, 1.0);
        let right = MonitorGeom::from_physical("right", 0, 0, 2880, 1800, 2.0);
        let monitors = [left.clone(), right.clone()];

        assert_eq!(monitor_at_physical(&monitors, -100, 100).map(|m| m.id.as_str()), Some("left"));
        assert_eq!(monitor_at_physical(&monitors, 500, 500).map(|m| m.id.as_str()), Some("right"));
        assert!(monitor_at_physical(&monitors, 3000, 500).is_none());

        let crop = crop_from_logical(1.5, normalize_logical_rect(110.0, 100.0, 10.0, 20.0), 3000, 2000);
        assert_eq!(crop, PhysicalRect { x: 15, y: 30, width: 150, height: 120 });

        let projected = project_logical_rect_to_frame(
            LogicalRect { x: -100.0, y: 50.0, width: 300.0, height: 100.0 },
            right.top_origin_logical_rect(),
            2880,
            1800,
        )
        .expect("intersects right monitor");
        assert_eq!(projected, PhysicalRect { x: 0, y: 100, width: 400, height: 200 });

        let flipped = appkit_rect_to_cg(LogicalRect { x: 10.0, y: 20.0, width: 100.0, height: 80.0 }, 900.0);
        assert_eq!(cg_rect_to_appkit(flipped, 900.0), LogicalRect { x: 10.0, y: 20.0, width: 100.0, height: 80.0 });

        let canvas = virtual_canvas(&[
            MonitorGeom::from_physical("a", -4, 0, 4, 2, 1.0),
            MonitorGeom::from_physical("b", 0, 0, 2, 3, 1.0),
        ])
        .expect("canvas");
        assert_eq!(canvas, VirtualCanvas { origin_x: -4, origin_y: 0, width: 6, height: 3 });
        let a_px = [255, 0, 0, 255].repeat(8);
        let b_px = [0, 255, 0, 255].repeat(6);
        let stitched = stitch_views(
            &canvas,
            &[
                (0, 0, RgbaView { width: 4, height: 2, rgba: &a_px }),
                (4, 0, RgbaView { width: 2, height: 3, rgba: &b_px }),
            ],
            STITCH_BACKGROUND,
        )
        .expect("stitched");
        assert_eq!(&stitched[0..4], &[255, 0, 0, 255]);
        assert_eq!(&stitched[(2 * 6) * 4..(2 * 6) * 4 + 4], &STITCH_BACKGROUND);
        assert_eq!(&stitched[(2 * 6 + 4) * 4..(2 * 6 + 4) * 4 + 4], &[0, 255, 0, 255]);
        assert_eq!(virtual_canvas(&[]), Err(CanvasFault::Empty));
    }
}
