//! 贴图等置顶浮窗的平台窗口效果（R7）。
//!
//! 三种平台各有一条原生路径：
//!
//! - Windows：`WS_EX_TRANSPARENT`（winit `set_cursor_hittest`）、
//!   `WS_EX_TOOLWINDOW`（跳过任务栏，创建期由 winit 属性设置）。
//! - macOS：`setIgnoresMouseEvents:`（winit `set_cursor_hittest`）与
//!   `NSWindowCollectionBehaviorCanJoinAllSpaces`（切换空间仍可见）。
//!   macOS 的任务栏/Alt+Tab 以应用为粒度，单个 NSWindow 没有“跳过任务栏”
//!   属性，因此这里保持 no-op。
//! - X11：X Shape 输入区域（winit `set_cursor_hittest`）；任务栏/Pager 隐藏
//!   走 EWMH `_NET_WM_STATE_SKIP_TASKBAR` /
//!   `_NET_WM_STATE_SKIP_PAGER`。
//!
//! Wayland 没有等价的输入区改写接口，winit 也未实现 `set_cursor_hittest`；
//! 此时 [`click_through_supported`] 返回 false，界面必须把入口置灰而不是
//! 进入无法退出的穿透状态。Wayland 也没有任务栏隐藏的窗口级协议，任务栏
//! 归属由合成器决定。托盘「退出贴图穿透」始终是全局退出路径。

use winit::event_loop::ActiveEventLoop;
use winit::window::Window;

/// 实时查询到的 OS 光标位置、目标显示器工作区与缩放因子（均以目标屏逻辑坐标表示）。
///
/// 在 Windows / X11（`physical_space == true`）下，`cursor_logical` 与 `work_logical`
/// 均以目标屏的 `scale` 换算自系统物理像素，写回窗口时按同一 `scale` 乘回 `PhysicalPosition` /
/// `PhysicalSize`，彻底避免异构 DPI 多屏下 `LogicalPosition` 被主屏缩放扭曲的问题。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CursorMonitorTarget {
    pub cursor_logical: (f64, f64),
    pub work_logical: (f64, f64, f64, f64),
    pub scale: f64,
    pub physical_space: bool,
}

/// 将目标屏逻辑位置与尺寸换算为物理像素坐标与尺寸（Windows/X11 异构 DPI 安全）。
pub fn logical_to_physical_rect(
    logical_pos: (f64, f64),
    logical_size: (f64, f64),
    scale: f64,
) -> ((i32, i32), (u32, u32)) {
    let s = if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    };
    let px = (logical_pos.0 * s).round() as i32;
    let py = (logical_pos.1 * s).round() as i32;
    let pw = (logical_size.0 * s).round().max(1.0) as u32;
    let ph = (logical_size.1 * s).round().max(1.0) as u32;
    ((px, py), (pw, ph))
}

