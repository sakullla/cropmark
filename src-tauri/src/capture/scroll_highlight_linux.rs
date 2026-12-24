//! Linux 长截图进行时留在屏幕上的范围框（X11 独立四边外框）。
//!
//! X11 下用 `x11rb` 创建 4 条 3px 宽的独立 `override_redirect` 细边窗口，
//! 紧贴在长截图捕获区域外缘：
//! - 区域内部天然完全中空，滚轮与点击直接穿透到底层内容窗口，无需 XShape；
//! - 四条边全部落在捕获矩形外侧，不污染屏幕抓取与长图拼接成片；
//! - Wayland 会话或无 `$DISPLAY` 时安全降级为 no-op 返回 `None`。

use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::Arc;
use std::time::Duration;

use x11rb::connection::Connection;
use x11rb::protocol::xproto::{
    self, AtomEnum, ConfigureWindowAux, ConnectionExt as XprotoExt, CreateWindowAux, PropMode,
    StackMode, WindowClass,
};
use x11rb::protocol::xtest::ConnectionExt as XtestExt;
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as WrapperExt;
use x11rb::{COPY_DEPTH_FROM_PARENT, COPY_FROM_PARENT};

use super::CaptureAxis;
use crate::capture::geometry::MonitorGeom;
use crate::capture::session::RegionSelection;

static AXIS: AtomicU8 = AtomicU8::new(0);
static AUTO_SCROLL_ARMED: AtomicBool = AtomicBool::new(false);
static AUTO_SCROLL_ENABLED: AtomicBool = AtomicBool::new(true);
static SCROLL_PAUSED: AtomicBool = AtomicBool::new(false);
static XTEST_AVAILABLE: AtomicBool = AtomicBool::new(false);

pub(crate) fn arm_auto_scroll() {
    AUTO_SCROLL_ARMED.store(true, Ordering::SeqCst);
}

pub(crate) fn set_auto_scroll_enabled(enabled: bool) {
    AUTO_SCROLL_ENABLED.store(enabled, Ordering::SeqCst);
}

pub(crate) fn set_paused(paused: bool) {
    SCROLL_PAUSED.store(paused, Ordering::SeqCst);
}

pub(crate) fn auto_scroll_supported() -> bool {
    XTEST_AVAILABLE.load(Ordering::SeqCst)
}

pub(crate) fn auto_scroll_fallback_notice() -> Option<&'static str> {
    if auto_scroll_supported() {
        None
    } else {
        Some("scroll.auto_scroll.linux_unavailable")
    }
}

pub(crate) fn take_wheel_start_request() -> Option<CaptureAxis> {
    None
}

fn x11_wheel_button(axis: CaptureAxis) -> u8 {
    match axis {
        CaptureAxis::Vertical => 5,
        CaptureAxis::Horizontal => 7,
    }
}

/// 边框厚度（物理像素），与 Windows / macOS 范围框视觉一致。
const BORDER_PX: i32 = 3;
/// 强调蓝色（#3154E8），与 Windows/macOS 范围框主色一致。
const HIGHLIGHT_RGB: (u8, u8, u8) = (0x31, 0x54, 0xE8);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct BarRect {
    x: i32,
    y: i32,
    width: u32,
    height: u32,
}

