//! Toast 的显示器工作区查询。
//!
//! R12 要求提示落在「光标所在显示器的工作区」右下角，而不是整块显示器：
//! macOS 的 Dock、Windows 的任务栏、X11 的面板都占用工作区之外的区域。
//! winit 只提供显示器全尺寸，因此这里按平台补上工作区：
//!
//! - macOS：`NSScreen.visibleFrame`（AppKit 左下原点，换回 winit 左上原点）。
//! - Windows：`GetCursorPos` + `MonitorFromPoint` + `GetMonitorInfoW.rcWork`。
//! - X11：`_NET_WORKAREA` 与 RandR 光标显示器求交；Wayland 无统一工作区，
//!   回退到 winit 显示器全尺寸。
//!
//! 所有返回值都是逻辑像素（与 winit `LogicalPosition` 一致）。纯几何换算
//! 单独成函数，便于在任意平台做单元测试。

use winit::event_loop::ActiveEventLoop;
use winit::window::Window;

/// 显示器工作区（逻辑像素，左上原点，Y 向下）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WorkArea {
    pub position: (f64, f64),
    pub size: (f64, f64),
}

/// 查询光标所在显示器的工作区。平台接口不可用时回退到当前窗口所在显示器
/// 的全尺寸，至少保证提示落在用户正在看的屏幕上。
pub fn cursor_work_area(window: &Window, event_loop: &ActiveEventLoop) -> Option<WorkArea> {
    let _ = event_loop;
    #[cfg(target_os = "macos")]
    let platform = macos::cursor_work_area();
    #[cfg(target_os = "windows")]
    let platform = windows::cursor_work_area(window, event_loop);
    #[cfg(target_os = "linux")]
    let platform = linux::cursor_work_area(window, event_loop);
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    let platform: Option<WorkArea> = None;

    platform.or_else(|| current_monitor_work_area(window))
}

/// 当前窗口所在显示器的全尺寸。用于平台工作区查询失败时的兜底。
fn current_monitor_work_area(window: &Window) -> Option<WorkArea> {
    let monitor = window.current_monitor()?;
    let scale = monitor.scale_factor().max(f64::EPSILON);
    let position = monitor.position().to_logical::<f64>(scale);
    let size = monitor.size().to_logical::<f64>(scale);
    Some(WorkArea {
        position: (position.x, position.y),
        size: (size.width, size.height),
    })
}

/// 把 AppKit 左下原点的矩形换成 winit 左上原点的逻辑矩形。
///
/// `primary_height` 是主显示器（AppKit 原点所在屏）的高度；AppKit 的全局
/// 坐标以主屏左下角为原点、Y 向上，而 winit 以主屏左上角为原点、Y 向下。
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
pub fn flip_rect_to_top_left(
    primary_height: f64,
    origin: (f64, f64),
    size: (f64, f64),
) -> WorkArea {
    if !primary_height.is_finite() || primary_height <= 0.0 {
        return WorkArea {
            position: origin,
            size,
        };
    }
    WorkArea {
        position: (origin.0, primary_height - (origin.1 + size.1)),
        size,
    }
}

/// 两个矩形的交集；没有重叠时返回 `None`。
///
/// X11 的 `_NET_WORKAREA` 覆盖整块虚拟屏幕，需要和光标所在 RandR 显示器
/// 求交，才能得到该显示器扣除面板后的工作区。
#[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
pub fn intersect(outer: WorkArea, inner: WorkArea) -> Option<WorkArea> {
    let left = outer.position.0.max(inner.position.0);
    let top = outer.position.1.max(inner.position.1);
    let right = (outer.position.0 + outer.size.0).min(inner.position.0 + inner.size.0);
    let bottom = (outer.position.1 + outer.size.1).min(inner.position.1 + inner.size.1);
    let width = right - left;
    let height = bottom - top;
    if width > 0.0 && height > 0.0 {
        Some(WorkArea {
            position: (left, top),
            size: (width, height),
        })
    } else {
        None
    }
}

#[cfg(target_os = "macos")]
mod macos {
    use objc2_app_kit::{NSEvent, NSScreen};
    use objc2_foundation::{MainThreadMarker, NSPoint, NSRect};

    use super::{flip_rect_to_top_left, WorkArea};