/// 实时查询 OS 指针位置与指针所在显示器的工作区及缩放因子（不依赖应用窗口是否曾被悬停）。
pub fn query_cursor_monitor_target(event_loop: &ActiveEventLoop) -> Option<CursorMonitorTarget> {
    #[cfg(target_os = "windows")]
    {
        win32::query_cursor_monitor_target(event_loop)
    }
    #[cfg(target_os = "macos")]
    {
        let _ = event_loop;
        macos::query_cursor_monitor_target()
    }
    #[cfg(target_os = "linux")]
    {
        linux::query_cursor_monitor_target(event_loop)
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
    {
        let _ = event_loop;
        None
    }
}

/// 窗口效果失败的可读原因（平台返回的错误或能力缺失）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowEffectError(pub String);

impl std::fmt::Display for WindowEffectError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for WindowEffectError {}

/// Wayland 会话检测（纯函数，便于在任意平台单测）。
///
/// `XDG_SESSION_TYPE` 与实际 `WAYLAND_DISPLAY` 任一指向 Wayland 即视为
/// Wayland：嵌套合成器里环境变量常常只设置其中一个。
pub fn wayland_session(xdg_session_type: Option<&str>, wayland_display: bool) -> bool {
    wayland_display
        || xdg_session_type.is_some_and(|value| value.trim().eq_ignore_ascii_case("wayland"))
}

/// 当前会话是否支持点击穿透。
///
/// Windows 与 macOS 走原生窗口属性；Linux 仅在 X11 会话下可用。未知平台
/// 保守返回 false，让入口保持禁用而不是制造无法退出的窗口。
pub fn click_through_supported() -> bool {
    #[cfg(any(target_os = "windows", target_os = "macos"))]
    {
        true
    }
    #[cfg(target_os = "linux")]
    {
        !wayland_session(
            std::env::var("XDG_SESSION_TYPE").ok().as_deref(),
            std::env::var_os("WAYLAND_DISPLAY").is_some(),
        )
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
    {
        false
    }
}

/// 点击穿透不可用时给用户的原因；可用时返回 `None`。
pub fn click_through_unsupported_reason() -> Option<String> {
    if click_through_supported() {
        None
    } else {
        Some(crate::i18n::t("pin.click_through.unsupported"))
    }
}

/// X11 会话是否可以尝试 EWMH 任务栏隐藏。
///
/// 只要求 `DISPLAY` 指向 X 服务器；是否真的是 X11 窗口由 `RawWindowHandle`
/// 判定（Wayland 窗口不会带 Xlib/Xcb 句柄）。XWayland 下若 winit 返回 X
/// 句柄，也尝试发送 EWMH；合成器忽略时不影响窗口本身。
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn x11_skip_taskbar_available(display: Option<&str>) -> bool {
    display.is_some_and(|value| !value.trim().is_empty())
}

/// 切换窗口是否忽略指针事件。
///
/// `enabled = true` 表示点击穿透（指针事件落到下面的窗口/桌面），
/// `enabled = false` 恢复可交互。窗口不存在或平台不支持时返回错误，
/// 调用方不得把状态改成「已穿透」。
pub fn set_click_through(window: &Window, enabled: bool) -> Result<(), WindowEffectError> {
    #[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
    {
        if !click_through_supported() {
            return Err(WindowEffectError(
                click_through_unsupported_reason().unwrap_or_else(|| "unsupported".to_owned()),
            ));
        }
        // winit 语义：`set_cursor_hittest(false)` 才是点击穿透。
        window
            .set_cursor_hittest(!enabled)
            .map_err(|error| WindowEffectError(error.to_string()))
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
    {
        let _ = (window, enabled);
        Err(WindowEffectError(
            click_through_unsupported_reason().unwrap_or_else(|| "unsupported".to_owned()),
        ))
    }
}

/// 让贴图窗口不占任务栏/Dock 切换器。Windows 由原生窗口属性完成；X11
/// 通过 EWMH `_NET_WM_STATE` 标记 `SKIP_TASKBAR`/`SKIP_PAGER`。macOS 的
/// 任务栏/Alt+Tab 以应用为粒度，其它平台（含 Wayland）没有对应窗口协议，
/// 保持 no-op。
pub fn set_skip_taskbar(window: &Window, skip: bool) {
    #[cfg(target_os = "windows")]
    {
        use winit::platform::windows::WindowExtWindows;
        window.set_skip_taskbar(skip);
    }
    #[cfg(target_os = "linux")]
    {
        linux::set_skip_taskbar(window, skip);
    }
    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
    {
        let _ = (window, skip);
    }
}

/// 切换到 macOS 其它空间时仍保持可见。其它平台 no-op。
pub fn set_visible_on_all_workspaces(window: &Window, enabled: bool) {
    #[cfg(target_os = "macos")]
    {
        macos::set_visible_on_all_workspaces(window, enabled);
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (window, enabled);
    }
}

/// 当前平台是否支持窗口级防录屏/防截屏内容保护：
/// - Windows：`SetWindowDisplayAffinity(WDA_EXCLUDEFROMCAPTURE)`；
/// - macOS：`NSWindow::setSharingType(NSWindowSharingType::None)`；
/// - Linux / 其它：不支持（返回 `false`）。
pub fn content_protection_supported() -> bool {
    cfg!(any(target_os = "windows", target_os = "macos"))
}

/// 开启或关闭窗口防捕获内容保护，让录屏边框、控制条、倒计时与长截图控制卡
/// 在支持平台上自动排除出屏幕抓取成片。
///
/// 返回 `true` 表示原生系统调用成功生效；不支持的平台或句柄无效时返回 `false`。
pub fn set_content_protected(window: &Window, protected: bool) -> bool {
    #[cfg(target_os = "windows")]
    {
        win32::set_content_protected(window, protected)
    }
    #[cfg(target_os = "macos")]
    {
        macos::set_content_protected(window, protected)
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        let _ = (window, protected);
        false
    }
}

/// 为无边框浮窗（贴图、贴图菜单）启用原生柔和投影：
/// - Windows：DWM 非客户区渲染策略 + 1px 客户区帧扩展触发原生投影 + Win11 轻圆角；
/// - macOS：`NSWindow::setHasShadow(true)` + `invalidateShadow()`；
/// - Linux：保持 no-op，由视图层自适应双层描边提供清晰边界层次。
pub fn apply_pin_shadow(window: &Window) {
    #[cfg(target_os = "windows")]
    {
        win32::apply_pin_shadow(window);
    }
    #[cfg(target_os = "macos")]
    {
        macos::apply_pin_shadow(window);
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        let _ = window;
    }
}

/// 为透明无边框浮层（Toast / 倒计时 / 错误提示 / 贴图 / 贴图菜单）应用平台透明底支持，
/// 消除圆角卡片四角残留实心方底的问题。
pub fn apply_transparent_window(window: &Window) {
    #[cfg(target_os = "macos")]
    {
        macos::apply_transparent_window(window);
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = window;
    }
}

/// 窗口级原生透明度（仅用于表面不支持透明合成时的平台回退路径）。
///
/// 返回 `true` 表示平台成功接管窗口级透明度；
/// - Windows：当表面不支持透明合成（如回退至非 DX12 / GL 路径）且未启用
///   `WS_EX_NOREDIRECTIONBITMAP` 时，回退为 `WS_EX_LAYERED` + `SetLayeredWindowAttributes(LWA_ALPHA)`；
/// - macOS：`NSWindow::setAlphaValue`；
/// - Linux X11：EWMH `_NET_WM_WINDOW_OPACITY`。
pub fn set_window_opacity(window: &Window, opacity: f32) -> bool {
    let clamped = opacity.clamp(crate::pin::MIN_OPACITY, 1.0);
    #[cfg(target_os = "windows")]
    {
        win32::set_window_opacity(window, clamped)
    }
    #[cfg(target_os = "macos")]
    {
        macos::set_window_opacity(window, clamped)
    }
    #[cfg(target_os = "linux")]
    {
        linux::set_window_opacity(window, clamped)
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
    {
        let _ = (window, clamped);
        false
    }
}

/// 贴图窗口创建后的统一效果：跳过任务栏、所有空间可见、原生柔和投影、透明窗口支持、初始可交互。
///
/// 置顶由窗口创建属性（`WindowLevel::AlwaysOnTop`）负责；这里只补 winit
/// 创建属性覆盖不到的部分。
pub fn apply_pin_effects(window: &Window) {
    set_skip_taskbar(window, true);
    set_visible_on_all_workspaces(window, true);
    apply_transparent_window(window);
    apply_pin_shadow(window);
    let _ = window.set_cursor_hittest(true);
}

#[cfg(target_os = "windows")]
mod win32 {
    use windows::Win32::Foundation::{COLORREF, HWND, POINT};
    use windows::Win32::Graphics::Dwm::{
        DwmSetWindowAttribute, DWMNCRP_ENABLED, DWMWA_NCRENDERING_POLICY,
        DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUNDSMALL,
    };
    use windows::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        GetCursorPos, GetWindowLongPtrW, SetLayeredWindowAttributes, SetWindowDisplayAffinity,
        SetWindowLongPtrW, GWL_EXSTYLE, LWA_ALPHA, WINDOW_DISPLAY_AFFINITY, WS_EX_LAYERED,
        WS_EX_NOREDIRECTIONBITMAP,
    };
    use winit::event_loop::ActiveEventLoop;
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use winit::window::Window;

    use super::CursorMonitorTarget;

    pub fn query_cursor_monitor_target(
        event_loop: &ActiveEventLoop,
    ) -> Option<CursorMonitorTarget> {
        let mut point = POINT::default();
        // SAFETY: GetCursorPos/MonitorFromPoint/GetMonitorInfoW 只读当前系统指针与显示器工作区。
        unsafe {
            GetCursorPos(&mut point).ok()?;
            let monitor = MonitorFromPoint(point, MONITOR_DEFAULTTONEAREST);
            let mut info = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if !GetMonitorInfoW(monitor, &mut info).as_bool() {
                return None;
            }
            let rect = info.rcWork;
            let scale = event_loop
                .available_monitors()
                .find(|m| {
                    let pos = m.position();
                    let size = m.size();
                    point.x >= pos.x
                        && point.y >= pos.y
                        && point.x < pos.x.saturating_add(size.width as i32)
                        && point.y < pos.y.saturating_add(size.height as i32)
                })
                .map(|m| m.scale_factor())
                .unwrap_or(1.0)
                .max(f64::EPSILON);
            Some(CursorMonitorTarget {
                cursor_logical: (f64::from(point.x) / scale, f64::from(point.y) / scale),
                work_logical: (
                    f64::from(rect.left) / scale,
                    f64::from(rect.top) / scale,
                    f64::from(rect.right - rect.left).max(1.0) / scale,
                    f64::from(rect.bottom - rect.top).max(1.0) / scale,
                ),
                scale,
                physical_space: true,
            })
        }
    }

    const WDA_NONE: u32 = 0x00;
    const WDA_EXCLUDEFROMCAPTURE: u32 = 0x11;

    pub fn set_content_protected(window: &Window, protected: bool) -> bool {
        let Ok(handle) = window.window_handle() else {
            return false;
        };
        let RawWindowHandle::Win32(raw) = handle.as_raw() else {
            return false;
        };
        let hwnd = HWND(raw.hwnd.get() as *mut _);
        let affinity = WINDOW_DISPLAY_AFFINITY(if protected {
            WDA_EXCLUDEFROMCAPTURE
        } else {
            WDA_NONE
        });
        // SAFETY: hwnd 来自存活中的 winit 窗口句柄，只设置其显示捕获亲和性标志。
        unsafe { SetWindowDisplayAffinity(hwnd, affinity).is_ok() }
    }

    #[repr(C)]
    struct Margins {
        cx_left_width: i32,
        cx_right_width: i32,
        cy_top_height: i32,
        cy_bottom_height: i32,
    }

    #[link(name = "dwmapi")]
    extern "system" {
        fn DwmExtendFrameIntoClientArea(hwnd: HWND, p_mar_inset: *const Margins) -> i32;
    }

    pub fn set_window_opacity(window: &Window, opacity: f32) -> bool {
        let Ok(handle) = window.window_handle() else {
            return false;
        };
        let RawWindowHandle::Win32(raw) = handle.as_raw() else {
            return false;
        };
        let hwnd = HWND(raw.hwnd.get() as *mut _);
        // SAFETY: hwnd 来自存活中的 winit 窗口句柄；WS_EX_NOREDIRECTIONBITMAP 与 WS_EX_LAYERED
        // 在 Win32 中互斥，先检查扩展样式再设置 LWA_ALPHA，避免破坏 DirectComposition 窗口。
        unsafe {
            let ex_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
            let ex_bits = ex_style as u32;
            if (ex_bits & WS_EX_NOREDIRECTIONBITMAP.0) != 0 {
                return false;
            }
            let alpha = (opacity.clamp(crate::pin::MIN_OPACITY, 1.0) * 255.0)
                .round()
                .clamp(1.0, 255.0) as u8;
            if alpha == 255 {
                if (ex_bits & WS_EX_LAYERED.0) != 0 {
                    let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA);
                }
                return true;
            }
            if (ex_bits & WS_EX_LAYERED.0) == 0 {
                SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex_style | (WS_EX_LAYERED.0 as isize));
            }
            SetLayeredWindowAttributes(hwnd, COLORREF(0), alpha, LWA_ALPHA).is_ok()
        }
    }

    pub fn apply_pin_shadow(window: &Window) {
        let Ok(handle) = window.window_handle() else {
            return;
        };
        let RawWindowHandle::Win32(raw) = handle.as_raw() else {
            return;
        };
        let hwnd = HWND(raw.hwnd.get() as *mut _);
        // SAFETY: hwnd 来自存活中的 winit 窗口句柄，传给 DWM 属性只读写该窗口非客户区渲染参数。
        // DirectComposition 透明窗（WS_EX_NOREDIRECTIONBITMAP）不套用 DwmExtendFrameIntoClientArea
        // 或小圆角裁切，避免在透明圆角浮层/半透明贴图边缘引入方底或玻璃残边。
        unsafe {
            let ex_bits = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
            if (ex_bits & WS_EX_NOREDIRECTIONBITMAP.0) != 0 {
                return;
            }
            let policy = DWMNCRP_ENABLED;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_NCRENDERING_POLICY,
                std::ptr::addr_of!(policy).cast(),
                std::mem::size_of_val(&policy) as u32,
            );
            let margins = Margins {
                cx_left_width: 1,
                cx_right_width: 1,
                cy_top_height: 1,
                cy_bottom_height: 1,
            };
            let _ = DwmExtendFrameIntoClientArea(hwnd, &margins);
            // Win11 轻圆角偏好；Win10 下忽略返回错误。
            let corner = DWMWCP_ROUNDSMALL;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                std::ptr::addr_of!(corner).cast(),
                std::mem::size_of_val(&corner) as u32,
            );
        }
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use winit::event_loop::ActiveEventLoop;
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use winit::window::Window;
    use x11rb::connection::Connection;
    use x11rb::protocol::randr::ConnectionExt as RandrExt;
    use x11rb::protocol::xproto::{
        self, AtomEnum, ClientMessageEvent, ConnectionExt as XprotoExt, EventMask, PropMode,
    };
    use x11rb::wrapper::ConnectionExt as WrapperExt;

    use super::CursorMonitorTarget;

    /// EWMH `_NET_WM_STATE` 的添加/移除 action。
    const NET_WM_STATE_REMOVE: u32 = 0;
    const NET_WM_STATE_ADD: u32 = 1;

    pub fn set_window_opacity(window: &Window, opacity: f32) -> bool {
        if !super::x11_skip_taskbar_available(std::env::var("DISPLAY").ok().as_deref()) {
            return false;
        }
        let Ok(handle) = window.window_handle() else {
            return false;
        };
        let window_id: xproto::Window = match handle.as_raw() {
            RawWindowHandle::Xlib(handle) => match u32::try_from(handle.window) {
                Ok(id) => id,
                Err(_) => return false,
            },
            RawWindowHandle::Xcb(handle) => handle.window.get(),
            _ => return false,
        };
        let Ok((connection, _)) = x11rb::connect(None) else {
            return false;
        };
        let Some(atom) = intern(&connection, b"_NET_WM_WINDOW_OPACITY") else {
            return false;
        };
        if atom == 0 {
            return false;
        }
        let result = if opacity >= 0.999 {
            connection.delete_property(window_id, atom).is_ok()
        } else {
            let value = (f64::from(opacity.clamp(0.0, 1.0)) * f64::from(u32::MAX)).round() as u32;
            connection
                .change_property32(
                    PropMode::REPLACE,
                    window_id,
                    atom,
                    AtomEnum::CARDINAL,
                    &[value],
                )
                .is_ok()
        };
        let _ = connection.flush();
        result
    }

    pub fn query_cursor_monitor_target(
        event_loop: &ActiveEventLoop,
    ) -> Option<CursorMonitorTarget> {
        if std::env::var_os("DISPLAY").is_none() {
            return None;
        }
        let (conn, screen_num) = x11rb::connect(None).ok()?;
        let screen = conn.setup().roots.get(screen_num)?;
        let pointer = conn.query_pointer(screen.root).ok()?.reply().ok()?;
        let px = i32::from(pointer.root_x);
        let py = i32::from(pointer.root_y);
        let reply = conn.randr_get_monitors(screen.root, true).ok()?.reply().ok()?;
        let mut monitor_rect: Option<(f64, f64, f64, f64)> = None;
        let mut fallback: Option<(f64, f64, f64, f64)> = None;
        for m in &reply.monitors {
            let w = f64::from(m.width);
            let h = f64::from(m.height);
            if w <= 0.0 || h <= 0.0 {
                continue;
            }
            let r = (f64::from(m.x), f64::from(m.y), w, h);
            fallback.get_or_insert(r);
            if f64::from(px) >= r.0
                && f64::from(py) >= r.1
                && f64::from(px) < r.0 + r.2
                && f64::from(py) < r.1 + r.3
            {
                monitor_rect = Some(r);
                break;
            }
        }
        let (mx, my, mw, mh) = monitor_rect.or(fallback)?;
        let scale = event_loop
            .available_monitors()
            .find(|m| {
                let pos = m.position();
                let size = m.size();
                px >= pos.x
                    && py >= pos.y
                    && px < pos.x.saturating_add(size.width as i32)
                    && py < pos.y.saturating_add(size.height as i32)
            })
            .map(|m| m.scale_factor())
            .unwrap_or(1.0)
            .max(f64::EPSILON);
        Some(CursorMonitorTarget {
            cursor_logical: (f64::from(px) / scale, f64::from(py) / scale),
            work_logical: (mx / scale, my / scale, mw / scale, mh / scale),
            scale,
            physical_space: true,
        })
    }

    /// 给已创建窗口补 EWMH 任务栏隐藏状态。
    ///
    /// winit 0.30 的 X11 后端没有 skip-taskbar API，这里直接和窗口管理器
    /// 通信：先写 `_NET_WM_STATE` 属性（窗口尚未 map 时 WM 会在 MapRequest
    /// 读取），再向根窗口发标准 client message（已 map 的窗口由 WM 即时
    /// 应用）。两步都失败时静默返回，贴图仍可正常使用。
    pub fn set_skip_taskbar(window: &Window, skip: bool) {
        if !super::x11_skip_taskbar_available(std::env::var("DISPLAY").ok().as_deref()) {
            return;
        }
        let Ok(handle) = window.window_handle() else {
            return;
        };
        let window_id: xproto::Window = match handle.as_raw() {
            RawWindowHandle::Xlib(handle) => match u32::try_from(handle.window) {
                Ok(id) => id,
                Err(_) => return,
            },
            RawWindowHandle::Xcb(handle) => handle.window.get(),
            _ => return,
        };
        let Ok((connection, screen_num)) = x11rb::connect(None) else {
            return;
        };
        let Some(screen) = connection.setup().roots.get(screen_num) else {
            return;
        };
        let Some(net_wm_state) = intern(&connection, b"_NET_WM_STATE") else {
            return;
        };
        let Some(skip_taskbar) = intern(&connection, b"_NET_WM_STATE_SKIP_TASKBAR") else {
            return;
        };
        let Some(skip_pager) = intern(&connection, b"_NET_WM_STATE_SKIP_PAGER") else {
            return;
        };
        if net_wm_state == 0 || skip_taskbar == 0 {
            return;
        }

        let mut states = current_states(&connection, window_id, net_wm_state);
        if skip {
            for atom in [skip_taskbar, skip_pager] {
                if atom != 0 && !states.contains(&atom) {
                    states.push(atom);
                }
            }
        } else {
            states.retain(|atom| *atom != skip_taskbar && *atom != skip_pager);
        }
        let _ = connection.change_property32(
            PropMode::REPLACE,
            window_id,
            net_wm_state,
            AtomEnum::ATOM,
            &states,
        );

        // EWMH 客户端消息:data.l[0]=action, l[1]/l[2]=属性, l[3]=来源(1=普通应用)。
        let action = if skip {
            NET_WM_STATE_ADD
        } else {
            NET_WM_STATE_REMOVE
        };
        let event = ClientMessageEvent::new(
            32,
            window_id,
            net_wm_state,
            [action, skip_taskbar, skip_pager, 1, 0],
        );
        let _ = connection.send_event(
            false,
            screen.root,
            EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
            event,
        );
        let _ = connection.flush();
    }

    fn intern(connection: &impl Connection, name: &[u8]) -> Option<u32> {
        connection
            .intern_atom(false, name)
            .ok()?
            .reply()
            .ok()
            .map(|reply| reply.atom)
    }

    fn current_states(
        connection: &impl Connection,
        window_id: xproto::Window,
        net_wm_state: u32,
    ) -> Vec<u32> {
        connection
            .get_property(false, window_id, net_wm_state, AtomEnum::ATOM, 0, 1024)
            .ok()
            .and_then(|cookie| cookie.reply().ok())
            .and_then(|reply| reply.value32().map(|values| values.collect()))
            .unwrap_or_default()
    }
}

