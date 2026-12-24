use std::mem::size_of;

use windows::core::{BOOL, PWSTR};
use windows::Win32::Foundation::{
    CloseHandle, SetLastError, ERROR_ACCESS_DENIED, ERROR_SUCCESS, E_ACCESSDENIED, HWND, LPARAM,
    POINT, RECT, WIN32_ERROR,
};
use windows::Win32::Graphics::Dwm::{
    DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS,
};
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetDC, GetDIBits,
    GetMonitorInfoW, MonitorFromPoint, ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER,
    BI_RGB, CAPTUREBLT, DIB_RGB_COLORS, HBITMAP, HDC, HGDIOBJ, MONITORINFO, MONITORINFOEXW,
    MONITOR_DEFAULTTONEAREST, SRCCOPY,
};
use windows::Win32::System::Threading::{
    GetCurrentProcessId, OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::{
    CopyIcon, DestroyIcon, DrawIconEx, EndMenu, EnumWindows, GetClassNameW, GetCursorInfo,
    GetCursorPos, GetIconInfo, GetWindow, GetWindowLongW, GetWindowRect, GetWindowTextW,
    GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible, CURSORINFO, CURSOR_SHOWING,
    DI_NORMAL, GWL_EXSTYLE, GW_OWNER, HICON, ICONINFO, MONITORINFOF_PRIMARY, WS_EX_TOOLWINDOW,
};

use super::{CursorMode, CursorOutcome};

use crate::capture::buffer::{accept_buffer, apply_window_shadow, Frame, RawBuffer};
use crate::capture::error::{classify_platform_failure, CaptureError, PlatformFailure};
use crate::capture::geometry::MonitorGeom;
use crate::capture::windows_list::{selectable_windows, ListedWindow};

pub fn pointer_monitor() -> Result<MonitorGeom, CaptureError> {
    unsafe {
        let mut point = POINT::default();
        GetCursorPos(&mut point).map_err(|_| CaptureError::api("error.capture.pointer"))?;
        let handle = MonitorFromPoint(point, MONITOR_DEFAULTTONEAREST);
        monitor_from_handle(handle, point.x, point.y)
    }
}

pub fn capture_monitor(monitor: &MonitorGeom) -> Result<Frame, CaptureError> {
    capture_monitor_with_cursor(monitor, CursorMode::Off).map(|(frame, _)| frame)
}

pub fn capture_monitor_with_cursor(
    monitor: &MonitorGeom,
    mode: CursorMode,
) -> Result<(Frame, CursorOutcome), CaptureError> {
    unsafe {
        capture_rect(
            monitor.physical_x,
            monitor.physical_y,
            monitor.physical_width,
            monitor.physical_height,
            monitor.scale,
            mode,
        )
    }
}

pub fn capture_display(
    monitor: &MonitorGeom,
    _siblings: &[MonitorGeom],
    mode: CursorMode,
) -> Result<(Frame, CursorOutcome), CaptureError> {
    // 虚拟桌面坐标允许任意 i32 原点(主屏左侧/上方为负)。
    capture_monitor_with_cursor(monitor, mode)
}

pub fn list_windows(self_pid: u32) -> Result<Vec<ListedWindow>, CaptureError> {
    let mut collected: Vec<ListedWindow> = Vec::new();
    let param = LPARAM(&mut collected as *mut Vec<ListedWindow> as isize);
    unsafe {
        // EnumWindows 按 z 序自顶向下枚举,符合 selectable_windows 契约。
        EnumWindows(Some(enum_windows_callback), param)
            .map_err(|_| CaptureError::api("error.capture.window_list"))?;
    }
    Ok(selectable_windows(&collected, self_pid))
}

#[allow(dead_code)]
pub fn capture_window(id: &str) -> Result<Frame, CaptureError> {
    capture_window_with_options(id, CursorMode::Off, true).map(|(frame, _)| frame)
}

#[allow(dead_code)]
pub fn capture_window_with_cursor(
    id: &str,
    mode: CursorMode,
) -> Result<(Frame, CursorOutcome), CaptureError> {
    capture_window_with_options(id, mode, true)
}

pub fn capture_window_with_options(
    id: &str,
    mode: CursorMode,
    include_shadow: bool,
) -> Result<(Frame, CursorOutcome), CaptureError> {
    let hwnd = parse_hwnd(id)?;
    let (frame, outcome) = unsafe { capture_hwnd(hwnd, mode)? };
    let frame = if include_shadow {
        apply_window_shadow(&frame)?
    } else {
        frame
    };
    Ok((frame, outcome))
}

pub fn dismiss_tray_popup() {
    unsafe {
        let _ = EndMenu();
    }
}

pub fn tray_popup_visible() -> bool {
    let mut found = false;
    let param = LPARAM(&mut found as *mut bool as isize);
    unsafe {
        let _ = EnumWindows(Some(enum_menu_callback), param);
    }
    found
}

/// R1:BitBlt 可按任意频率重复抓取,支持长截图滚动会话。
pub fn scroll_capture_supported() -> bool {
    true
}

pub fn enable_per_monitor_v2() {
    use windows::Win32::UI::HiDpi::{
        SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
    };
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
}

unsafe fn monitor_from_handle(
    handle: windows::Win32::Graphics::Gdi::HMONITOR,
    fallback_x: i32,
    fallback_y: i32,
) -> Result<MonitorGeom, CaptureError> {
    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
    if !GetMonitorInfoW(handle, &mut info as *mut MONITORINFOEXW as *mut MONITORINFO).as_bool() {
        return Err(CaptureError::api("error.capture.monitor_info"));
    }
    let rect = info.monitorInfo.rcMonitor;
    let width = (rect.right - rect.left).max(0) as u32;
    let height = (rect.bottom - rect.top).max(0) as u32;
    if width == 0 || height == 0 {
        return Err(classify_platform_failure(PlatformFailure::BufferZeroSize));
    }
    let mut dpi_x = 0u32;
    let mut dpi_y = 0u32;
    let scale = match GetDpiForMonitor(handle, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) {
        Ok(()) if dpi_x > 0 => dpi_x as f64 / 96.0,
        _ => 1.0,
    };
    let name = String::from_utf16_lossy(info.szDevice.as_slice())
        .trim_end_matches('\0')
        .to_string();
    let id = if name.trim().is_empty() {
        format!("{fallback_x},{fallback_y}")
    } else {
        name
    };
    Ok(MonitorGeom::from_physical(
        id, rect.left, rect.top, width, height, scale,
    ))
}

/// 会话级可复用 GDI 采集器（R9）：在录屏与长截图会话内持久复用屏幕 DC、
/// 内存 DC、兼容位图与像素缓冲，消除每帧重复 `GetDC`/`CreateCompatibleDC`/
/// `CreateCompatibleBitmap`/`DeleteObject` 与全屏 4K 分配拷贝开销。
pub struct ReusableGdiCapture {
    hdc_screen: HDC,
    hdc_mem: HDC,
    bitmap: HBITMAP,
    old_obj: HGDIOBJ,
    width: u32,
    height: u32,
    buf: Vec<u8>,
}

// 仅由单条采集工作线程独占所有权，不跨线程并发共享。
unsafe impl Send for ReusableGdiCapture {}

impl ReusableGdiCapture {
    pub fn new(width: u32, height: u32) -> Result<Self, CaptureError> {
        if width == 0 || height == 0 {
            return Err(classify_platform_failure(PlatformFailure::BufferZeroSize));
        }
        unsafe {
            let hdc_screen = screen_dc()?;
            let hdc_mem = CreateCompatibleDC(Some(hdc_screen));
            if hdc_mem.is_invalid() {
                ReleaseDC(None, hdc_screen);
                return Err(classify_platform_failure(PlatformFailure::Api(
                    "CreateCompatibleDC".into(),
                )));
            }
            let bitmap = CreateCompatibleBitmap(hdc_screen, width as i32, height as i32);
            if bitmap.is_invalid() {
                let _ = DeleteDC(hdc_mem);
                ReleaseDC(None, hdc_screen);
                return Err(classify_platform_failure(
                    PlatformFailure::BufferUninitialized,
                ));
            }
            let old_obj = SelectObject(hdc_mem, bitmap.into());
            let buf_len = (width as usize)
                .checked_mul(height as usize)
                .and_then(|px| px.checked_mul(4))
                .ok_or_else(|| classify_platform_failure(PlatformFailure::BufferUninitialized))?;
            Ok(Self {
                hdc_screen,
                hdc_mem,
                bitmap,
                old_obj,
                width,
                height,
                buf: vec![0u8; buf_len],
            })
        }
    }

    #[cfg(test)]
    pub fn dimensions(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    fn ensure_size(&mut self, width: u32, height: u32) -> Result<(), CaptureError> {
        if width == 0 || height == 0 {
            return Err(classify_platform_failure(PlatformFailure::BufferZeroSize));
        }
        if self.width == width && self.height == height {
            return Ok(());
        }
        let buf_len = (width as usize)
            .checked_mul(height as usize)
            .and_then(|px| px.checked_mul(4))
            .ok_or_else(|| classify_platform_failure(PlatformFailure::BufferUninitialized))?;
        unsafe {
            let next_bitmap = CreateCompatibleBitmap(self.hdc_screen, width as i32, height as i32);
            if next_bitmap.is_invalid() {
                return Err(classify_platform_failure(
                    PlatformFailure::BufferUninitialized,
                ));
            }
            let prev = SelectObject(self.hdc_mem, next_bitmap.into());
            if prev == self.bitmap.into() {
                let _ = DeleteObject(self.bitmap.into());
            } else if !self.bitmap.is_invalid() {
                let _ = DeleteObject(self.bitmap.into());
            }
            self.bitmap = next_bitmap;
            self.width = width;
            self.height = height;
            self.buf.resize(buf_len, 0);
        }
        Ok(())
    }

    pub fn capture_rect(
        &mut self,
        x: i32,
        y: i32,
        width: u32,
        height: u32,
        scale: f64,
        mode: CursorMode,
    ) -> Result<(Frame, CursorOutcome), CaptureError> {
        self.ensure_size(width, height)?;
        unsafe {
            bitblt_capture(
                self.hdc_mem,
                width as i32,
                height as i32,
                self.hdc_screen,
                x,
                y,
            )?;
            let cursor_outcome = match mode {
                CursorMode::Off => CursorOutcome::NotRequested,
                CursorMode::WhenInside => paint_cursor(self.hdc_mem, x, y, width, height),
            };
            let mut info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: width as i32,
                    biHeight: -(height as i32),
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                bmiColors: [Default::default(); 1],
            };
            let copied = GetDIBits(
                self.hdc_mem,
                self.bitmap,
                0,
                height,
                Some(self.buf.as_mut_ptr().cast()),
                &mut info,
                DIB_RGB_COLORS,
            );
            if copied == 0 {
                return Err(classify_platform_failure(
                    PlatformFailure::BufferUninitialized,
                ));
            }
            bgra_to_opaque_rgba(&mut self.buf);
            let mut frame = accept_buffer(RawBuffer::ready(width, height, self.buf.clone()))?;
            frame.scale = scale;
            Ok((frame, cursor_outcome))
        }
    }
}

impl Drop for ReusableGdiCapture {
    fn drop(&mut self) {
        unsafe {
            if !self.hdc_mem.is_invalid() {
                if !self.old_obj.is_invalid() {
                    SelectObject(self.hdc_mem, self.old_obj);
                }
                if !self.bitmap.is_invalid() {
                    let _ = DeleteObject(self.bitmap.into());
                }
                let _ = DeleteDC(self.hdc_mem);
            }
            if !self.hdc_screen.is_invalid() {
                ReleaseDC(None, self.hdc_screen);
            }
        }
    }
}

unsafe fn capture_rect(
    x: i32,
    y: i32,
    width: u32,
    height: u32,
    scale: f64,
    mode: CursorMode,
) -> Result<(Frame, CursorOutcome), CaptureError> {
    if width == 0 || height == 0 {
        return Err(classify_platform_failure(PlatformFailure::BufferZeroSize));
    }
    let hdc_screen = screen_dc()?;
    let captured = capture_dc(
        hdc_screen,
        |hdc_mem| bitblt_capture(hdc_mem, width as i32, height as i32, hdc_screen, x, y),
        width,
        height,
        scale,
        cursor_rect(mode, x, y, width, height),
    );
    ReleaseDC(None, hdc_screen);
    captured
}

const ROP_SRCCOPY_CAPTURE: windows::Win32::Graphics::Gdi::ROP_CODE =
    windows::Win32::Graphics::Gdi::ROP_CODE(SRCCOPY.0 | CAPTUREBLT.0);

fn gdi_access_denied(error: &windows::core::Error) -> bool {
    error.code() == E_ACCESSDENIED || WIN32_ERROR::from_error(error) == Some(ERROR_ACCESS_DENIED)
}

fn classify_gdi_failure(api: &'static str, error: windows::core::Error) -> CaptureError {
    if gdi_access_denied(&error) {
        classify_platform_failure(PlatformFailure::PermissionDenied)
    } else {
        classify_platform_failure(PlatformFailure::Api(api.into()))
    }
}

fn classify_gdi_last_error(api: &'static str) -> CaptureError {
    classify_gdi_failure(api, windows::core::Error::from_thread())
}

unsafe fn screen_dc() -> Result<HDC, CaptureError> {
    SetLastError(ERROR_SUCCESS);
    let hdc = GetDC(None);
    if hdc.is_invalid() {
        Err(classify_gdi_last_error("GetDC"))
    } else {
        Ok(hdc)
    }
}

unsafe fn bitblt_capture(
    hdc_mem: HDC,
    width: i32,
    height: i32,
    hdc_screen: HDC,
    x: i32,
    y: i32,
) -> Result<(), CaptureError> {
    SetLastError(ERROR_SUCCESS);
    BitBlt(
        hdc_mem,
        0,
        0,
        width,
        height,
        Some(hdc_screen),
        x,
        y,
        ROP_SRCCOPY_CAPTURE,
    )
    .map_err(|err| classify_gdi_failure("BitBlt", err))
}

unsafe fn capture_dc(
    hdc_screen: HDC,
    paint: impl FnOnce(HDC) -> Result<(), CaptureError>,
    width: u32,
    height: u32,
    scale: f64,
    cursor: Option<(i32, i32, u32, u32)>,
) -> Result<(Frame, CursorOutcome), CaptureError> {
    let hdc_mem = CreateCompatibleDC(Some(hdc_screen));
    if hdc_mem.is_invalid() {
        return Err(classify_platform_failure(PlatformFailure::Api(
            "CreateCompatibleDC".into(),
        )));
    }
    let bitmap = CreateCompatibleBitmap(hdc_screen, width as i32, height as i32);
    if bitmap.is_invalid() {
        let _ = DeleteDC(hdc_mem);
        return Err(classify_platform_failure(
            PlatformFailure::BufferUninitialized,
        ));
    }
    let old = SelectObject(hdc_mem, bitmap.into());
    if let Err(error) = paint(hdc_mem) {
        SelectObject(hdc_mem, old);
        let _ = DeleteObject(bitmap.into());
        let _ = DeleteDC(hdc_mem);
        return Err(error);
    }
    let cursor_outcome = match cursor {
        Some((x, y, cursor_w, cursor_h)) => paint_cursor(hdc_mem, x, y, cursor_w, cursor_h),
        None => CursorOutcome::NotRequested,
    };
    let result =
        dibits_to_frame(hdc_mem, bitmap, width, height, scale).map(|frame| (frame, cursor_outcome));
    SelectObject(hdc_mem, old);
    let _ = DeleteObject(bitmap.into());
    let _ = DeleteDC(hdc_mem);
    result
}

fn cursor_rect(
    mode: CursorMode,
    x: i32,
    y: i32,
    width: u32,
    height: u32,
) -> Option<(i32, i32, u32, u32)> {
    match mode {
        CursorMode::Off => None,
        CursorMode::WhenInside => Some((x, y, width, height)),
    }
}

/// GetCursorInfo + CopyIcon/DrawIconEx。热点不在矩形内则不画。
/// 绘制失败只降级为不含指针,不让已经抓到的画面作废。
unsafe fn paint_cursor(
    hdc: HDC,
    origin_x: i32,
    origin_y: i32,
    width: u32,
    height: u32,
) -> CursorOutcome {
    if width == 0 || height == 0 {
        return CursorOutcome::Outside;
    }
    let mut info = CURSORINFO {
        cbSize: size_of::<CURSORINFO>() as u32,
        ..Default::default()
    };
    if GetCursorInfo(&mut info).is_err() {
        return CursorOutcome::Unavailable;
    }
    if info.flags.0 & CURSOR_SHOWING.0 == 0 {
        return CursorOutcome::Outside;
    }
    let hot_x = info.ptScreenPos.x;
    let hot_y = info.ptScreenPos.y;
    let right = origin_x.saturating_add(width as i32);
    let bottom = origin_y.saturating_add(height as i32);
    if hot_x < origin_x || hot_y < origin_y || hot_x >= right || hot_y >= bottom {
        return CursorOutcome::Outside;
    }
    let Ok(copied) = CopyIcon(HICON(info.hCursor.0)) else {
        return CursorOutcome::Unavailable;
    };
    let mut icon = ICONINFO::default();
    if GetIconInfo(copied, &mut icon).is_err() {
        let _ = DestroyIcon(copied);
        return CursorOutcome::Unavailable;
    }
    let draw_x = hot_x - origin_x - icon.xHotspot as i32;
    let draw_y = hot_y - origin_y - icon.yHotspot as i32;
    let drawn = DrawIconEx(hdc, draw_x, draw_y, copied, 0, 0, 0, None, DI_NORMAL);
    if !icon.hbmMask.is_invalid() {
        let _ = DeleteObject(icon.hbmMask.into());
    }
    if !icon.hbmColor.is_invalid() {
        let _ = DeleteObject(icon.hbmColor.into());
    }
    let _ = DestroyIcon(copied);
    if drawn.is_err() {
        CursorOutcome::Unavailable
    } else {
        CursorOutcome::Included
    }
}

unsafe fn dibits_to_frame(
    hdc: HDC,
    bitmap: HBITMAP,
    width: u32,
    height: u32,
    scale: f64,
) -> Result<Frame, CaptureError> {
    let mut info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width as i32,
            biHeight: -(height as i32),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        bmiColors: [Default::default(); 1],
    };
    let mut bgra = vec![0u8; width as usize * height as usize * 4];
    let copied = GetDIBits(
        hdc,
        bitmap,
        0,
        height,
        Some(bgra.as_mut_ptr().cast()),
        &mut info,
        DIB_RGB_COLORS,
    );
    if copied == 0 {
        return Err(classify_platform_failure(
            PlatformFailure::BufferUninitialized,
        ));
    }
    // GDI 的 alpha 未定义;在原缓冲内交换通道并设为不透明,省去整帧分配。
    bgra_to_opaque_rgba(&mut bgra);
    let mut frame = accept_buffer(RawBuffer::ready(width, height, bgra))?;
    frame.scale = scale;
    Ok(frame)
}