/// 计算紧贴捕获区外侧的四条独立边框矩形（上、下、左、右），钳制在显示器范围内。
/// 某边与显示器边缘重合无外扩空间时返回 `None`，确保边框绝不侵入捕获区域内部。
fn border_bars(monitor: &MonitorGeom, region: &RegionSelection, thickness: i32) -> [Option<BarRect>; 4] {
    let t = thickness.max(1);
    let mon_x = monitor.physical_x;
    let mon_y = monitor.physical_y;
    let mon_r = mon_x.saturating_add(monitor.physical_width as i32);
    let mon_b = mon_y.saturating_add(monitor.physical_height as i32);

    let rx = mon_x.saturating_add(region.x as i32);
    let ry = mon_y.saturating_add(region.y as i32);
    let rw = region.width as i32;
    let rh = region.height as i32;
    let rr = rx.saturating_add(rw);
    let rb = ry.saturating_add(rh);

    let clamp_bar = |x0: i32, y0: i32, x1: i32, y1: i32| -> Option<BarRect> {
        let cx0 = x0.clamp(mon_x, mon_r);
        let cy0 = y0.clamp(mon_y, mon_b);
        let cx1 = x1.clamp(mon_x, mon_r);
        let cy1 = y1.clamp(mon_y, mon_b);
        let w = cx1.saturating_sub(cx0);
        let h = cy1.saturating_sub(cy0);
        if w > 0 && h > 0 {
            Some(BarRect {
                x: cx0,
                y: cy0,
                width: w as u32,
                height: h as u32,
            })
        } else {
            None
        }
    };

    [
        // 上边（横向覆盖左右外扩角）
        clamp_bar(rx - t, ry - t, rr + t, ry),
        // 下边（横向覆盖左右外扩角）
        clamp_bar(rx - t, rb, rr + t, rb + t),
        // 左边
        clamp_bar(rx - t, ry, rx, rb),
        // 右边
        clamp_bar(rr, ry, rr + t, rb),
    ]
}

fn pack_accent_pixel(conn: &RustConnection, screen_num: usize) -> u32 {
    let Some(screen) = conn.setup().roots.get(screen_num) else {
        return (u32::from(HIGHLIGHT_RGB.0) << 16)
            | (u32::from(HIGHLIGHT_RGB.1) << 8)
            | u32::from(HIGHLIGHT_RGB.2);
    };
    for depth in &screen.allowed_depths {
        if let Some(visual) = depth
            .visuals
            .iter()
            .find(|visual| visual.visual_id == screen.root_visual)
        {
            if visual.red_mask != 0 && visual.green_mask != 0 && visual.blue_mask != 0 {
                let pack = |channel: u8, mask: u32| -> u32 {
                    let shift = mask.trailing_zeros();
                    let bits = mask.count_ones();
                    let max_val = (1u32 << bits) - 1;
                    let scaled = (u32::from(channel) * max_val + 127) / 255;
                    (scaled << shift) & mask
                };
                return pack(HIGHLIGHT_RGB.0, visual.red_mask)
                    | pack(HIGHLIGHT_RGB.1, visual.green_mask)
                    | pack(HIGHLIGHT_RGB.2, visual.blue_mask);
            }
        }
    }
    (u32::from(HIGHLIGHT_RGB.0) << 16)
        | (u32::from(HIGHLIGHT_RGB.1) << 8)
        | u32::from(HIGHLIGHT_RGB.2)
}