#[cfg(target_os = "macos")]
mod macos {
    use objc2_app_kit::{
        NSColor, NSEvent, NSScreen, NSView, NSWindowCollectionBehavior, NSWindowSharingType,
    };
    use objc2_foundation::MainThreadMarker;
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use winit::window::Window;

    use super::CursorMonitorTarget;

    pub fn apply_transparent_window(window: &Window) {
        let Ok(handle) = window.window_handle() else {
            return;
        };
        let RawWindowHandle::AppKit(appkit) = handle.as_raw() else {
            return;
        };
        // SAFETY: winit 在主线程持有 NSView；设置其所属 NSWindow 为透明背景。
        let view: &NSView = unsafe { &*(appkit.ns_view.as_ptr() as *const NSView) };
        let Some(ns_window) = view.window() else {
            return;
        };
        ns_window.setOpaque(false);
        ns_window.setBackgroundColor(Some(&NSColor::clearColor()));
        ns_window.setHasShadow(true);
        ns_window.invalidateShadow();
    }

    pub fn set_window_opacity(window: &Window, opacity: f32) -> bool {
        let Ok(handle) = window.window_handle() else {
            return false;
        };
        let RawWindowHandle::AppKit(appkit) = handle.as_raw() else {
            return false;
        };
        // SAFETY: winit 在主线程持有 NSView；仅设置其所属 NSWindow 的 alphaValue。
        let view: &NSView = unsafe { &*(appkit.ns_view.as_ptr() as *const NSView) };
        let Some(ns_window) = view.window() else {
            return false;
        };
        ns_window.setAlphaValue(f64::from(opacity));
        true
    }