fn bgra_to_opaque_rgba(pixels: &mut [u8]) {
    for pixel in pixels.chunks_exact_mut(4) {
        pixel.swap(0, 2);
        pixel[3] = 255;
    }
}

/// 计算 `PrintWindow`（从 `GetWindowRect` 左上角开始绘制）相对
/// `DWMWA_EXTENDED_FRAME_BOUNDS` 可见边框的裁剪偏移与输出矩形，消除 Win10/11
/// 左右底各 ~7px 透明缩放边框导致的整体偏移与右/底边裁切。
fn print_window_crop_rect(
    win_rect: (i32, i32, i32, i32),
    ext_rect: (i32, i32, i32, i32),
) -> Option<(i32, i32, u32, u32, i32, i32)> {
    let (win_left, win_top, win_right, win_bottom) = win_rect;
    let (ext_left, ext_top, ext_right, ext_bottom) = ext_rect;
    let crop_left = ext_left.max(win_left);
    let crop_top = ext_top.max(win_top);
    let crop_right = ext_right.min(win_right);
    let crop_bottom = ext_bottom.min(win_bottom);
    if crop_right <= crop_left || crop_bottom <= crop_top {
        return None;
    }
    let offset_x = crop_left - win_left;
    let offset_y = crop_top - win_top;
    let crop_w = (crop_right - crop_left) as u32;
    let crop_h = (crop_bottom - crop_top) as u32;
    Some((offset_x, offset_y, crop_w, crop_h, crop_left, crop_top))
}

