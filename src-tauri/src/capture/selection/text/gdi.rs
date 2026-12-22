//! Windows 选区界面使用系统字体的像素对齐。以负 lfHeight 指定 em 高度，
//! 将子像素覆盖度合并为灰度，避免在不同底色和屏幕排列上产生彩边。
//! 标注本身仍与导出共用 ab_glyph。

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::c_void;

use windows::core::w;
use windows::Win32::Foundation::{COLORREF, SIZE};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, CreateFontW, DeleteDC, DeleteObject, GdiFlush,
    GetTextExtentPoint32W, GetTextMetricsW, SelectObject, SetBkMode, SetTextColor, TextOutW,
    BITMAPINFO, BITMAPINFOHEADER, BI_RGB, CLEARTYPE_NATURAL_QUALITY, CLIP_DEFAULT_PRECIS,
    DEFAULT_CHARSET, DIB_RGB_COLORS, FONT_QUALITY, FW_NORMAL, HBITMAP, HDC, HFONT, HGDIOBJ,
    OUT_TT_PRECIS, TEXTMETRICW, TRANSPARENT,
};

/// 抗锯齿边缘可能越出字符单元，四周各留出这么多像素。
const PAD: i32 = 2;
/// 单次文字位图的边长上限，防止异常长串申请巨大 DIB。
const MAX_EDGE: i32 = 4096;

/// 一段已光栅化的文字：单通道覆盖度，`(0, 0)` 对应字符单元左上角减去 `PAD`。
pub(super) struct Run {
    pub width: i32,
    pub height: i32,
    pub coverage: Vec<u8>,
}

struct Surface {
    bitmap: HBITMAP,
    bits: *mut u8,
    width: i32,
    height: i32,
}

struct Gdi {
    dc: HDC,
    fonts: HashMap<i32, HFONT>,
    surface: Option<Surface>,
    initial_bitmap: Option<HGDIOBJ>,
    initial_font: Option<HGDIOBJ>,
}

impl Gdi {
    fn new() -> Option<Self> {
        // SAFETY: 创建与屏幕兼容的内存 DC，失败时返回空句柄。
        let dc = unsafe { CreateCompatibleDC(None) };
        if dc.is_invalid() {
            return None;
        }
        // SAFETY: dc 有效，设置透明背景只影响本 DC。
        unsafe {
            SetBkMode(dc, TRANSPARENT);
            SetTextColor(dc, COLORREF(0x00FF_FFFF));
        }
        Some(Self {
            dc,
            fonts: HashMap::new(),
            surface: None,
            initial_bitmap: None,
            initial_font: None,
        })
    }

    /// 选入指定像素高度的字体；同一高度复用。
    fn select_font(&mut self, height: i32) -> bool {
        let font = match self.fonts.get(&height) {
            Some(font) => *font,
            None => {
                // SAFETY: 参数均为常量或有效像素高度。字体族缺失时 GDI 自动映射。
                let font = unsafe {
                    CreateFontW(
                        -height,
                        0,
                        0,
                        0,
                        FW_NORMAL.0 as i32,
                        0,
                        0,
                        0,
                        DEFAULT_CHARSET,
                        OUT_TT_PRECIS,
                        CLIP_DEFAULT_PRECIS,
                        FONT_QUALITY(CLEARTYPE_NATURAL_QUALITY as u8),
                        0,
                        w!("Microsoft YaHei UI"),
                    )
                };
                if font.is_invalid() {
                    return false;
                }
                self.fonts.insert(height, font);
                font
            }
        };
        // SAFETY: dc 与 font 都有效。
        let previous = unsafe { SelectObject(self.dc, font.into()) };
        if self.initial_font.is_none() {
            self.initial_font = Some(previous);
        }
        true
    }