    pub fn query_cursor_monitor_target() -> Option<CursorMonitorTarget> {
        let mtm = MainThreadMarker::new()?;
        let screens = NSScreen::screens(mtm).to_vec();
        let primary_height = screens
            .iter()
            .find(|s| {
                let f = s.frame();
                f.origin.x.abs() < 0.5 && f.origin.y.abs() < 0.5
            })
            .map(|s| s.frame().size.height)
            .or_else(|| NSScreen::mainScreen(mtm).map(|s| s.frame().size.height))
            .filter(|h| h.is_finite() && *h > 0.0)?;
        let mouse = NSEvent::mouseLocation();
        let screen = screens
            .iter()
            .find(|s| {
                let f = s.frame();
                mouse.x >= f.origin.x
                    && mouse.x < f.origin.x + f.size.width
                    && mouse.y >= f.origin.y
                    && mouse.y < f.origin.y + f.size.height
            })
            .cloned()
            .or_else(|| NSScreen::mainScreen(mtm))?;
        let visible = screen.visibleFrame();
        let scale = screen.backingScaleFactor().max(f64::EPSILON);
        let cursor_top_y = primary_height - mouse.y;
        let work_top_y = primary_height - (visible.origin.y + visible.size.height);
        Some(CursorMonitorTarget {
            cursor_logical: (mouse.x, cursor_top_y),
            work_logical: (
                visible.origin.x,
                work_top_y,
                visible.size.width,
                visible.size.height,
            ),
            scale,
            physical_space: false,
        })
    }