fn intern_atom(conn: &RustConnection, name: &[u8]) -> Option<u32> {
    conn.intern_atom(false, name)
        .ok()?
        .reply()
        .ok()
        .map(|reply| reply.atom)
        .filter(|&atom| atom != 0)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AutoScrollStep {
    Skip,
    WheelInPlace,
    WarpWheelAndRestore {
        target: (i16, i16),
        restore: (i16, i16),
    },
}

/// 规划 Linux X11 自动滚动单步动作：
/// - 鼠标按键按下或指针悬停在 Cropmark 自身窗口（如长截图控制卡）上方时跳过，绝不与用户抢光标；
/// - 指针已在捕获区内时原地发滚轮；
/// - 指针在捕获区外时瞬移到捕获区中心发滚轮，并立即还原至原坐标。
fn plan_auto_scroll_step(
    pointer: (i16, i16),
    buttons_down: bool,
    over_own_window: bool,
    region: (i32, i32, i32, i32),
) -> AutoScrollStep {
    if buttons_down || over_own_window {
        return AutoScrollStep::Skip;
    }
    let (rx, ry, rw, rh) = region;
    let px = i32::from(pointer.0);
    let py = i32::from(pointer.1);
    let inside =
        px >= rx && px < rx.saturating_add(rw) && py >= ry && py < ry.saturating_add(rh);
    if inside {
        AutoScrollStep::WheelInPlace
    } else {
        let center_x = rx
            .saturating_add(rw / 2)
            .clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;
        let center_y = ry
            .saturating_add(rh / 2)
            .clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;
        AutoScrollStep::WarpWheelAndRestore {
            target: (center_x, center_y),
            restore: pointer,
        }
    }
}

fn pointer_window_belongs_to_us(
    conn: &RustConnection,
    root: xproto::Window,
    net_wm_pid: Option<u32>,
    own_pid: u32,
) -> bool {
    let Some(pid_atom) = net_wm_pid else {
        return false;
    };
    let mut win = root;
    for _ in 0..8 {
        let Some(reply) = conn.query_pointer(win).ok().and_then(|c| c.reply().ok()) else {
            break;
        };
        let child = reply.child;
        if child == 0 || child == win {
            break;
        }
        if let Some(prop) = conn
            .get_property(false, child, pid_atom, AtomEnum::CARDINAL, 0, 1)
            .ok()
            .and_then(|c| c.reply().ok())
        {
            if prop.value32().and_then(|mut v| v.next()) == Some(own_pid) {
                return true;
            }
        }
        win = child;
    }
    false
}

pub(crate) struct Guard {
    conn: RustConnection,
    windows: Vec<xproto::Window>,
    closed: Arc<AtomicBool>,
    auto_thread: Option<std::thread::JoinHandle<()>>,
}

impl Guard {
    pub(crate) fn open(
        monitor: &MonitorGeom,
        region: &RegionSelection,
        axis: CaptureAxis,
    ) -> Option<Self> {
        AXIS.store(axis.as_u8(), Ordering::SeqCst);
        AUTO_SCROLL_ARMED.store(false, Ordering::SeqCst);
        SCROLL_PAUSED.store(false, Ordering::SeqCst);
        XTEST_AVAILABLE.store(false, Ordering::SeqCst);
        // Wayland 会话不走 X11 覆盖层（XWayland 下 override-redirect 无法定位到真实顶层坐标）。
        if crate::platform::window_effects::wayland_session(
            std::env::var("XDG_SESSION_TYPE").ok().as_deref(),
            std::env::var_os("WAYLAND_DISPLAY").is_some(),
        ) {
            return None;
        }
        if !crate::platform::window_effects::x11_skip_taskbar_available(
            std::env::var("DISPLAY").ok().as_deref(),
        ) {
            return None;
        }
        let (conn, screen_num) = x11rb::connect(None).ok()?;
        let root = conn.setup().roots.get(screen_num)?.root;
        let xtest_ok = conn
            .query_extension(b"XTEST")
            .ok()
            .and_then(|c| c.reply().ok())
            .is_some_and(|ext| ext.present);
        XTEST_AVAILABLE.store(xtest_ok, Ordering::SeqCst);
        let pixel = pack_accent_pixel(&conn, screen_num);
        let net_wm_state = intern_atom(&conn, b"_NET_WM_STATE");
        let state_atoms: Vec<u32> = [
            intern_atom(&conn, b"_NET_WM_STATE_ABOVE"),
            intern_atom(&conn, b"_NET_WM_STATE_SKIP_TASKBAR"),
            intern_atom(&conn, b"_NET_WM_STATE_SKIP_PAGER"),
        ]
        .into_iter()
        .flatten()
        .collect();

        let thickness = ((BORDER_PX as f64) * monitor.scale.max(1.0)).round() as i32;
        let bars = border_bars(monitor, region, thickness);
        let mut windows = Vec::with_capacity(4);
        let aux = CreateWindowAux::new()
            .background_pixel(pixel)
            .override_redirect(1);

        for bar in bars.into_iter().flatten() {
            let Ok(win) = conn.generate_id() else {
                continue;
            };
            let Ok(x) = i16::try_from(bar.x) else {
                continue;
            };
            let Ok(y) = i16::try_from(bar.y) else {
                continue;
            };
            let Ok(w) = u16::try_from(bar.width) else {
                continue;
            };
            let Ok(h) = u16::try_from(bar.height) else {
                continue;
            };
            if conn
                .create_window(
                    COPY_DEPTH_FROM_PARENT,
                    win,
                    root,
                    x,
                    y,
                    w,
                    h,
                    0,
                    WindowClass::INPUT_OUTPUT,
                    COPY_FROM_PARENT,
                    &aux,
                )
                .is_err()
            {
                continue;
            }
            if let Some(atom) = net_wm_state {
                if !state_atoms.is_empty() {
                    let _ = conn.change_property32(
                        PropMode::REPLACE,
                        win,
                        atom,
                        AtomEnum::ATOM,
                        &state_atoms,
                    );
                }
            }
            if conn.map_window(win).is_ok() {
                windows.push(win);
            } else {
                let _ = conn.destroy_window(win);
            }
        }
        if windows.is_empty() {
            return None;
        }
        let _ = conn.flush();
        let closed = Arc::new(AtomicBool::new(false));
        let auto_thread = if xtest_ok {
            let stop = Arc::clone(&closed);
            let rx = monitor.physical_x.saturating_add(region.x as i32);
            let ry = monitor.physical_y.saturating_add(region.y as i32);
            let rw = region.width as i32;
            let rh = region.height as i32;
            std::thread::Builder::new()
                .name("cropmark-scroll-auto".into())
                .spawn(move || {
                    let Ok((xconn, xscreen)) = x11rb::connect(None) else {
                        return;
                    };
                    let Some(xroot) = xconn.setup().roots.get(xscreen).map(|s| s.root) else {
                        return;
                    };
                    let net_wm_pid = intern_atom(&xconn, b"_NET_WM_PID");
                    let own_pid = std::process::id();
                    while !stop.load(Ordering::SeqCst) {
                        std::thread::sleep(Duration::from_millis(400));
                        if stop.load(Ordering::SeqCst) {
                            break;
                        }
                        if !(AUTO_SCROLL_ARMED.load(Ordering::SeqCst)
                            && AUTO_SCROLL_ENABLED.load(Ordering::SeqCst)
                            && !SCROLL_PAUSED.load(Ordering::SeqCst))
                        {
                            continue;
                        }
                        let Some(ptr) = xconn
                            .query_pointer(xroot)
                            .ok()
                            .and_then(|c| c.reply().ok())
                        else {
                            continue;
                        };
                        let buttons_down = u16::from(ptr.mask) & 0x0700 != 0;
                        let over_own =
                            pointer_window_belongs_to_us(&xconn, xroot, net_wm_pid, own_pid);
                        let step = plan_auto_scroll_step(
                            (ptr.root_x, ptr.root_y),
                            buttons_down,
                            over_own,
                            (rx, ry, rw, rh),
                        );
                        let button = x11_wheel_button(CaptureAxis::from_u8(
                            AXIS.load(Ordering::SeqCst),
                        ));
                        match step {
                            AutoScrollStep::Skip => continue,
                            AutoScrollStep::WheelInPlace => {
                                let _ = xconn.xtest_fake_input(
                                    xproto::BUTTON_PRESS_EVENT,
                                    button,
                                    0,
                                    xroot,
                                    0,
                                    0,
                                    0,
                                );
                                let _ = xconn.xtest_fake_input(
                                    xproto::BUTTON_RELEASE_EVENT,
                                    button,
                                    0,
                                    xroot,
                                    0,
                                    0,
                                    0,
                                );
                                let _ = xconn.flush();
                            }
                            AutoScrollStep::WarpWheelAndRestore { target, restore } => {
                                let _ = xconn.xtest_fake_input(
                                    xproto::MOTION_NOTIFY_EVENT,
                                    0,
                                    0,
                                    xroot,
                                    target.0,
                                    target.1,
                                    0,
                                );
                                let _ = xconn.xtest_fake_input(
                                    xproto::BUTTON_PRESS_EVENT,
                                    button,
                                    0,
                                    xroot,
                                    0,
                                    0,
                                    0,
                                );
                                let _ = xconn.xtest_fake_input(
                                    xproto::BUTTON_RELEASE_EVENT,
                                    button,
                                    0,
                                    xroot,
                                    0,
                                    0,
                                    0,
                                );
                                let _ = xconn.xtest_fake_input(
                                    xproto::MOTION_NOTIFY_EVENT,
                                    0,
                                    0,
                                    xroot,
                                    restore.0,
                                    restore.1,
                                    0,
                                );
                                let _ = xconn.flush();
                            }
                        }
                    }
                })
                .ok()
        } else {
            None
        };
        Some(Self {
            conn,
            windows,
            closed,
            auto_thread,
        })
    }

    pub(crate) fn set_axis(&self, axis: CaptureAxis) {
        AXIS.store(axis.as_u8(), Ordering::SeqCst);
    }

    pub(crate) fn update(&self, _stitched_length: u32) {
        let raise = ConfigureWindowAux::new().stack_mode(StackMode::ABOVE);
        for &win in &self.windows {
            let _ = self.conn.configure_window(win, &raise);
        }
        let _ = self.conn.flush();
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        self.closed.store(true, Ordering::SeqCst);
        if let Some(handle) = self.auto_thread.take() {
            let _ = handle.join();
        }
        for win in self.windows.drain(..) {
            let _ = self.conn.destroy_window(win);
        }
        let _ = self.conn.flush();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn four_border_bars_stay_strictly_outside_the_capture_region() {
        let monitor = MonitorGeom::from_physical("x11", 100, 50, 1920, 1080, 1.0);
        let region = RegionSelection {
            x: 200,
            y: 120,
            width: 500,
            height: 400,
        };
        let bars = border_bars(&monitor, &region, 3);
        let [Some(top), Some(bottom), Some(left), Some(right)] = bars else {
            panic!("expected all four bars for interior region: {bars:?}");
        };
        assert_eq!(
            top,
            BarRect {
                x: 297,
                y: 167,
                width: 506,
                height: 3
            }
        );
        assert_eq!(
            bottom,
            BarRect {
                x: 297,
                y: 570,
                width: 506,
                height: 3
            }
        );
        assert_eq!(
            left,
            BarRect {
                x: 297,
                y: 170,
                width: 3,
                height: 400
            }
        );
        assert_eq!(
            right,
            BarRect {
                x: 800,
                y: 170,
                width: 3,
                height: 400
            }
        );
    }

    #[test]
    fn edge_flush_sides_omit_bars_instead_of_entering_capture_region() {
        let monitor = MonitorGeom::from_physical("x11", 0, 0, 800, 600, 1.0);
        let region = RegionSelection {
            x: 0,
            y: 0,
            width: 800,
            height: 600,
        };
        let bars = border_bars(&monitor, &region, 3);
        assert!(bars.iter().all(Option::is_none));
    }

    #[test]
    fn auto_scroll_skips_own_hud_and_restores_pointer_when_outside_region() {
        let region = (100, 100, 400, 300);
        assert_eq!(
            plan_auto_scroll_step((560, 200), false, true, region),
            AutoScrollStep::Skip
        );
        assert_eq!(
            plan_auto_scroll_step((250, 200), true, false, region),
            AutoScrollStep::Skip
        );
        assert_eq!(
            plan_auto_scroll_step((250, 200), false, false, region),
            AutoScrollStep::WheelInPlace
        );
        assert_eq!(
            plan_auto_scroll_step((620, 480), false, false, region),
            AutoScrollStep::WarpWheelAndRestore {
                target: (300, 250),
                restore: (620, 480),
            }
        );
    }
}