    /// 保证内存位图至少有 `width × height`，按需扩容。
    fn ensure_surface(&mut self, width: i32, height: i32) -> bool {
        if let Some(surface) = &self.surface {
            if surface.width >= width && surface.height >= height {
                return true;
            }
        }
        let (old_w, old_h) = self
            .surface
            .as_ref()
            .map(|surface| (surface.width, surface.height))
            .unwrap_or((0, 0));
        let new_w = width.max(old_w).max(64);
        let new_h = height.max(old_h).max(32);
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: new_w,
                biHeight: -new_h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut c_void = std::ptr::null_mut();
        // SAFETY: info 描述 32bpp 自顶向下 DIB；bits 由 GDI 填写。
        let Ok(bitmap) =
            (unsafe { CreateDIBSection(Some(self.dc), &info, DIB_RGB_COLORS, &mut bits, None, 0) })
        else {
            return false;
        };
        if bits.is_null() {
            // SAFETY: bitmap 是刚创建、尚未选入的对象。
            unsafe {
                let _ = DeleteObject(bitmap.into());
            }
            return false;
        }
        // SAFETY: dc 与 bitmap 有效。旧位图在选出后才释放。
        let previous = unsafe { SelectObject(self.dc, bitmap.into()) };
        if self.initial_bitmap.is_none() {
            self.initial_bitmap = Some(previous);
        }
        if let Some(old) = self.surface.take() {
            // SAFETY: 旧位图已被新位图替换出 DC。
            unsafe {
                let _ = DeleteObject(old.bitmap.into());
            }
        }
        self.surface = Some(Surface {
            bitmap,
            bits: bits.cast::<u8>(),
            width: new_w,
            height: new_h,
        });
        true
    }

    fn extent(&self, wide: &[u16]) -> Option<SIZE> {
        if wide.is_empty() {
            return Some(SIZE { cx: 0, cy: 0 });
        }
        let mut size = SIZE::default();
        // SAFETY: dc 有效，字体已选入。
        unsafe { GetTextExtentPoint32W(self.dc, wide, &mut size) }
            .as_bool()
            .then_some(size)
    }

    fn cell_height(&self) -> Option<i32> {
        let mut metrics = TEXTMETRICW::default();
        // SAFETY: dc 有效，字体已选入。
        unsafe { GetTextMetricsW(self.dc, &mut metrics) }
            .as_bool()
            .then_some(metrics.tmHeight)
    }

    fn render(&mut self, wide: &[u16]) -> Option<Run> {
        let extent = self.extent(wide)?;
        self.render_with_extent(wide, extent)
    }

    fn render_with_extent(&mut self, wide: &[u16], extent: SIZE) -> Option<Run> {
        let cell = self.cell_height()?.max(extent.cy);
        let measured = extent.cx.checked_add(PAD * 2)?;
        let height = cell.checked_add(PAD * 2)?;
        if !(1..=MAX_EDGE).contains(&measured) || !(1..=MAX_EDGE).contains(&height) {
            return None;
        }
        // GetTextExtentPoint32W 给出排版宽度，ClearType 自然字距绘制时的像素边界
        // 可能更宽。给每个 UTF-16 单元留 1px 的累积舍入余量，仅扩大栅格，不改排版。
        // 清零和读回必须覆盖同一范围，避免复用较宽的 DIB 时混入上一次的字形。
        let extra = wide.len().min((MAX_EDGE - measured) as usize) as i32;
        let width = measured + extra;
        if !self.ensure_surface(width, height) {
            return None;
        }
        let surface = self.surface.as_ref()?;
        let stride = surface.width as usize * 4;
        let len = stride * surface.height as usize;
        // SAFETY: DC 只在本线程使用，先完成 GDI 批次再直接访问 32bpp DIB。
        if !unsafe { GdiFlush() }.as_bool() {
            return None;
        }
        // SAFETY: bits 指向仍选入 DC 的 DIB，len 为整张位图的字节数。
        let pixels = unsafe { std::slice::from_raw_parts_mut(surface.bits, len) };
        for row in pixels.chunks_exact_mut(stride).take(height as usize) {
            row[..width as usize * 4].fill(0);
        }
        // SAFETY: 结束对位图的可变借用后才调用 GDI，绘制完成再读取覆盖度。
        unsafe {
            if !TextOutW(self.dc, PAD, PAD, wide).as_bool() || !GdiFlush().as_bool() {
                return None;
            }
        }
        // SAFETY: 同一个 DIB 仍选入本线程的 DC，且上面的 GDI 批次已完成。
        let pixels = unsafe { std::slice::from_raw_parts(surface.bits, len) };
        let mut coverage = Vec::with_capacity((width * height) as usize);
        for row in pixels.chunks_exact(stride).take(height as usize) {
            for px in row[..width as usize * 4].chunks_exact(4) {
                // 以中心子像素为主，保留细竖线的对比度。
                let gray = u16::from(px[0]) + 2 * u16::from(px[1]) + u16::from(px[2]);
                coverage.push(((gray + 2) / 4) as u8);
            }
        }
        Some(Run {
            width,
            height,
            coverage,
        })
    }
}

