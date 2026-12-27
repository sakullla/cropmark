use super::buffer::{crop_rgba, Frame};
use super::error::CaptureError;
use super::geometry::MonitorGeom;
use super::windows_list::ListedWindow;

#[cfg(any(target_os = "linux", test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinuxCaptureBackend {
    Portal,
    X11,
}

#[cfg(any(target_os = "linux", test))]
pub fn linux_capture_backend(wayland_display: Option<&str>) -> LinuxCaptureBackend {
    match wayland_display {
        Some(value) if !value.is_empty() => LinuxCaptureBackend::Portal,
        _ => LinuxCaptureBackend::X11,
    }
}

/// R1:连续抓取(长截图)是否可用。Wayland/portal 只有一次性截图能力,
/// 无法持续获取屏幕内容,在进入选区前明确失败而不是静默输出错误拼接。
#[cfg(any(target_os = "linux", test))]
pub fn scroll_capture_supported_for(backend: LinuxCaptureBackend) -> bool {
    backend == LinuxCaptureBackend::X11
}

/// 本次采集是否把系统指针画进结果。默认关闭,输出与现状一致。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CursorMode {
    Off,
    /// 仅当指针热点落在采集范围内时写入。
    WhenInside,
}

/// 指针合成结果。`Unavailable` 表示平台拿不到指针图像,调用方提示且仍交付画面。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CursorOutcome {
    NotRequested,
    Included,
    Outside,
    /// 平台自己画了指针(macOS 显示器路径的 showsCursor),不额外提示。
    Native,
    Unavailable,
}

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(windows)]
mod win;

/// macOS 屏幕录制权限状态(R23):触发前快速判定,首次请求给出过渡提示。
#[cfg(target_os = "macos")]
pub use macos::{screen_permission_state, ScreenPermissionState};

#[cfg(target_os = "linux")]
use linux as backend;
#[cfg(target_os = "macos")]
use macos as backend;
#[cfg(windows)]
use win as backend;
/// R7:单个顶层窗口的可截取快照(与窗口列表过滤同源),元素吸附 provider 消费。
#[cfg(windows)]
pub(crate) use win::selectable_window;

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
mod backend {
    use super::*;

    pub fn pointer_monitor() -> Result<MonitorGeom, CaptureError> {
        Err(CaptureError::unavailable(
            "error.capture.platform_no_interface",
        ))
    }

    pub fn capture_monitor(_monitor: &MonitorGeom) -> Result<Frame, CaptureError> {
        Err(CaptureError::unavailable(
            "error.capture.platform_no_interface",
        ))
    }

    pub fn capture_monitor_with_cursor(
        monitor: &MonitorGeom,
        _mode: CursorMode,
    ) -> Result<(Frame, CursorOutcome), CaptureError> {
        capture_monitor(monitor).map(|frame| (frame, CursorOutcome::NotRequested))
    }

    pub fn capture_display(
        monitor: &MonitorGeom,
        _siblings: &[MonitorGeom],
        mode: CursorMode,
    ) -> Result<(Frame, CursorOutcome), CaptureError> {
        capture_monitor_with_cursor(monitor, mode)
    }

    pub fn capture_window_with_cursor(
        id: &str,
        _mode: CursorMode,
    ) -> Result<(Frame, CursorOutcome), CaptureError> {
        capture_window(id).map(|frame| (frame, CursorOutcome::NotRequested))
    }

    pub fn capture_window_with_options(
        id: &str,
        mode: CursorMode,
        _include_shadow: bool,
    ) -> Result<(Frame, CursorOutcome), CaptureError> {
        capture_window_with_cursor(id, mode)
    }

    pub fn list_windows(_self_pid: u32) -> Result<Vec<ListedWindow>, CaptureError> {
        Err(CaptureError::unavailable(
            "error.capture.platform_no_window_list",
        ))
    }

    pub fn capture_window(_id: &str) -> Result<Frame, CaptureError> {
        Err(CaptureError::unavailable(
            "error.capture.platform_no_window_capture",
        ))
    }

    pub fn dismiss_tray_popup() {}

    pub fn tray_popup_visible() -> bool {
        false
    }

    /// R1:无平台连续抓取实现。
    pub fn scroll_capture_supported() -> bool {
        false
    }
}

pub fn pointer_monitor() -> Result<MonitorGeom, CaptureError> {
    backend::pointer_monitor()
}

/// 会话级连续采集上下文（R9）：供录屏与长截图复用底层连接/缓冲。
/// - Windows：复用 `ReusableGdiCapture` 的 HDC/HBITMAP/像素缓冲并直接裁剪目标矩形；
/// - Linux X11：复用 `X11CaptureSession` 持久连接与 XFixes 协商，零每帧重连开销；
/// - macOS / Linux Wayland Portal：回退单帧抓取并裁剪。
#[derive(Default)]
pub struct CaptureSession {
    #[cfg(windows)]
    gdi: Option<win::ReusableGdiCapture>,
    #[cfg(target_os = "linux")]
    x11: Option<linux::X11CaptureSession>,
}