    pub fn cursor_work_area() -> Option<WorkArea> {
        let mtm = MainThreadMarker::new()?;
        let screens = NSScreen::screens(mtm).to_vec();
        let primary_height = screens
            .iter()
            .find(|screen| is_primary(screen.frame()))
            .map(|screen| screen.frame().size.height)
            .or_else(|| NSScreen::mainScreen(mtm).map(|screen| screen.frame().size.height))
            .filter(|height| height.is_finite() && *height > 0.0)?;

        let mouse = NSEvent::mouseLocation();
        let screen = screens
            .iter()
            .find(|screen| contains(screen.frame(), mouse))
            .cloned()
            .or_else(|| NSScreen::mainScreen(mtm))?;
        let visible = screen.visibleFrame();
        Some(flip_rect_to_top_left(
            primary_height,
            (visible.origin.x, visible.origin.y),
            (visible.size.width, visible.size.height),
        ))
    }

    fn is_primary(frame: NSRect) -> bool {
        frame.origin.x.abs() < 0.5 && frame.origin.y.abs() < 0.5
    }

    fn contains(frame: NSRect, point: NSPoint) -> bool {
        point.x >= frame.origin.x
            && point.x < frame.origin.x + frame.size.width
            && point.y >= frame.origin.y
            && point.y < frame.origin.y + frame.size.height
    }
}