impl Drop for Gdi {
    fn drop(&mut self) {
        // SAFETY: 先把初始对象选回，再释放本模块创建的 GDI 对象。
        unsafe {
            if let Some(bitmap) = self.initial_bitmap {
                SelectObject(self.dc, bitmap);
            }
            if let Some(font) = self.initial_font {
                SelectObject(self.dc, font);
            }
            if let Some(surface) = self.surface.take() {
                let _ = DeleteObject(surface.bitmap.into());
            }
            for (_, font) in self.fonts.drain() {
                let _ = DeleteObject(font.into());
            }
            let _ = DeleteDC(self.dc);
        }
    }
}

thread_local! {
    static GDI: RefCell<Option<Gdi>> = RefCell::new(Gdi::new());
}

fn px_height(size: f32) -> i32 {
    (size.round() as i32).clamp(1, MAX_EDGE / 2)
}

fn encode(text: &str) -> Vec<u16> {
    text.chars()
        .filter(|ch| *ch != '\r' && *ch != '\n')
        .collect::<String>()
        .encode_utf16()
        .collect()
}

fn with_font<T>(size: f32, f: impl FnOnce(&mut Gdi) -> Option<T>) -> Option<T> {
    GDI.with(|cell| {
        let mut gdi = cell.try_borrow_mut().ok()?;
        let gdi = gdi.as_mut()?;
        if !gdi.select_font(px_height(size)) {
            return None;
        }
        f(gdi)
    })
}

/// 单行文字宽度(物理像素)。
pub(super) fn measure_width(text: &str, size: f32) -> Option<f32> {
    let wide = encode(text);
    with_font(size, |gdi| gdi.extent(&wide).map(|extent| extent.cx as f32))
}

/// 逐字符宽度；GDI 默认不做字距调整，逐字相加等于整串宽度。
pub(super) fn char_widths(text: &str, size: f32) -> Option<Vec<(char, f32)>> {
    with_font(size, |gdi| {
        let mut out = Vec::new();
        let mut buf = [0u16; 2];
        for ch in text.chars().filter(|ch| *ch != '\r' && *ch != '\n') {
            let extent = gdi.extent(ch.encode_utf16(&mut buf))?;
            out.push((ch, extent.cx as f32));
        }
        Some(out)
    })
}

/// 光栅化单行文字。返回的覆盖度位图左上角对应字符单元左上角向外 `PAD` 像素。
pub(super) fn render(text: &str, size: f32) -> Option<(Run, i32)> {
    let wide = encode(text);
    with_font(size, |gdi| gdi.render(&wide)).map(|run| (run, PAD))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ink(run: &Run) -> Vec<(usize, usize, u8)> {
        let width = run.width as usize;
        run.coverage
            .iter()
            .enumerate()
            .filter(|(_, value)| **value > 0)
            .map(|(idx, &value)| (idx % width, idx / width, value))
            .collect()
    }

    #[test]
    fn picker_title_keeps_last_glyph_when_gdi_underestimates_advance() {
        let mut gdi = Gdi::new().unwrap();
        assert!(gdi.select_font(14));
        let title = encode("src-tauri/src/capture/selection/composer.rs");
        let extent = gdi.extent(&title).unwrap();
        // Windows CI 的 14px 标题测量值与实际绘制相差 5px（288 / 293）。
        // 用相对差值覆盖不同机器上的字体映射，并分别检查首次分配、扩容和复用。
        let short = SIZE {
            cx: extent.cx - 5,
            cy: extent.cy,
        };
        let first = gdi.render_with_extent(&title, short).unwrap();
        let reference = gdi.render_with_extent(&title, extent).unwrap();
        let expected = ink(&reference);
        assert!(!expected.is_empty());
        assert!(ink(&first) == expected, "first surface clipped the title");

        gdi.render(&encode(&"W".repeat(80))).unwrap();
        let reused = gdi.render_with_extent(&title, short).unwrap();
        assert!(ink(&reused) == expected, "reused surface changed the title");
    }

    #[test]
    fn raster_margin_respects_the_bitmap_limit() {
        let mut gdi = Gdi::new().unwrap();
        assert!(gdi.select_font(14));
        let text = encode("abc");
        let mut extent = SIZE {
            cx: MAX_EDGE - 2 * PAD,
            cy: 14,
        };
        assert_eq!(
            gdi.render_with_extent(&text, extent).unwrap().width,
            MAX_EDGE
        );
        extent.cx += 1;
        assert!(gdi.render_with_extent(&text, extent).is_none());
    }
}