    pub fn set_content_protected(window: &Window, protected: bool) -> bool {
        let Ok(handle) = window.window_handle() else {
            return false;
        };
        let RawWindowHandle::AppKit(appkit) = handle.as_raw() else {
            return false;
        };
        // SAFETY: winit 在主线程持有 NSView；这里只读取其所属 NSWindow 并设置共享类型。
        let view: &NSView = unsafe { &*(appkit.ns_view.as_ptr() as *const NSView) };
        let Some(ns_window) = view.window() else {
            return false;
        };
        let sharing = if protected {
            NSWindowSharingType::None
        } else {
            NSWindowSharingType::ReadOnly
        };
        ns_window.setSharingType(sharing);
        true
    }

    /// AppKit 的 `CanJoinAllSpaces | FullScreenAuxiliary`：贴图跟随用户
    /// 切换空间，并且不因为进入全屏应用而消失。
    pub fn set_visible_on_all_workspaces(window: &Window, enabled: bool) {
        let Ok(handle) = window.window_handle() else {
            return;
        };
        let RawWindowHandle::AppKit(appkit) = handle.as_raw() else {
            return;
        };
        // SAFETY: winit 在主线程把 NSView 交给 AppKit 管理；这里只读取
        // 它的 window 并在主线程（winit 事件循环）设置 collectionBehavior。
        let view: &NSView = unsafe { &*(appkit.ns_view.as_ptr() as *const NSView) };
        let Some(ns_window) = view.window() else {
            return;
        };
        let mut behavior = ns_window.collectionBehavior();
        if enabled {
            behavior |= NSWindowCollectionBehavior::CanJoinAllSpaces;
            behavior |= NSWindowCollectionBehavior::FullScreenAuxiliary;
        } else {
            behavior &= !NSWindowCollectionBehavior::CanJoinAllSpaces;
            behavior &= !NSWindowCollectionBehavior::FullScreenAuxiliary;
        }
        ns_window.setCollectionBehavior(behavior);
    }