unsafe fn window_extended_rect(hwnd: HWND) -> Option<RECT> {
    let mut rect = RECT::default();
    let ok = DwmGetWindowAttribute(
        hwnd,
        DWMWA_EXTENDED_FRAME_BOUNDS,
        &mut rect as *mut RECT as *mut _,
        size_of::<RECT>() as u32,
    )
    .is_ok();
    if ok && rect.right > rect.left && rect.bottom > rect.top {
        Some(rect)
    } else {
        None
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct WindowCaptureState {
    valid: bool,
    visible: bool,
    iconic: bool,
    cloaked: bool,
}

fn is_window_capturable(state: WindowCaptureState) -> bool {
    state.valid && state.visible && !state.iconic && !state.cloaked
}

unsafe fn window_cloaked(hwnd: HWND) -> bool {
    let mut cloaked = 0u32;
    DwmGetWindowAttribute(
        hwnd,
        DWMWA_CLOAKED,
        &mut cloaked as *mut u32 as *mut _,
        size_of::<u32>() as u32,
    )
    .is_ok()
        && cloaked != 0
}

unsafe fn query_window_capture_state(hwnd: HWND) -> WindowCaptureState {
    if hwnd.is_invalid() || !IsWindow(Some(hwnd)).as_bool() {
        return WindowCaptureState {
            valid: false,
            visible: false,
            iconic: false,
            cloaked: false,
        };
    }
    WindowCaptureState {
        valid: true,
        visible: IsWindowVisible(hwnd).as_bool(),
        iconic: IsIconic(hwnd).as_bool(),
        cloaked: window_cloaked(hwnd),
    }
}

unsafe fn capture_hwnd(
    hwnd: HWND,
    mode: CursorMode,
) -> Result<(Frame, CursorOutcome), CaptureError> {
    if !is_window_capturable(query_window_capture_state(hwnd)) {
        return Err(CaptureError::api("error.capture.window_gone"));
    }
    let mut win_rect = RECT::default();
    let has_win_rect = GetWindowRect(hwnd, &mut win_rect).is_ok()
        && win_rect.right > win_rect.left
        && win_rect.bottom > win_rect.top;
    let ext_rect = match window_extended_rect(hwnd) {
        Some(rect) => rect,
        None if has_win_rect => win_rect,
        None => return Err(CaptureError::api("error.capture.window_rect")),
    };
    let effective_win_rect = if has_win_rect { win_rect } else { ext_rect };
    let win_w = (effective_win_rect.right - effective_win_rect.left).max(0) as u32;
    let win_h = (effective_win_rect.bottom - effective_win_rect.top).max(0) as u32;
    let Some((offset_x, offset_y, crop_w, crop_h, crop_left, crop_top)) = print_window_crop_rect(
        (
            effective_win_rect.left,
            effective_win_rect.top,
            effective_win_rect.right,
            effective_win_rect.bottom,
        ),
        (ext_rect.left, ext_rect.top, ext_rect.right, ext_rect.bottom),
    ) else {
        return Err(classify_platform_failure(PlatformFailure::BufferZeroSize));
    };
    let hdc_screen = screen_dc()?;
    let scale = monitor_scale_at(
        crop_left.saturating_add(crop_w as i32 / 2),
        crop_top.saturating_add(crop_h as i32 / 2),
    );
    let captured = capture_dc(
        hdc_screen,
        |hdc_mem| {
            let printed = if offset_x == 0 && offset_y == 0 && crop_w == win_w && crop_h == win_h {
                print_window(hwnd, hdc_mem)
            } else {
                print_window_cropped(
                    hwnd,
                    hdc_screen,
                    hdc_mem,
                    win_w,
                    win_h,
                    offset_x,
                    offset_y,
                    crop_w,
                    crop_h,
                )
            };
            if printed {
                Ok(())
            } else {
                bitblt_capture(
                    hdc_mem,
                    crop_w as i32,
                    crop_h as i32,
                    hdc_screen,
                    crop_left,
                    crop_top,
                )
            }
        },
        crop_w,
        crop_h,
        scale,
        cursor_rect(mode, crop_left, crop_top, crop_w, crop_h),
    );
    ReleaseDC(None, hdc_screen);
    captured
}

#[allow(clippy::too_many_arguments)]
unsafe fn print_window_cropped(
    hwnd: HWND,
    hdc_screen: HDC,
    hdc_dst: HDC,
    win_w: u32,
    win_h: u32,
    offset_x: i32,
    offset_y: i32,
    crop_w: u32,
    crop_h: u32,
) -> bool {
    let hdc_tmp = CreateCompatibleDC(Some(hdc_screen));
    if hdc_tmp.is_invalid() {
        return false;
    }
    let bmp_tmp = CreateCompatibleBitmap(hdc_screen, win_w as i32, win_h as i32);
    if bmp_tmp.is_invalid() {
        let _ = DeleteDC(hdc_tmp);
        return false;
    }
    let old = SelectObject(hdc_tmp, bmp_tmp.into());
    let ok = print_window(hwnd, hdc_tmp)
        && BitBlt(
            hdc_dst,
            0,
            0,
            crop_w as i32,
            crop_h as i32,
            Some(hdc_tmp),
            offset_x,
            offset_y,
            SRCCOPY,
        )
        .is_ok();
    SelectObject(hdc_tmp, old);
    let _ = DeleteObject(bmp_tmp.into());
    let _ = DeleteDC(hdc_tmp);
    ok
}

unsafe fn print_window(hwnd: HWND, hdc: HDC) -> bool {
    #[link(name = "user32")]
    extern "system" {
        fn PrintWindow(hwnd: HWND, hdcblt: HDC, nflags: u32) -> BOOL;
    }
    PrintWindow(hwnd, hdc, 2).as_bool()
}

unsafe fn monitor_scale_at(x: i32, y: i32) -> f64 {
    let handle = MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST);
    let mut dpi_x = 0u32;
    let mut dpi_y = 0u32;
    if GetDpiForMonitor(handle, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y).is_ok() && dpi_x > 0 {
        dpi_x as f64 / 96.0
    } else {
        1.0
    }
}

fn is_ignored_shell_window_class(class: &str) -> bool {
    matches!(
        class,
        "Progman"
            | "WorkerW"
            | "Shell_TrayWnd"
            | "Shell_SecondaryTrayWnd"
            | "NotifyIconOverflowWindow"
    )
}

fn app_name_from_exe_path(path: &str) -> String {
    let file_name = path
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or(path)
        .trim();
    if file_name.is_empty() {
        return String::new();
    }
    if file_name.len() > 4 && file_name[file_name.len() - 4..].eq_ignore_ascii_case(".exe") {
        file_name[..file_name.len() - 4].to_string()
    } else {
        file_name.to_string()
    }
}

fn windows_monitor_label(device_name: &str, is_primary: bool) -> String {
    let trimmed = device_name.trim().trim_end_matches('\0');
    let digits: String = trimmed
        .chars()
        .rev()
        .take_while(|c| c.is_ascii_digit())
        .collect::<String>()
        .chars()
        .rev()
        .collect();
    if !digits.is_empty() {
        format!("Display {digits}")
    } else if is_primary {
        "Display 1".into()
    } else {
        trimmed.to_string()
    }
}

unsafe fn process_app_name(pid: u32) -> String {
    if pid == 0 {
        return String::new();
    }
    let Ok(handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
        return String::new();
    };
    let mut buf = [0u16; 512];
    let mut len = buf.len() as u32;
    let name = if QueryFullProcessImageNameW(
        handle,
        PROCESS_NAME_WIN32,
        PWSTR(buf.as_mut_ptr()),
        &mut len,
    )
    .is_ok()
        && len > 0
    {
        let full = String::from_utf16_lossy(&buf[..len as usize]);
        app_name_from_exe_path(&full)
    } else {
        String::new()
    };
    let _ = CloseHandle(handle);
    name
}

unsafe fn monitor_meta_at(x: i32, y: i32) -> (String, String) {
    let handle = MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST);
    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
    if !GetMonitorInfoW(handle, &mut info as *mut MONITORINFOEXW as *mut MONITORINFO).as_bool() {
        return (String::new(), String::new());
    }
    let id = String::from_utf16_lossy(info.szDevice.as_slice())
        .trim_end_matches('\0')
        .to_string();
    let is_primary = (info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY) != 0;
    let label = windows_monitor_label(&id, is_primary);
    (id, label)
}