impl CaptureSession {
    pub fn new() -> Self {
        Self::default()
    }

    /// 抓取指定显示器内 `(x, y, width, height)` 物理像素矩形。
    pub fn capture_region(
        &mut self,
        monitor: &MonitorGeom,
        x: u32,
        y: u32,
        width: u32,
        height: u32,
        mode: CursorMode,
    ) -> Result<(Frame, CursorOutcome), CaptureError> {
        if width == 0 || height == 0 {
            return Err(CaptureError::invalid_buffer("error.capture.buffer_empty"));
        }
        if x.saturating_add(width) > monitor.physical_width
            || y.saturating_add(height) > monitor.physical_height
        {
            return Err(CaptureError::api("error.capture.region_out_of_bounds"));
        }
        #[cfg(windows)]
        {
            let screen_x = monitor.physical_x.saturating_add(x as i32);
            let screen_y = monitor.physical_y.saturating_add(y as i32);
            let gdi = match self.gdi.as_mut() {
                Some(existing) => existing,
                None => {
                    let created = win::ReusableGdiCapture::new(width, height)?;
                    self.gdi.insert(created)
                }
            };
            let result = gdi.capture_rect(screen_x, screen_y, width, height, monitor.scale, mode);
            if result.is_err() {
                // 失败时丢弃旧 DC/位图句柄，下一帧自动重建（兼容显示模式切换/锁屏恢复）。
                self.gdi = None;
            }
            return result;
        }
        #[cfg(target_os = "linux")]
        {
            if linux_capture_backend(
                std::env::var("WAYLAND_DISPLAY")
                    .ok()
                    .filter(|value| !value.is_empty())
                    .as_deref(),
            ) == LinuxCaptureBackend::X11
            {
                let screen_x = monitor.physical_x.saturating_add(x as i32);
                let screen_y = monitor.physical_y.saturating_add(y as i32);
                let session = match self.x11.as_mut() {
                    Some(existing) => existing,
                    None => {
                        let created = linux::X11CaptureSession::connect()?;
                        self.x11.insert(created)
                    }
                };
                let result =
                    session.capture_rect(screen_x, screen_y, width, height, monitor.scale, mode);
                if result.is_err() {
                    self.x11 = None;
                }
                return result;
            }
        }
        #[allow(unreachable_code)]
        {
            let (full, outcome) = capture_monitor_with_cursor(monitor, mode)?;
            let cropped = crop_rgba(&full, x, y, width, height)?;
            Ok((cropped, outcome))
        }
    }
}

pub fn capture_monitor(monitor: &MonitorGeom) -> Result<Frame, CaptureError> {
    backend::capture_monitor(monitor)
}

pub fn capture_monitor_with_cursor(
    monitor: &MonitorGeom,
    mode: CursorMode,
) -> Result<(Frame, CursorOutcome), CaptureError> {
    backend::capture_monitor_with_cursor(monitor, mode)
}

/// 按显示器几何抓取指定屏(拼接与托盘「指定显示器」)。
/// macOS 按 SCK 帧匹配,不用指针所在屏。
pub fn capture_display(
    monitor: &MonitorGeom,
    siblings: &[MonitorGeom],
    mode: CursorMode,
) -> Result<(Frame, CursorOutcome), CaptureError> {
    backend::capture_display(monitor, siblings, mode)
}

pub fn list_windows(self_pid: u32) -> Result<Vec<ListedWindow>, CaptureError> {
    backend::list_windows(self_pid)
}

#[allow(dead_code)]
pub fn capture_window(id: &str) -> Result<Frame, CaptureError> {
    backend::capture_window(id)
}

#[allow(dead_code)]
pub fn capture_window_with_cursor(
    id: &str,
    mode: CursorMode,
) -> Result<(Frame, CursorOutcome), CaptureError> {
    capture_window_with_options(id, mode, true)
}

/// 抓取独立窗口并按 `include_shadow` 控制柔和外投影输出（macOS 走原生
/// `ignoreShadowsSingleWindow`，Windows/Linux 走透明画布柔和投影合成）。
pub fn capture_window_with_options(
    id: &str,
    mode: CursorMode,
    include_shadow: bool,
) -> Result<(Frame, CursorOutcome), CaptureError> {
    backend::capture_window_with_options(id, mode, include_shadow)
}

/// 窗口模式单次合并入口：macOS 仅执行一次 `SCShareableContent` 同时返回
/// 当前指针屏冻结帧、显示器几何、光标结果与全显示器可选窗口列表；其他平台顺序复用既有接口。
#[allow(dead_code)]
pub fn capture_pointer_screen_and_windows(
    self_pid: u32,
    mode: CursorMode,
) -> Result<(Frame, MonitorGeom, CursorOutcome, Vec<ListedWindow>), CaptureError> {
    #[cfg(target_os = "macos")]
    {
        macos::capture_pointer_screen_and_windows(self_pid, mode)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let windows = list_windows(self_pid)?;
        let monitor = pointer_monitor()?;
        let (frame, outcome) = capture_monitor_with_cursor(&monitor, mode)?;
        Ok((frame, monitor, outcome, windows))
    }
}