#[cfg(target_os = "windows")]
mod windows {
    use ::windows::Win32::Foundation::POINT;
    use ::windows::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    };
    use ::windows::Win32::UI::WindowsAndMessaging::GetCursorPos;
    use winit::event_loop::ActiveEventLoop;
    use winit::window::Window;

    use super::WorkArea;

    pub fn cursor_work_area(window: &Window, event_loop: &ActiveEventLoop) -> Option<WorkArea> {
        let mut point = POINT::default();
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
            let scale = monitor_scale_at(event_loop, point)
                .unwrap_or_else(|| window.scale_factor())
                .max(f64::EPSILON);
            Some(WorkArea {
                position: (f64::from(rect.left) / scale, f64::from(rect.top) / scale),
                size: (
                    f64::from(rect.right - rect.left) / scale,
                    f64::from(rect.bottom - rect.top) / scale,
                ),
            })
        }
    }

    fn monitor_scale_at(event_loop: &ActiveEventLoop, point: POINT) -> Option<f64> {
        event_loop
            .available_monitors()
            .find(|monitor| {
                let position = monitor.position();
                let size = monitor.size();
                point.x >= position.x
                    && point.y >= position.y
                    && point.x < position.x.saturating_add(size.width as i32)
                    && point.y < position.y.saturating_add(size.height as i32)
            })
            .map(|monitor| monitor.scale_factor())
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use winit::event_loop::ActiveEventLoop;
    use winit::window::Window;
    use x11rb::connection::Connection;
    use x11rb::protocol::randr::ConnectionExt as RandrExt;
    use x11rb::protocol::xproto::{self, ConnectionExt as XprotoExt};

    use super::{intersect, WorkArea};

    pub fn cursor_work_area(window: &Window, event_loop: &ActiveEventLoop) -> Option<WorkArea> {
        // 纯 Wayland 会话没有 X11 根窗口与 _NET_WORKAREA；回退到 winit 全尺寸。
        if std::env::var_os("DISPLAY").is_none() {
            return None;
        }
        let (connection, screen_num) = x11rb::connect(None).ok()?;
        let screen = connection.setup().roots.get(screen_num)?;
        let pointer = connection.query_pointer(screen.root).ok()?.reply().ok()?;
        let pointer_x = i32::from(pointer.root_x);
        let pointer_y = i32::from(pointer.root_y);

        let monitor = cursor_monitor(&connection, screen.root, pointer_x, pointer_y)?;
        let work_area = net_work_area(&connection, screen.root)
            .and_then(|work| intersect(work, monitor))
            .unwrap_or(monitor);

        let scale = monitor_scale_at(event_loop, pointer_x, pointer_y)
            .unwrap_or_else(|| window.scale_factor())
            .max(f64::EPSILON);
        Some(WorkArea {
            position: (work_area.position.0 / scale, work_area.position.1 / scale),
            size: (work_area.size.0 / scale, work_area.size.1 / scale),
        })
    }

    /// 光标所在 RandR 显示器的像素矩形（未扣除面板）。
    fn cursor_monitor(
        connection: &impl Connection,
        root: xproto::Window,
        pointer_x: i32,
        pointer_y: i32,
    ) -> Option<WorkArea> {
        let reply = connection
            .randr_get_monitors(root, true)
            .ok()?
            .reply()
            .ok()?;
        let mut fallback = None;
        let mut cursor = None;
        for monitor in &reply.monitors {
            let width = f64::from(monitor.width);
            let height = f64::from(monitor.height);
            if width <= 0.0 || height <= 0.0 {
                continue;
            }
            let area = WorkArea {
                position: (f64::from(monitor.x), f64::from(monitor.y)),
                size: (width, height),
            };
            fallback.get_or_insert(area);
            if f64::from(pointer_x) >= area.position.0
                && f64::from(pointer_y) >= area.position.1
                && f64::from(pointer_x) < area.position.0 + width
                && f64::from(pointer_y) < area.position.1 + height
            {
                cursor = Some(area);
                break;
            }
        }
        cursor.or(fallback)
    }

    /// 根窗口 `_NET_WORKAREA`（像素）。每个桌面一个矩形，取第一个。
    fn net_work_area(connection: &impl Connection, root: xproto::Window) -> Option<WorkArea> {
        let atom = connection
            .intern_atom(false, b"_NET_WORKAREA")
            .ok()?
            .reply()
            .ok()?
            .atom;
        if atom == 0 {
            return None;
        }
        let reply = connection
            .get_property(false, root, atom, xproto::AtomEnum::CARDINAL, 0, 4)
            .ok()?
            .reply()
            .ok()?;
        if reply.type_ == xproto::Atom::from(xproto::AtomEnum::NONE) {
            return None;
        }
        let mut values = reply.value32().into_iter().flatten();
        let x = f64::from(values.next()?);
        let y = f64::from(values.next()?);
        let width = f64::from(values.next()?);
        let height = f64::from(values.next()?);
        (width > 0.0 && height > 0.0).then_some(WorkArea {
            position: (x, y),
            size: (width, height),
        })
    }

    fn monitor_scale_at(event_loop: &ActiveEventLoop, x: i32, y: i32) -> Option<f64> {
        event_loop
            .available_monitors()
            .find(|monitor| {
                let position = monitor.position();
                let size = monitor.size();
                x >= position.x
                    && y >= position.y
                    && x < position.x.saturating_add(size.width as i32)
                    && y < position.y.saturating_add(size.height as i32)
            })
            .map(|monitor| monitor.scale_factor())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn appkit_rect_flips_into_winit_coordinates() {
        // 主屏 1080 高；底部 Dock 让可见区从 y=72 开始、高 1008。
        assert_eq!(
            flip_rect_to_top_left(1080.0, (0.0, 72.0), (1920.0, 1008.0)),
            WorkArea {
                position: (0.0, 0.0),
                size: (1920.0, 1008.0),
            }
        );
        // 顶部菜单栏：可见区高 1055，翻到 winit 后从 y=25 开始。
        assert_eq!(
            flip_rect_to_top_left(1080.0, (0.0, 0.0), (1920.0, 1055.0)),
            WorkArea {
                position: (0.0, 25.0),
                size: (1920.0, 1055.0),
            }
        );
        // 副屏在主屏左侧，AppKit 原点为负。
        assert_eq!(
            flip_rect_to_top_left(1080.0, (-1920.0, 0.0), (1920.0, 1055.0)),
            WorkArea {
                position: (-1920.0, 25.0),
                size: (1920.0, 1055.0),
            }
        );
    }

    #[test]
    fn invalid_primary_height_keeps_rect_unchanged() {
        let area = flip_rect_to_top_left(0.0, (10.0, 20.0), (800.0, 600.0));
        assert_eq!(area.position, (10.0, 20.0));
        assert_eq!(area.size, (800.0, 600.0));
    }

    #[test]
    fn work_area_intersection_excludes_panels() {
        // 整块屏幕 1920×1080，右侧 80px 面板 + 底部 40px 任务栏。
        let monitor = WorkArea {
            position: (0.0, 0.0),
            size: (1920.0, 1080.0),
        };
        let net_work_area = WorkArea {
            position: (0.0, 0.0),
            size: (1840.0, 1040.0),
        };
        assert_eq!(
            intersect(net_work_area, monitor),
            Some(WorkArea {
                position: (0.0, 0.0),
                size: (1840.0, 1040.0),
            })
        );
        // 第二块显示器在右侧时，整屏工作区与显示器求交只保留该屏部分。
        let right_monitor = WorkArea {
            position: (1920.0, 0.0),
            size: (1920.0, 1080.0),
        };
        let right_work_area = WorkArea {
            position: (1920.0, 0.0),
            size: (1840.0, 1040.0),
        };
        assert_eq!(
            intersect(right_work_area, right_monitor),
            Some(right_work_area)
        );
        // 完全分离的显示器没有交集。
        let other = WorkArea {
            position: (-1920.0, 0.0),
            size: (1920.0, 1080.0),
        };
        assert_eq!(intersect(net_work_area, other), None);
    }
}