    /// 启用 macOS 无边框浮窗的原生柔和投影并刷新阴影缓存。
    pub fn apply_pin_shadow(window: &Window) {
        let Ok(handle) = window.window_handle() else {
            return;
        };
        let RawWindowHandle::AppKit(appkit) = handle.as_raw() else {
            return;
        };
        // SAFETY: winit 在主线程持有 NSView；这里只读取其所属 NSWindow 并开启窗口投影。
        let view: &NSView = unsafe { &*(appkit.ns_view.as_ptr() as *const NSView) };
        let Some(ns_window) = view.window() else {
            return;
        };
        ns_window.setHasShadow(true);
        ns_window.invalidateShadow();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wayland_detection_accepts_either_signal() {
        assert!(wayland_session(None, true));
        assert!(wayland_session(Some("wayland"), false));
        assert!(wayland_session(Some(" Wayland "), false));
        assert!(!wayland_session(Some("x11"), false));
        assert!(!wayland_session(None, false));
    }

    #[test]
    fn x11_skip_taskbar_requires_a_display() {
        assert!(x11_skip_taskbar_available(Some(":0")));
        assert!(x11_skip_taskbar_available(Some("host:10.0")));
        assert!(!x11_skip_taskbar_available(None));
        assert!(!x11_skip_taskbar_available(Some("  ")));
    }

    #[cfg(any(target_os = "windows", target_os = "macos"))]
    #[test]
    fn windows_and_macos_support_click_through() {
        assert!(click_through_supported());
        assert!(click_through_unsupported_reason().is_none());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_capability_follows_the_current_session() {
        // 测试进程通常没有 WAYLAND_DISPLAY；只断言两者一致，不在 X11 会话的
        // CI 上把 Wayland 行为写死。
        let wayland = wayland_session(
            std::env::var("XDG_SESSION_TYPE").ok().as_deref(),
            std::env::var_os("WAYLAND_DISPLAY").is_some(),
        );
        assert_eq!(click_through_supported(), !wayland);
    }

    #[test]
    fn content_protection_capability_matches_platform() {
        #[cfg(any(target_os = "windows", target_os = "macos"))]
        assert!(content_protection_supported());
        #[cfg(not(any(target_os = "windows", target_os = "macos")))]
        assert!(!content_protection_supported());
    }

    #[test]
    fn unsupported_reason_is_stable_when_capable() {
        // 与平台无关的契约：可用时没有原因文案，不可用时有非空说明。
        if click_through_supported() {
            assert!(click_through_unsupported_reason().is_none());
        } else {
            assert!(
                click_through_unsupported_reason().is_some_and(|reason| !reason.trim().is_empty())
            );
        }
    }

    #[test]
    fn heterogeneous_dpi_logical_to_physical_rect_preserves_secondary_monitor_origin() {
        let ((px, py), (pw, ph)) = logical_to_physical_rect((1150.0, 250.0), (200.0, 100.0), 2.0);
        assert_eq!((px, py), (2300, 500));
        assert_eq!((pw, ph), (400, 200));
        assert_eq!((px + (pw as i32) / 2, py + (ph as i32) / 2), (2500, 600));
    }
}