/// 多屏拼接时合并各屏的指针结果:画进任一屏就不提示;全都拿不到才降级。
pub fn merge_cursor_outcome(left: CursorOutcome, right: CursorOutcome) -> CursorOutcome {
    use CursorOutcome::*;
    match (left, right) {
        (Included, _) | (_, Included) => Included,
        (Native, _) | (_, Native) => Native,
        (Unavailable, _) | (_, Unavailable) => Unavailable,
        (Outside, _) | (_, Outside) => Outside,
        (NotRequested, NotRequested) => NotRequested,
    }
}

pub fn dismiss_tray_popup() {
    backend::dismiss_tray_popup();
}

pub fn tray_popup_visible() -> bool {
    backend::tray_popup_visible()
}

/// R1:长截图滚动会话可用的平台能力查询;不可用时入口操作前明确失败。
pub fn scroll_capture_supported() -> bool {
    backend::scroll_capture_supported()
}

pub fn self_pid() -> u32 {
    std::process::id()
}

pub fn enable_per_monitor_v2() {
    #[cfg(windows)]
    win::enable_per_monitor_v2();
}

/// Wayland 门户的整桌面帧。不可用或只覆盖单屏时由调用方明确失败。
#[cfg(target_os = "linux")]
pub fn capture_portal_desktop() -> Result<Frame, CaptureError> {
    linux::capture_portal_desktop()
}

/// 不支持 `zwlr_layer_shell_v1` 的 Wayland 会话:门户交互截图。会话层在
/// `native_overlay::linux_workspace_shell()` 判定为 Portal 后调用,拿到帧
/// 直接进入预览;与 `capture_portal_desktop` 同源,只是要求用户交互选区。
#[cfg(target_os = "linux")]
pub fn portal_interactive_screenshot() -> Result<Frame, CaptureError> {
    linux::portal_interactive_screenshot()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::windows_list::selectable_windows;

    #[test]
    fn platform_backend_cursor_merge_and_window_filtering() {
        assert_eq!(
            linux_capture_backend(Some("wayland-0")),
            LinuxCaptureBackend::Portal
        );
        assert_eq!(linux_capture_backend(None), LinuxCaptureBackend::X11);
        assert_eq!(linux_capture_backend(Some("")), LinuxCaptureBackend::X11);
        assert!(!scroll_capture_supported_for(LinuxCaptureBackend::Portal));
        assert!(scroll_capture_supported_for(LinuxCaptureBackend::X11));

        assert_eq!(
            merge_cursor_outcome(CursorOutcome::Outside, CursorOutcome::Included),
            CursorOutcome::Included
        );
        assert_eq!(
            merge_cursor_outcome(CursorOutcome::Unavailable, CursorOutcome::Outside),
            CursorOutcome::Unavailable
        );
        assert_eq!(
            merge_cursor_outcome(CursorOutcome::Native, CursorOutcome::Outside),
            CursorOutcome::Native
        );
        assert_eq!(
            merge_cursor_outcome(CursorOutcome::Included, CursorOutcome::Unavailable),
            CursorOutcome::Included
        );

        let win = |id: &str, pid: u32, app: &str, title: &str, w: u32, vis: bool, own: bool| {
            ListedWindow {
                id: id.into(),
                app_name: app.into(),
                title: title.into(),
                pid,
                x: 10,
                y: 20,
                width: w,
                height: 300,
                monitor_id: "m1".into(),
                monitor_label: "Display 1".into(),
                logical_bounds: None,
                visible: vis,
                owner_is_self: own,
            }
        };
        let filtered = selectable_windows(
            &[
                win("self", 42, "Cropmark", "Preview", 400, true, false),
                win("own", 99, "Cropmark", "Overlay", 400, true, true),
                win("hidden", 100, "App", "Hidden", 400, false, false),
                win("empty", 101, " ", " ", 400, true, false),
                win("zero", 102, "App", "Zero", 0, true, false),
                win("top", 200, "Notes", "Doc", 640, true, false),
                win("untitled", 201, "Finder", "  ", 500, true, false),
            ],
            42,
        );
        let ids: Vec<_> = filtered.iter().map(|w| w.id.as_str()).collect();
        assert_eq!(ids, ["top", "untitled"]);
        assert_eq!(filtered[0].display_name(), "Doc");
        assert_eq!(filtered[1].display_name(), "Finder");
        let serialized = serde_json::to_value(&filtered[0]).unwrap();
        assert_eq!(serialized["appName"], "Notes");
        assert!(serialized.get("logicalBounds").is_none());
    }
}