/// 单个顶层窗口的可截取快照,过滤规则与 `EnumWindows` 列表完全同源(可见、
/// 非最小化、非工具窗、无属主、非 DWM cloaked、非桌面/任务栏宿主、
/// 标题或进程应用名非空、非零可见 DWM 尺寸);
/// `owner_is_self` 标记本进程窗口,是否排除由调用方决定。R7 元素吸附 provider
/// 用它判断悬停点下的窗口能否作为吸附目标,避免两处过滤规则漂移。
pub fn selectable_window(hwnd: HWND) -> Option<ListedWindow> {
    unsafe { selectable_window_unchecked(hwnd) }
}

unsafe fn selectable_window_unchecked(hwnd: HWND) -> Option<ListedWindow> {
    if hwnd.is_invalid() || !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
        return None;
    }
    let ex = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
    if ex & WS_EX_TOOLWINDOW.0 != 0 {
        return None;
    }
    if GetWindow(hwnd, GW_OWNER)
        .ok()
        .is_some_and(|owner| !owner.is_invalid())
    {
        return None;
    }
    if window_cloaked(hwnd) {
        return None;
    }
    let mut class_buf = [0u16; 64];
    let class_len = GetClassNameW(hwnd, &mut class_buf);
    if class_len > 0 {
        let class = String::from_utf16_lossy(&class_buf[..class_len as usize]);
        if is_ignored_shell_window_class(&class) {
            return None;
        }
    }
    let rect = match window_extended_rect(hwnd) {
        Some(rect) => rect,
        None => {
            let mut fallback = RECT::default();
            if GetWindowRect(hwnd, &mut fallback).is_err() {
                return None;
            }
            fallback
        }
    };
    let width = (rect.right - rect.left).max(0) as u32;
    let height = (rect.bottom - rect.top).max(0) as u32;
    if width == 0 || height == 0 {
        return None;
    }
    let mut title_buf = [0u16; 512];
    let len = GetWindowTextW(hwnd, &mut title_buf);
    let title = if len > 0 {
        String::from_utf16_lossy(&title_buf[..len as usize])
    } else {
        String::new()
    };
    let mut pid = 0u32;
    GetWindowThreadProcessId(hwnd, Some(&mut pid));
    let app_name = process_app_name(pid);
    if title.trim().is_empty() && app_name.trim().is_empty() {
        return None;
    }
    let center_x = rect.left.saturating_add(width as i32 / 2);
    let center_y = rect.top.saturating_add(height as i32 / 2);
    let (monitor_id, monitor_label) = monitor_meta_at(center_x, center_y);
    let self_pid = GetCurrentProcessId();
    Some(ListedWindow {
        id: format!("{}", hwnd.0 as usize),
        app_name,
        title,
        pid,
        x: rect.left,
        y: rect.top,
        width,
        height,
        monitor_id,
        monitor_label,
        logical_bounds: None,
        visible: true,
        owner_is_self: pid == self_pid,
    })
}

unsafe extern "system" fn enum_windows_callback(hwnd: HWND, lparam: LPARAM) -> BOOL {
    if let Some(window) = selectable_window_unchecked(hwnd) {
        let collected = &mut *(lparam.0 as *mut Vec<ListedWindow>);
        collected.push(window);
    }
    BOOL::from(true)
}

unsafe extern "system" fn enum_menu_callback(hwnd: HWND, lparam: LPARAM) -> BOOL {
    if !IsWindowVisible(hwnd).as_bool() {
        return BOOL::from(true);
    }
    let mut class = [0u16; 32];
    let len = GetClassNameW(hwnd, &mut class);
    if len <= 0 {
        return BOOL::from(true);
    }
    let class = String::from_utf16_lossy(&class[..len as usize]);
    if class != "#32768" {
        return BOOL::from(true);
    }
    let mut pid = 0u32;
    GetWindowThreadProcessId(hwnd, Some(&mut pid));
    if pid != GetCurrentProcessId() {
        return BOOL::from(true);
    }
    *(lparam.0 as *mut bool) = true;
    BOOL::from(false)
}

fn parse_hwnd(id: &str) -> Result<HWND, CaptureError> {
    let value = id
        .parse::<usize>()
        .map_err(|_| CaptureError::api("error.capture.window_unknown"))?;
    Ok(HWND(value as *mut _))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capture::error::CaptureErrorKind;
    use windows::Win32::Foundation::ERROR_INVALID_HANDLE;

    #[test]
    fn gdi_conversion_preserves_color_and_replaces_undefined_alpha() {
        let mut pixels = [30, 20, 10, 0, 255, 80, 5, 128, 0, 0, 0, 0];
        bgra_to_opaque_rgba(&mut pixels);
        assert_eq!(pixels, [10, 20, 30, 255, 5, 80, 255, 255, 0, 0, 0, 255]);
    }

    #[test]
    fn access_denied_is_permission_with_windows_hint() {
        let error = classify_gdi_failure("BitBlt", ERROR_ACCESS_DENIED.into());
        assert_eq!(error.kind, CaptureErrorKind::Permission);
        let hint = error.hint.as_deref().expect("permission hint");
        assert!(hint.contains("屏幕截图"));
        assert!(hint.contains("屏幕录制"));
        assert!(error.user_message().contains(hint));
    }

    #[test]
    fn e_accessdenied_hresult_is_permission() {
        let error = classify_gdi_failure("BitBlt", E_ACCESSDENIED.into());
        assert_eq!(error.kind, CaptureErrorKind::Permission);
        assert!(error.hint.is_some());
    }

    #[test]
    fn generic_bitblt_failure_is_api_without_permission_hint() {
        let error = classify_gdi_failure("BitBlt", ERROR_INVALID_HANDLE.into());
        assert_eq!(error.kind, CaptureErrorKind::Api);
        assert!(error.hint.is_none());
        assert!(error.message.contains("BitBlt"));
        assert!(!error.user_message().contains("权限"));
        assert!(!error.user_message().contains("屏幕截图"));
        assert!(!error.user_message().contains("屏幕录制"));
    }

    #[test]
    fn print_window_crop_computes_exact_dwm_inset_offset() {
        // Win11 窗口左右底各 7px 不可见 DWM 缩放边框：GetWindowRect 比 DWM 扩展边框大 14×7。
        let crop = print_window_crop_rect((93, 50, 907, 657), (100, 50, 900, 650)).unwrap();
        assert_eq!(crop, (7, 0, 800, 600, 100, 50));

        // 无边框偏移时零偏移无裁剪
        let exact = print_window_crop_rect((0, 0, 800, 600), (0, 0, 800, 600)).unwrap();
        assert_eq!(exact, (0, 0, 800, 600, 0, 0));

        // 零相交时安全返回 None
        assert!(print_window_crop_rect((0, 0, 100, 100), (200, 200, 400, 400)).is_none());
    }

    #[test]
    fn exe_path_and_monitor_label_helpers_extract_clean_names() {
        assert_eq!(
            app_name_from_exe_path(r"C:\Program Files\Microsoft VS Code\Code.exe"),
            "Code"
        );
        assert_eq!(app_name_from_exe_path(r"C:\Windows\EXPLORER.EXE"), "EXPLORER");
        assert_eq!(app_name_from_exe_path(""), "");

        assert_eq!(windows_monitor_label(r"\\.\DISPLAY1", true), "Display 1");
        assert_eq!(windows_monitor_label(r"\\.\DISPLAY2", false), "Display 2");
        assert_eq!(windows_monitor_label("", true), "Display 1");

        assert!(is_ignored_shell_window_class("Progman"));
        assert!(is_ignored_shell_window_class("Shell_TrayWnd"));
        assert!(!is_ignored_shell_window_class("Chrome_WidgetWin_1"));
    }

    #[test]
    fn window_capture_state_rejects_invalid_hidden_iconic_and_cloaked() {
        let capturable = WindowCaptureState {
            valid: true,
            visible: true,
            iconic: false,
            cloaked: false,
        };
        assert!(is_window_capturable(capturable));
        assert!(!is_window_capturable(WindowCaptureState {
            valid: false,
            ..capturable
        }));
        assert!(!is_window_capturable(WindowCaptureState {
            visible: false,
            ..capturable
        }));
        assert!(!is_window_capturable(WindowCaptureState {
            iconic: true,
            ..capturable
        }));
        assert!(!is_window_capturable(WindowCaptureState {
            cloaked: true,
            ..capturable
        }));
    }

    #[test]
    fn capture_hwnd_rejects_invalid_handle_with_window_gone() {
        let error = unsafe { capture_hwnd(HWND::default(), CursorMode::Off) }.unwrap_err();
        assert_eq!(error.kind, CaptureErrorKind::Api);
        assert_eq!(error.message, crate::i18n::t("error.capture.window_gone"));
    }

    #[test]
    fn reusable_gdi_capture_rejects_zero_size_and_reuses_buffers_across_resizes() {
        assert!(ReusableGdiCapture::new(0, 16).is_err());
        assert!(ReusableGdiCapture::new(16, 0).is_err());
        let mut cap = ReusableGdiCapture::new(32, 24).expect("create reusable gdi capture");
        assert_eq!(cap.dimensions(), (32, 24));
        let first_ptr = cap.buf.as_ptr();
        let (frame1, outcome1) = cap
            .capture_rect(0, 0, 32, 24, 1.0, CursorMode::Off)
            .expect("first capture");
        assert_eq!((frame1.width, frame1.height), (32, 24));
        assert_eq!(outcome1, CursorOutcome::NotRequested);
        assert_eq!(
            cap.buf.as_ptr(),
            first_ptr,
            "same-size repeated capture must reuse pixel buffer without reallocating"
        );
        // 尺寸变化时安全重建位图并输出新尺寸帧。
        let (frame2, _) = cap
            .capture_rect(0, 0, 48, 36, 1.5, CursorMode::WhenInside)
            .expect("resized capture");
        assert_eq!((frame2.width, frame2.height), (48, 36));
        assert_eq!(frame2.scale, 1.5);
        assert_eq!(cap.dimensions(), (48, 36));
    }
}
