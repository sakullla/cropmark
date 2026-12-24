//! Linux 区域选区壳(X11):override-redirect 全屏窗 + MIT-SHM/XPutImage 呈现。
//!
//! 交互语义全部由平台无关选区引擎(`capture::selection`)决定;本壳只把
//! 鼠标(左/右/移动)与键盘(方向键/Shift/Enter/Esc/C)事件以物理像素坐标
//! 喂给引擎,并把引擎的合成位图 present 到屏幕(ADR-001/006)。右键=菜单、
//! Esc=取消;Enter 确认;操作条/菜单动作经 `RegionOutcome` 交回会话层分发,
//! 与 `shell/windows.rs` 同构(ShellHooks 零 WebView 依赖模式)。
//!
//! 呈现:优先 MIT-SHM 共享内存段(探测扩展 + `ShmAttach` 校验,失败静默
//! 回退),否则按行分带的 XPutImage 经 socket 传输(每带 ≤1MiB,适配保守的
//! max-request-length)。像素打包按根视觉的 R/G/B 掩码与服务器字节序生成,
//! 常见 LSBFirst + {R<<16,G<<8,B} 布局等价于 Windows 壳的 BGRA 呈现缓冲。
//!
//! 光标提示(ADR-5/ADR-1):引擎 `cursor_for` 的提示经 "cursor" 字体字形
//! (`XCreateFontCursor` 语义:source=glyph、mask=glyph+1)映射为 fleur/resize
//! 箭头/默认指针;Crosshair 使用 pixmap 双色十字(浅芯深描边、热点镂空),不把
//! 单色 `XC_CROSSHAIR` 当作浅色底上的唯一指示。输入事件后按提示变化切换
//! (窗口属性等价 XDefineCursor;活动抓取另经 `ChangeActivePointerGrab` 立即
//! 换光标)。字体或单个字形不可用时该提示退回服务器默认指针;Crosshair
//! pixmap 失败则用更小的双色位图,仍不回退单色字形。不阻断选择/确认/取消。
//!
//! 键盘:keycode→keysym 用核心协议 GetKeyboardMapping 的第 0 列(无修饰
//! 键位),方向键/Enter/Esc/C 与布局无关;Shift 状态取事件 state 的
//! KeyButMask::SHIFT 位,与 windows.rs 的 VK_SHIFT 跟踪同义。
//!
//! 文本输入(R21):Xlib 侧独立连接(链接 libX11,CI/构建依赖已含 libx11-dev)
//! 上开 XIM(`XOpenIM`/`XCreateIC`,XIMPreeditNothing|XIMStatusNothing),按键经
//! `XFilterEvent` 转发给 IM、IM 回放/提交经 `XInternalConnectionNumbers` +
//! `XProcessInternalConnection` 取回后用 `Xutf8LookupString` 读出;
//! `XOpenDisplay`/`XOpenIM` 失败时只失去 IME,ASCII 直输仍走核心键盘映射的
//! keysym→字符回退,选择/确认/取消不受影响。
//!
//! 接线说明:经 `capture/native_overlay.rs` 的 `#[path]` 分发挂入编译
//! (ADR-008)。本文件只实现 X11 壳;Wayland 由同目录 `linux_wayland.rs`
//! 提供(合成器支持 `zwlr_layer_shell_v1` 时自绘 layer-shell,否则门户
//! 交互截图),由 `native_overlay::linux_workspace_shell()` 分流。会话层
//! 的 Linux 入口目前仍按 `$DISPLAY`/`WAYLAND_DISPLAY` 决定是否进原生壳,
//! 消费 `linux_workspace_shell()`/`portal_interactive_screenshot` 的接线
//! 属于 capture-host 的后续改动。
//!
//! 注意:本模块只能在 Linux 编译;Windows/macOS 主机上的离线核对以
//! windows.rs 逐块对照 + probe crate 交叉 cargo check 为准。
//!
//! 吸附:命中在 `SnapWorker` 上执行,worker 使用自己的 X11 连接。本泵用
//! `poll` 同时等壳连接、XIM 与结果管道,超时很短;结果到达后应用并重绘。
//! 检测卡住时不 join、不等待,Esc/取消/自由拖选仍由 X 事件驱动。

use std::ffi::{c_char, c_int, c_uint, c_ulong, c_void, CStr};
use std::os::fd::AsRawFd;
use std::ptr;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use x11rb::connection::{Connection, RequestConnection};
use x11rb::protocol::shm::{self, ConnectionExt as ShmExt};
use x11rb::protocol::xproto::{
    self, ChangeWindowAttributesAux, ClientMessageEvent, ConnectionExt as XprotoExt, CreateGCAux,
    CreateWindowAux, EventMask, GrabMode, GrabStatus, ImageFormat, ImageOrder, KeyButMask, Screen,
    Setup, Visualtype, WindowClass,
};
use x11rb::protocol::Event as XEvent;
use x11rb::rust_connection::RustConnection;
use x11rb::{COPY_DEPTH_FROM_PARENT, COPY_FROM_PARENT, CURRENT_TIME, NONE, NO_SYMBOL};

use crate::capture::buffer::Frame;
use crate::capture::error::CaptureError;
use crate::capture::geometry::MonitorGeom;
use crate::capture::scroll::CaptureAxis;
use crate::capture::selection::composer::{self, Composer};
use crate::capture::selection::{
    AnnotationOptions, AnnotationTool, CursorHint, EngineOutcome, FeatureFlags, InputEvent,
    LogicalKey, Scene, SelectionAction, SelectionEngine, SnapWorker, ToolMode,
};
use crate::capture::session::QuietAction;
use super::{
    window_capture_request, RegionOutcome, ShellHooks, WindowCaptureRequest, WorkspaceOutcome,
    WorkspaceRequest,
};
use crate::capture::snap::{FrameSnap, SnapContext};

// keysym 常量(X11/keysymdef.h;与键盘布局无关)。
const XK_RETURN: u32 = 0xff0d;
const XK_ESCAPE: u32 = 0xff1b;
const XK_TAB: u32 = 0xff09;
const XK_ISO_LEFT_TAB: u32 = 0xfe20;
const XK_SPACE: u32 = 0x0020;
const XK_LEFT: u32 = 0xff51;
const XK_UP: u32 = 0xff52;
const XK_RIGHT: u32 = 0xff53;
const XK_DOWN: u32 = 0xff54;
const XK_HOME: u32 = 0xff50;
const XK_END: u32 = 0xff57;
// 数字小键盘(Keypad)变体:主键盘区与 Keypad 的 Enter/方向键/Home/End 同一语义。
const XK_KP_ENTER: u32 = 0xff8b;
const XK_KP_HOME: u32 = 0xff95;
const XK_KP_LEFT: u32 = 0xff96;
const XK_KP_UP: u32 = 0xff97;
const XK_KP_RIGHT: u32 = 0xff98;
const XK_KP_DOWN: u32 = 0xff99;
const XK_KP_END: u32 = 0xff9c;
const XK_C_LOWER: u32 = 0x63;
const XK_C_UPPER: u32 = 0x43;
const XK_D_LOWER: u32 = 0x64;
const XK_D_UPPER: u32 = 0x44;
const XK_F_LOWER: u32 = 0x66;
const XK_F_UPPER: u32 = 0x46;
const XK_U_LOWER: u32 = 0x75;
const XK_U_UPPER: u32 = 0x55;
const XK_V_LOWER: u32 = 0x76;
const XK_V_UPPER: u32 = 0x56;
const XK_Y_LOWER: u32 = 0x79;
const XK_Y_UPPER: u32 = 0x59;
const XK_Z_LOWER: u32 = 0x7a;
const XK_Z_UPPER: u32 = 0x5a;
const XK_COMMA: u32 = 0x2c;
const XK_PERIOD: u32 = 0x2e;
const XK_SHIFT_L: u32 = 0xffe1;
const XK_SHIFT_R: u32 = 0xffe2;
const XK_CONTROL_L: u32 = 0xffe3;
const XK_CONTROL_R: u32 = 0xffe4;
const XK_ALT_L: u32 = 0xffe9;
const XK_ALT_R: u32 = 0xffea;
const XK_BACKSPACE: u32 = 0xff08;
const XK_DELETE: u32 = 0xffff;
// 标注工具快捷键(与预览编辑器一致:A/R/E/L/M/B/H/P/N/T)。
const XK_A_LOWER: u32 = 0x61;
const XK_A_UPPER: u32 = 0x41;
const XK_B_LOWER: u32 = 0x62;
const XK_B_UPPER: u32 = 0x42;
const XK_E_LOWER: u32 = 0x65;
const XK_E_UPPER: u32 = 0x45;
const XK_G_LOWER: u32 = 0x67;
const XK_G_UPPER: u32 = 0x47;
const XK_H_LOWER: u32 = 0x68;
const XK_H_UPPER: u32 = 0x48;
const XK_K_LOWER: u32 = 0x6b;
const XK_K_UPPER: u32 = 0x4b;
const XK_L_LOWER: u32 = 0x6c;
const XK_L_UPPER: u32 = 0x4c;
const XK_M_LOWER: u32 = 0x6d;
const XK_M_UPPER: u32 = 0x4d;
const XK_N_LOWER: u32 = 0x6e;
const XK_N_UPPER: u32 = 0x4e;
const XK_P_LOWER: u32 = 0x70;
const XK_P_UPPER: u32 = 0x50;
const XK_R_LOWER: u32 = 0x72;
const XK_R_UPPER: u32 = 0x52;
const XK_S_LOWER: u32 = 0x73;
const XK_S_UPPER: u32 = 0x53;
const XK_T_LOWER: u32 = 0x74;
const XK_T_UPPER: u32 = 0x54;
const XK_X_LOWER: u32 = 0x78;
const XK_X_UPPER: u32 = 0x58;

// "cursor" 字体中的标准字形(X11/cursorfont.h 的 XC_* 常量)。每个光标占两个
// 字符码:source=glyph、mask=glyph+1(XCreateFontCursor 语义)。
#[cfg(test)]
const XC_CROSSHAIR: u16 = 34;
const XC_FLEUR: u16 = 52;
const XC_LEFT_PTR: u16 = 68;
const XC_SB_H_DOUBLE_ARROW: u16 = 108;
const XC_SB_V_DOUBLE_ARROW: u16 = 116;
const XC_TOP_LEFT_CORNER: u16 = 134;
const XC_TOP_RIGHT_CORNER: u16 = 136;

/// 光标槽位数:每个不同字形一槽;Pointer 与 Arrow 共用默认箭头槽。
const CURSOR_SLOT_COUNT: usize = 7;

/// 引擎光标提示 → "cursor" 字体字形。Pointer(可点击 chrome)与 Arrow
/// (放大镜面板)在 X11 下都使用默认箭头。Crosshair 走 pixmap 双色十字,
/// 不映射 XC_CROSSHAIR(ADR-1)。
fn cursor_glyph(hint: CursorHint) -> Option<u16> {
    match hint {
        CursorHint::Crosshair => None,
        CursorHint::Move => Some(XC_FLEUR),
        CursorHint::ResizeNS => Some(XC_SB_V_DOUBLE_ARROW),
        CursorHint::ResizeEW => Some(XC_SB_H_DOUBLE_ARROW),
        CursorHint::ResizeNWSE => Some(XC_TOP_LEFT_CORNER),
        CursorHint::ResizeNESW => Some(XC_TOP_RIGHT_CORNER),
        CursorHint::Pointer | CursorHint::Arrow => Some(XC_LEFT_PTR),
    }
}

/// 双色十字像素:浅色线芯 + 深色描边;Empty 为透明。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CrosshairPixel {
    Empty,
    Core,
    Outline,
}

/// 运行时十字规格(奇数边长,热点在交叉点)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CrosshairSprite {
    size: usize,
    arm: usize,
    /// 线芯宽度(物理像素,奇数)。100% 为 3;更高缩放送入后抬到奇数,使热点仍在中心像素。
    thickness: usize,
}

impl CrosshairSprite {
    /// 1x 基准臂长(物理像素);实际臂长按 frame.scale 缩放。
    const BASE_ARM: usize = 10;

    /// 100% 线芯宽度。随 scale 成倍加粗,偶数结果再加 1,保证奇数宽。
    fn thickness_for_scale(scale: f64) -> usize {
        let raw = ((3.0 * scale.max(0.1)).round() as usize).max(3);
        if raw % 2 == 0 {
            raw + 1
        } else {
            raw
        }
    }

    /// 最小双色位图(光标创建失败时的兜底规格)。线芯仍为 3 物理像素。
    const fn fallback() -> Self {
        Self {
            size: 9,
            arm: 3,
            thickness: 3,
        }
    }

    /// 按冻结帧 DPI 缩放生成规格:臂长与线芯都随 frame.scale 缩放
    /// (200% 时臂长翻倍,线芯从 3 加到 7)。边长保持奇数,热点在交叉点。
    fn for_scale(scale: f64) -> Self {
        let arm = ((Self::BASE_ARM as f64) * scale.max(0.1)).round().max(3.0) as usize;
        let thickness = Self::thickness_for_scale(scale);
        let radius = arm.max(thickness / 2) + 2;
        Self {
            size: radius * 2 + 1,
            arm,
            thickness,
        }
    }

    fn hotspot(self) -> (usize, usize) {
        let center = self.size / 2;
        (center, center)
    }

    /// 线芯:横竖臂宽为 `thickness`,沿臂距中心 1..=arm。中心热点像素由
    /// `pixel` 镂空,指针像素经镂空处直接可见。
    fn is_core(self, x: usize, y: usize) -> bool {
        let center = self.size / 2;
        if x == center && y == center {
            return false;
        }
        let dx = x.abs_diff(center);
        let dy = y.abs_diff(center);
        let half = self.thickness / 2;
        let horizontal = dy <= half && (1..=self.arm).contains(&dx);
        let vertical = dx <= half && (1..=self.arm).contains(&dy);
        horizontal || vertical
    }

    fn pixel(self, x: usize, y: usize) -> CrosshairPixel {
        if x >= self.size || y >= self.size {
            return CrosshairPixel::Empty;
        }
        let center = self.size / 2;
        // 中心热点像素镂空:热点仍对准指针像素,但该像素透明。
        if x == center && y == center {
            return CrosshairPixel::Empty;
        }
        if self.is_core(x, y) {
            return CrosshairPixel::Core;
        }
        let x0 = x.saturating_sub(1);
        let y0 = y.saturating_sub(1);
        let x1 = (x + 1).min(self.size - 1);
        let y1 = (y + 1).min(self.size - 1);
        for nx in x0..=x1 {
            for ny in y0..=y1 {
                if (nx != x || ny != y) && self.is_core(nx, ny) {
                    return CrosshairPixel::Outline;
                }
            }
        }
        CrosshairPixel::Empty
    }
}

/// 1-bit XYBitmap 打包:按 setup 的 bit order 与 scanline pad。
fn pack_bitmap(
    size: usize,
    mut set: impl FnMut(usize, usize) -> bool,
    lsb_first: bool,
    scanline_pad_bits: u8,
) -> Vec<u8> {
    let pad = usize::from(scanline_pad_bits.max(8));
    let stride_bits = size.div_ceil(pad) * pad;
    let stride = stride_bits / 8;
    let mut data = vec![0u8; stride * size];
    for y in 0..size {
        for x in 0..size {
            if !set(x, y) {
                continue;
            }
            let bit = if lsb_first { x % 8 } else { 7 - (x % 8) };
            data[y * stride + x / 8] |= 1 << bit;
        }
    }
    data
}

fn cursor_slot(hint: CursorHint) -> usize {
    match hint {
        CursorHint::Crosshair => 0,
        CursorHint::Move => 1,
        CursorHint::ResizeNS => 2,
        CursorHint::ResizeEW => 3,
        CursorHint::ResizeNWSE => 4,
        CursorHint::ResizeNESW => 5,
        CursorHint::Pointer | CursorHint::Arrow => 6,
    }
}

/// XPutImage 回退路径的每请求上限:分带发送,避开保守的 max-request-length。
const PUT_IMAGE_BAND_LIMIT: usize = 1 << 20;

/// 吸附结果 poll 上限(毫秒)。管道唤醒通常更早返回;超时只兜底丢唤醒字节。
/// 远小于一次可感知冻结,`poll` 会睡眠,不是忙等。
const SNAP_POLL_TIMEOUT_MS: c_int = 16;

/// 当前活动壳窗口与取消原子(0 = 无)。会话层 stale 重置时从任意线程经
/// `request_shell_close` 发一条 ClientMessage 唤醒 X11 事件泵,泵退出后的
/// 旧结果按会话代际丢弃(ADR-16)。
static ACTIVE_SHELL_WINDOW: AtomicU32 = AtomicU32::new(0);
static ACTIVE_SHELL_CANCEL_ATOM: AtomicU32 = AtomicU32::new(0);

/// 请求关闭当前选区壳(线程安全,可从任意线程调用):向壳窗口发送取消
/// ClientMessage;无活动壳时为 no-op。壳结果由会话层代际校验丢弃(ADR-16)。
pub fn shell_is_active() -> bool {
    ACTIVE_SHELL_WINDOW.load(Ordering::SeqCst) != 0
}

pub fn request_shell_close() {
    let window = ACTIVE_SHELL_WINDOW.load(Ordering::SeqCst);
    let atom = ACTIVE_SHELL_CANCEL_ATOM.load(Ordering::SeqCst);
    if window == 0 || atom == 0 {
        return;
    }
    let Ok((conn, _screen_num)) = x11rb::connect(None) else {
        return;
    };
    // event_mask=0:事件直接投递给创建窗口的客户端(override-redirect 无 WM)。
    let event = ClientMessageEvent::new(32, window, atom, [0u8; 20]);
    let _ = conn.send_event(false, window, EventMask::NO_EVENT, event);
    let _ = conn.flush();
}

/// worker 命中完成后写入的管道。写端非阻塞;壳在 poll 里读走。
/// 声明须早于持有 `SnapWorker` 的 `ShellState`,这样丢 worker 后再关管道。
struct SnapWake {
    read_fd: i32,
    write_fd: i32,
}

impl SnapWake {
    fn open() -> Option<Self> {
        let mut fds = [0; 2];
        if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC | libc::O_NONBLOCK) } != 0 {
            return None;
        }
        let wake = Self {
            read_fd: fds[0],
            write_fd: fds[1],
        };
        crate::capture::snap::linux::set_result_wakeup(wake.write_fd);
        Some(wake)
    }

    fn drain(&self) {
        let mut buf = [0u8; 256];
        loop {
            let n = unsafe { libc::read(self.read_fd, buf.as_mut_ptr().cast(), buf.len()) };
            if n <= 0 {
                break;
            }
        }
    }
}

impl Drop for SnapWake {
    fn drop(&mut self) {
        crate::capture::snap::linux::clear_result_wakeup(self.write_fd);
        unsafe {
            libc::close(self.read_fd);
            libc::close(self.write_fd);
        }
    }
}

/// `poll` 同时等 X 连接、结果管道与 XIM。X fd 在首位,便于判断断开。
fn shell_poll_fds(x_fd: i32, wake_fd: Option<i32>, xim_fds: &[c_int]) -> Vec<libc::pollfd> {
    let mut pfds = Vec::with_capacity(2 + xim_fds.len());
    pfds.push(libc::pollfd {
        fd: x_fd,
        events: libc::POLLIN,
        revents: 0,
    });
    if let Some(fd) = wake_fd {
        pfds.push(libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        });
    }
    for fd in xim_fds {
        pfds.push(libc::pollfd {
            fd: *fd,
            events: libc::POLLIN,
            revents: 0,
        });
    }
    pfds
}

/// 把引擎刚产生的请求交给 worker。没有 worker 时不取走请求。
fn submit_snap(state: &mut ShellState) {
    if state.snap.is_none() {
        return;
    }
    let Some(request) = state.canvas.engine.take_snap_request() else {
        return;
    };
    if let Some(worker) = state.snap.as_ref() {
        worker.submit(request);
    }
}

#[cfg(test)]
fn submit_snap_request(engine: &mut SelectionEngine, worker: &SnapWorker) {
    if let Some(request) = engine.take_snap_request() {
        worker.submit(request);
    }
}

/// 取走已完成的结果并应用。不等待;栈有变化时返回 true。
#[cfg(test)]
fn apply_snap_results(engine: &mut SelectionEngine, worker: &SnapWorker) -> bool {
    let mut changed = false;
    while let Some(result) = worker.poll() {
        changed |= engine.apply_snap_result(result);
    }
    changed
}

fn apply_ready_snap(state: &mut ShellState, surface: &Surface<'_>) {
    let results = if let Some(worker) = state.snap.as_ref() {
        let mut results = Vec::new();
        while let Some(result) = worker.poll() {
            results.push(result);
        }
        results
    } else {
        Vec::new()
    };
    let mut changed = false;
    for result in results {
        changed |= state.canvas.engine.apply_snap_result(result);
    }
    if changed {
        present(state, surface);
        sync_cursor(state, surface);
    }
}

/// 单个颜色通道的掩码打包参数(shift + 有效位数)。
#[derive(Debug, Clone, Copy)]
struct ChannelPack {
    shift: u32,
    bits: u32,
}

impl ChannelPack {
    fn new(mask: u32) -> Self {
        Self {
            shift: mask.trailing_zeros(),
            bits: mask.count_ones(),
        }
    }

    fn pack(&self, value: u8) -> u32 {
        if self.bits == 0 {
            // 掩码缺失的通道(如灰度视觉):恒为 0,同时避免移位溢出。
            return 0;
        }
        if self.bits >= 8 {
            // 8 位直通;>8 位的深色视觉取高位。
            ((value as u32) >> (self.bits - 8).min(24)) << self.shift
        } else {
            // <8 位按量程缩放,四舍五入。
            ((value as u32).wrapping_mul((1 << self.bits) - 1) + 127) / 255 << self.shift
        }
    }
}

/// 根视觉的像素打包布局(R/G/B 掩码 + 服务器字节序)。
#[derive(Debug, Clone, Copy)]
struct VisualLayout {
    red: ChannelPack,
    green: ChannelPack,
    blue: ChannelPack,
    msb_first: bool,
}

impl VisualLayout {
    /// 常见 TrueColor 布局(LSBFirst + R<<16/G<<8/B):打包结果等价于 BGRA。
    #[cfg(test)]
    fn typical() -> Self {
        Self {
            red: ChannelPack::new(0xff_0000),
            green: ChannelPack::new(0x00_ff00),
            blue: ChannelPack::new(0x0000_ff),
            msb_first: false,
        }
    }
}

/// 引擎 + 合成/呈现缓冲。独立成结构使呈现路径可脱离旧壳窗口句柄测量。
struct Canvas {
    engine: SelectionEngine,
    composer: Composer,
    /// 引擎输出的 RGBA 合成帧(长度与冻结帧一致)。
    scratch: Vec<u8>,
    /// 呈现缓冲:X 像素格式(按根视觉掩码/字节序打包,4 字节/像素)。
    present: PresentBuffer,
    width: i32,
    height: i32,
    layout: VisualLayout,
    /// 上一帧场景;脏矩形增量合成用。首帧为 None。
    last_scene: Option<Scene>,
}

/// MIT-SHM 共享内存段;Drop 时仅解除本进程映射,X server 侧的 attach 由
/// 会话收尾的 `shm_detach` 释放,段在两侧都 detach 后自动回收(IPC_RMID
/// 已在创建时标记)。
struct ShmSegment {
    seg: shm::Seg,
    addr: *mut u8,
    len: usize,
}

// 显式声明:段只在创建它的线程内使用,不跨线程移动。
impl Drop for ShmSegment {
    fn drop(&mut self) {
        unsafe {
            let _ = libc::shmdt(self.addr.cast());
        }
    }
}

/// 呈现目标:优先共享内存,回退 socket 分带上传。
enum PresentBuffer {
    Shm(ShmSegment),
    Socket(Vec<u8>),
}

impl PresentBuffer {
    fn len(&self) -> usize {
        match self {
            PresentBuffer::Shm(segment) => segment.len,
            PresentBuffer::Socket(buf) => buf.len(),
        }
    }

    fn as_mut_slice(&mut self) -> &mut [u8] {
        match self {
            PresentBuffer::Shm(segment) => unsafe {
                std::slice::from_raw_parts_mut(segment.addr, segment.len)
            },
            PresentBuffer::Socket(buf) => buf.as_mut_slice(),
        }
    }
}

struct ShellState {
    hooks: ShellHooks,
    canvas: Canvas,
    /// 预建的光标集;抓取与窗口属性都从这里取当前提示的光标。
    cursors: CursorSet,
    /// 最近一次应用的引擎提示;未变化时不重复切换请求。
    cursor_hint: Option<CursorHint>,
    outcome: Option<RegionOutcome>,
    /// Window 工作区确认的窗口抓取请求;与 `outcome` 互斥。
    window_outcome: Option<WindowCaptureRequest>,
    timing: bool,
    /// R21/R8 文本输入通道(XIM);None = Xlib 不可用,直输走核心键盘映射。
    xim: Option<XimSession>,
    /// 当前是否已向 XIM IC 设置输入焦点（仅 `accepts_text_input()` 为真时持有）。
    xim_focused: bool,
    /// 会话级吸附线程。命中不在 UI 线程;Drop 只分离,不 join。
    snap: Option<SnapWorker>,
}

/// 一次会话预建的光标集。Crosshair 为 pixmap 双色十字;其余为字体字形。
/// 字体或单个字形创建失败时对应项为 NONE(显示服务器默认指针);
/// Crosshair 创建失败回退更小的双色 pixmap,不使用 XC_CROSSHAIR。
/// 任何失败都不阻断选择/确认/取消。
struct CursorSet {
    font: xproto::Font,
    font_open: bool,
    cursors: [xproto::Cursor; CURSOR_SLOT_COUNT],
}

impl CursorSet {
    /// 预建 Crosshair pixmap(臂长按 frame.scale),再打开 "cursor" 字体
    /// 建其余字形;每一步失败都只退化对应槽位。
    fn build(conn: &RustConnection, scale: f64) -> Self {
        let mut set = Self {
            font: NONE,
            font_open: false,
            cursors: [NONE; CURSOR_SLOT_COUNT],
        };
        if let Ok(cursor) = conn.generate_id() {
            if build_pixmap_crosshair(conn, cursor, scale) {
                set.cursors[cursor_slot(CursorHint::Crosshair)] = cursor;
            }
        }
        let Ok(font) = conn.generate_id() else {
            return set;
        };
        if conn.open_font(font, b"cursor").is_err() {
            return set;
        }
        set.font = font;
        set.font_open = true;
        for hint in [
            CursorHint::Move,
            CursorHint::ResizeNS,
            CursorHint::ResizeEW,
            CursorHint::ResizeNWSE,
            CursorHint::ResizeNESW,
            CursorHint::Pointer,
        ] {
            let slot = cursor_slot(hint);
            if set.cursors[slot] != NONE {
                continue; // Pointer/Arrow 共槽,已建。
            }
            let Some(glyph) = cursor_glyph(hint) else {
                continue;
            };
            let Ok(cursor) = conn.generate_id() else {
                continue;
            };
            if build_font_cursor(conn, font, cursor, glyph) {
                set.cursors[slot] = cursor;
            }
        }
        set
    }

    fn cursor(&self, hint: CursorHint) -> xproto::Cursor {
        self.cursors[cursor_slot(hint)]
    }

    /// 释放字形光标与字体;失败仅忽略(连接关闭后由服务器回收)。
    fn free(&self, conn: &RustConnection) {
        for &cursor in &self.cursors {
            if cursor != NONE {
                let _ = conn.free_cursor(cursor);
            }
        }
        if self.font_open {
            let _ = conn.close_font(self.font);
        }
    }
}

/// 建 Crosshair pixmap 光标:臂长按 frame.scale,主规格失败则用最小双色
/// 位图,不使用 XC_CROSSHAIR。
fn build_pixmap_crosshair(conn: &RustConnection, cursor: xproto::Cursor, scale: f64) -> bool {
    build_pixmap_crosshair_sized(conn, cursor, CrosshairSprite::for_scale(scale))
        || build_pixmap_crosshair_sized(conn, cursor, CrosshairSprite::fallback())
}

fn build_pixmap_crosshair_sized(
    conn: &RustConnection,
    cursor: xproto::Cursor,
    sprite: CrosshairSprite,
) -> bool {
    let Some(root) = conn.setup().roots.first().map(|screen| screen.root) else {
        return false;
    };
    let Ok(source) = conn.generate_id() else {
        return false;
    };
    let Ok(mask) = conn.generate_id() else {
        return false;
    };
    let Ok(gc) = conn.generate_id() else {
        return false;
    };
    let size = sprite.size as u16;
    let drawable = xproto::Drawable::from(root);
    let created = (|| {
        conn.create_pixmap(1, source, drawable, size, size)
            .ok()?
            .check()
            .ok()?;
        conn.create_pixmap(1, mask, drawable, size, size)
            .ok()?
            .check()
            .ok()?;
        conn.create_gc(gc, source, &CreateGCAux::new().foreground(1).background(0))
            .ok()?
            .check()
            .ok()?;
        let lsb_first = conn.setup().bitmap_format_bit_order == ImageOrder::LSB_FIRST;
        let pad = conn.setup().bitmap_format_scanline_pad;
        let source_bits = pack_bitmap(
            sprite.size,
            |x, y| sprite.pixel(x, y) == CrosshairPixel::Core,
            lsb_first,
            pad,
        );
        let mask_bits = pack_bitmap(
            sprite.size,
            |x, y| sprite.pixel(x, y) != CrosshairPixel::Empty,
            lsb_first,
            pad,
        );
        conn.put_image(
            ImageFormat::XY_BITMAP,
            source,
            gc,
            size,
            size,
            0,
            0,
            0,
            1,
            &source_bits,
        )
        .ok()?
        .check()
        .ok()?;
        conn.put_image(
            ImageFormat::XY_BITMAP,
            mask,
            gc,
            size,
            size,
            0,
            0,
            0,
            1,
            &mask_bits,
        )
        .ok()?
        .check()
        .ok()?;
        let (hot_x, hot_y) = sprite.hotspot();
        // 前景=浅色线芯,背景=深色描边(source 置位处显示前景)。
        conn.create_cursor(
            cursor,
            source,
            mask,
            0xf7f7,
            0xf7f7,
            0xf7f7,
            0x1414,
            0x1414,
            0x1414,
            hot_x as u16,
            hot_y as u16,
        )
        .ok()?
        .check()
        .ok()?;
        Some(())
    })();
    let _ = conn.free_gc(gc);
    let _ = conn.free_pixmap(source);
    let _ = conn.free_pixmap(mask);
    created.is_some()
}

/// 建单个字体光标:`XCreateFontCursor` 语义(source=glyph、mask=glyph+1,
/// 前景黑/背景白)。掩码字形缺失时退回同字形,再失败放弃该提示。
fn build_font_cursor(
    conn: &RustConnection,
    font: xproto::Font,
    cursor: xproto::Cursor,
    glyph: u16,
) -> bool {
    create_glyph_cursor_checked(conn, font, cursor, glyph, glyph.saturating_add(1))
        || create_glyph_cursor_checked(conn, font, cursor, glyph, glyph)
}

/// 同步校验的字形光标创建:字形未定义时服务器回 BadValue,`check` 捕获后
/// 调用方可安全重试或退回默认指针。
fn create_glyph_cursor_checked(
    conn: &RustConnection,
    font: xproto::Font,
    cursor: xproto::Cursor,
    source_char: u16,
    mask_char: u16,
) -> bool {
    conn.create_glyph_cursor(
        cursor,
        font,
        font,
        source_char,
        mask_char,
        0,
        0,
        0,
        0xffff,
        0xffff,
        0xffff,
    )
    .ok()
    .and_then(|cookie| cookie.check().ok())
    .is_some()
}

/// 一次选区会话的 X 资源与连接引用。
struct Surface<'a> {
    conn: &'a RustConnection,
    window: xproto::Window,
    gc: xproto::Gcontext,
    depth: u8,
}

/// 核心协议键盘表:keycode→keysym(第 0 列,无修饰键位)。
struct KeyboardMap {
    min_keycode: u8,
    per_keycode: usize,
    keysyms: Vec<u32>,
}

impl KeyboardMap {
    fn new(conn: &RustConnection) -> Result<Self, CaptureError> {
        let setup = conn.setup();
        let min = setup.min_keycode;
        let count = setup.max_keycode.saturating_sub(min).saturating_add(1);
        let reply = conn
            .get_keyboard_mapping(min, count)
            .map_err(|_| shell_unavailable())?
            .reply()
            .map_err(|_| shell_unavailable())?;
        Ok(Self {
            min_keycode: min,
            per_keycode: reply.keysyms_per_keycode as usize,
            keysyms: reply.keysyms,
        })
    }

    /// 无修饰列的 keysym(Shift 语义由事件 state 提供,不参与映射)。
    fn plain_keysym(&self, keycode: u8) -> Option<u32> {
        if self.per_keycode == 0 {
            return None;
        }
        let index = keycode.checked_sub(self.min_keycode)? as usize;
        let base = index.checked_mul(self.per_keycode)?;
        let list = self.keysyms.get(base..base + self.per_keycode)?;
        let sym = list.first().copied().unwrap_or(NO_SYMBOL);
        // 部分布局第 0 列为 NoSymbol 而第 1 列有效,做一次回退。
        if sym == NO_SYMBOL {
            let shifted = list.get(1).copied().unwrap_or(NO_SYMBOL);
            return (shifted != NO_SYMBOL).then_some(shifted);
        }
        Some(sym)
    }

    /// 按 Shift 列取 keysym(文本直输用);第 0 列为 NoSymbol 时回退首个有效列。
    fn keysym_for(&self, keycode: u8, shift: bool) -> Option<u32> {
        if self.per_keycode == 0 {
            return None;
        }
        let index = keycode.checked_sub(self.min_keycode)? as usize;
        let base = index.checked_mul(self.per_keycode)?;
        let list = self.keysyms.get(base..base + self.per_keycode)?;
        let primary = list.get(usize::from(shift)).copied().unwrap_or(NO_SYMBOL);
        if primary != NO_SYMBOL {
            return Some(primary);
        }
        list.iter().copied().find(|sym| *sym != NO_SYMBOL)
    }

    fn logical_key(&self, keycode: u8) -> Option<LogicalKey> {
        match self.plain_keysym(keycode)? {
            XK_RETURN | XK_KP_ENTER => Some(LogicalKey::Enter),
            XK_ESCAPE => Some(LogicalKey::Escape),
            XK_TAB | XK_ISO_LEFT_TAB => Some(LogicalKey::Tab),
            XK_SPACE => Some(LogicalKey::Space),
            XK_HOME | XK_KP_HOME => Some(LogicalKey::Home),
            XK_END | XK_KP_END => Some(LogicalKey::End),
            XK_LEFT | XK_KP_LEFT => Some(LogicalKey::ArrowLeft),
            XK_UP | XK_KP_UP => Some(LogicalKey::ArrowUp),
            XK_RIGHT | XK_KP_RIGHT => Some(LogicalKey::ArrowRight),
            XK_DOWN | XK_KP_DOWN => Some(LogicalKey::ArrowDown),
            XK_C_LOWER | XK_C_UPPER => Some(LogicalKey::CopyColor),
            XK_D_LOWER | XK_D_UPPER => Some(LogicalKey::ToggleEyedropper),
            XK_F_LOWER | XK_F_UPPER => Some(LogicalKey::CycleColorFormat),
            XK_U_LOWER | XK_U_UPPER => Some(LogicalKey::ToggleRuler),
            XK_COMMA => Some(LogicalKey::HistoryPrev),
            XK_PERIOD => Some(LogicalKey::HistoryNext),
            // 文本编辑的退格/删除(非编辑态下引擎忽略)。
            XK_BACKSPACE | XK_DELETE => Some(LogicalKey::Delete),
            // R5 注册表:工具快捷键(A/R/E/H/M/T/N/S/G/K/X)进入标注模式并选工具;
            // L/P/B 是合并工具的等效模式(直线/画笔/模糊)。C 保留为取色。
            XK_A_LOWER | XK_A_UPPER => Some(LogicalKey::Tool(AnnotationTool::Arrow)),
            XK_R_LOWER | XK_R_UPPER => Some(LogicalKey::Tool(AnnotationTool::Rect)),
            XK_E_LOWER | XK_E_UPPER => Some(LogicalKey::Tool(AnnotationTool::Ellipse)),
            XK_H_LOWER | XK_H_UPPER => Some(LogicalKey::Tool(AnnotationTool::Highlighter)),
            XK_M_LOWER | XK_M_UPPER => Some(LogicalKey::Tool(AnnotationTool::Mosaic)),
            XK_T_LOWER | XK_T_UPPER => Some(LogicalKey::Tool(AnnotationTool::Text)),
            XK_N_LOWER | XK_N_UPPER => Some(LogicalKey::Tool(AnnotationTool::Number)),
            XK_S_LOWER | XK_S_UPPER => Some(LogicalKey::Tool(AnnotationTool::Spotlight)),
            XK_G_LOWER | XK_G_UPPER => Some(LogicalKey::Tool(AnnotationTool::Magnifier)),
            XK_K_LOWER | XK_K_UPPER => Some(LogicalKey::Tool(AnnotationTool::Sticker)),
            XK_X_LOWER | XK_X_UPPER => Some(LogicalKey::Tool(AnnotationTool::Erase)),
            XK_L_LOWER | XK_L_UPPER => Some(LogicalKey::Mode(ToolMode::Line)),
            XK_P_LOWER | XK_P_UPPER => Some(LogicalKey::Mode(ToolMode::Pen)),
            XK_B_LOWER | XK_B_UPPER => Some(LogicalKey::Mode(ToolMode::Blur)),
            _ => None,
        }
    }

    /// 组合快捷键:Ctrl+Z/Y 撤销重做、Ctrl+K 跨屏速搜抽屉、Ctrl+C 复制、Ctrl+S 保存、Ctrl+V 粘贴。
    fn shortcut_key(&self, keycode: u8, state: u16) -> Option<LogicalKey> {
        if state & u16::from(KeyButMask::CONTROL) == 0 {
            return None;
        }
        let shift = state & u16::from(KeyButMask::SHIFT) != 0;
        match self.plain_keysym(keycode)? {
            XK_Z_LOWER | XK_Z_UPPER => Some(if shift {
                LogicalKey::Redo
            } else {
                LogicalKey::Undo
            }),
            XK_Y_LOWER | XK_Y_UPPER => Some(LogicalKey::Redo),
            XK_K_LOWER | XK_K_UPPER => Some(LogicalKey::WindowPicker),
            XK_C_LOWER | XK_C_UPPER => Some(LogicalKey::CopyAction),
            XK_S_LOWER | XK_S_UPPER => Some(LogicalKey::SaveAction),
            XK_V_LOWER | XK_V_UPPER => Some(LogicalKey::PasteAction),
            _ => None,
        }
    }
}

// ---- R21 文本输入:Xlib XIM(基础路径) ----

/// Xlib 不透明句柄(仅作为 FFI 指针类型;语义由 Xlib 管理)。
#[repr(C)]
struct XDisplay {
    _private: [u8; 0],
}
#[repr(C)]
struct XimOpaque {
    _private: [u8; 0],
}
#[repr(C)]
struct XicOpaque {
    _private: [u8; 0],
}

/// XKeyEvent 的 C 布局(Bool 即 int;60 字节字段 + 对齐,见 Xlib.h)。
#[repr(C)]
#[derive(Debug, Clone, Copy)]
struct XKeyEvent {
    kind: c_int,
    serial: c_ulong,
    send_event: c_int,
    display: *mut XDisplay,
    window: c_ulong,
    root: c_ulong,
    subwindow: c_ulong,
    time: c_ulong,
    x: c_int,
    y: c_int,
    x_root: c_int,
    y_root: c_int,
    state: c_uint,
    keycode: c_uint,
    same_screen: c_int,
}

/// XEvent 联合体按 64 位平台 24 个 long 定容;Xlib 可能按整只 XEvent
/// 复制/回塞事件,缓冲必须足量。
#[repr(C)]
#[derive(Clone, Copy)]
struct XEventBuf {
    _pad: [c_ulong; 24],
}

impl XEventBuf {
    fn zeroed() -> Self {
        Self { _pad: [0; 24] }
    }

    fn from_key(key: &XKeyEvent) -> Self {
        let mut buf = Self::zeroed();
        unsafe { ptr::write(buf._pad.as_mut_ptr().cast::<XKeyEvent>(), *key) };
        buf
    }

    fn key(&self) -> XKeyEvent {
        unsafe { ptr::read(self._pad.as_ptr().cast::<XKeyEvent>()) }
    }
}

// X11 常量(Xlib.h):事件类型、XIM 样式、查找状态。
const X_KEY_PRESS: c_int = 2;
const X_KEY_RELEASE: c_int = 3;
/// XIMPreeditNothing | XIMStatusNothing (0x0008 | 0x0400): IM 自绘预编辑/状态，不要求客户端窗口。
const XIM_STYLE_NO_CLIENT_DRAW: c_ulong = (1 << 3) | (1 << 10);
/// XIMPreeditNone | XIMStatusNone (0x0010 | 0x0800): 极简兜底样式。
const XIM_STYLE_NONE_FALLBACK: c_ulong = (1 << 4) | (1 << 11);
const X_BUFFER_OVERFLOW: c_int = -1;
/// 转发按键后等待 IM 回放/提交的上限(ms);IM 无响应时只多这一次轮询。
const XIM_KEY_DRAIN_MS: c_int = 15;
/// 单次 drain 收集上限(防御 IM 持续灌数据导致泵饥饿)。
const XIM_DRAIN_MAX_EVENTS: usize = 128;

/// XPoint 的 C 布局（供 `XNSpotLocation` 通知 XIM 候选窗位置）。
#[repr(C)]
#[derive(Debug, Clone, Copy)]
struct XPoint {
    x: i16,
    y: i16,
}

/// XIM 修饰键回退列表（R8）：优先遵循用户当前 `XMODIFIERS`（空串 `""`），
/// 失败时依次尝试 Fcitx/Fcitx5、IBus 与本地 Compose (`@im=none`)。
const XIM_MODIFIER_FALLBACKS: &[&CStr] = &[c"", c"@im=fcitx", c"@im=ibus", c"@im=none"];

/// 仅在文本输入态（`accepts_text_input()`）且非明确控制快捷键/Alt/Super 组合时
/// 转发按键至 XIM，防止非输入态下拦截 Space/Tab/S/P 等全局快捷键。
fn should_forward_key_to_xim(
    accepts_text_input: bool,
    state_mask: u16,
    is_control_shortcut: bool,
) -> bool {
    if !accepts_text_input || is_control_shortcut {
        return false;
    }
    state_mask & (u16::from(KeyButMask::MOD1) | u16::from(KeyButMask::MOD4)) == 0
}

#[link(name = "X11")]
extern "C" {
    fn XOpenDisplay(name: *const c_char) -> *mut XDisplay;
    fn XCloseDisplay(dpy: *mut XDisplay) -> c_int;
    fn XSupportsLocale() -> c_int;
    fn XSetLocaleModifiers(mods: *const c_char) -> *mut c_char;
    fn XOpenIM(
        dpy: *mut XDisplay,
        rdb: *mut c_void,
        res_name: *const c_char,
        res_class: *const c_char,
    ) -> *mut XimOpaque;
    fn XCloseIM(im: *mut XimOpaque) -> c_int;
    fn XCreateIC(im: *mut XimOpaque, ...) -> *mut XicOpaque;
    fn XSetICValues(ic: *mut XicOpaque, ...) -> *mut c_char;
    fn XVaCreateNestedList(unused: c_int, ...) -> *mut c_void;
    fn XDestroyIC(ic: *mut XicOpaque);
    fn XSetICFocus(ic: *mut XicOpaque);
    fn XUnsetICFocus(ic: *mut XicOpaque);
    fn XFilterEvent(ev: *mut XEventBuf, window: c_ulong) -> c_int;
    fn Xutf8LookupString(
        ic: *mut XicOpaque,
        ev: *mut XKeyEvent,
        buffer: *mut c_char,
        bytes: c_int,
        keysym: *mut c_ulong,
        status: *mut c_int,
    ) -> c_int;
    fn XLookupString(
        ev: *mut XKeyEvent,
        buffer: *mut c_char,
        bytes: c_int,
        keysym: *mut c_ulong,
        status: *mut c_void,
    ) -> c_int;
    fn XInternalConnectionNumbers(
        dpy: *mut XDisplay,
        fd_list: *mut *mut c_int,
        count: *mut c_int,
    ) -> c_int;
    fn XProcessInternalConnection(dpy: *mut XDisplay, fd: c_int);
    fn XFree(data: *mut c_void) -> c_int;
    fn XPending(dpy: *mut XDisplay) -> c_int;
    fn XNextEvent(dpy: *mut XDisplay, ev: *mut XEventBuf) -> c_int;
}

/// R8: 移出 GTK 后进程默认停留在 "C" locale，启动 XIM 前显式初始化
/// `LC_CTYPE` 并校验 `XSupportsLocale()`，失败时安全回退 UTF-8 locale。
unsafe fn ensure_x11_locale() -> bool {
    let _ = libc::setlocale(libc::LC_CTYPE, c"".as_ptr());
    if XSupportsLocale() != 0 {
        return true;
    }
    for fallback in [c"C.UTF-8", c"en_US.UTF-8"] {
        let _ = libc::setlocale(libc::LC_CTYPE, fallback.as_ptr());
        if XSupportsLocale() != 0 {
            return true;
        }
    }
    false
}

/// IM 回放/提交的输出;文本进引擎,`Key` 回放经 `apply_xim_output` 仅分派
/// 按下事件(释放回放只用于 IM 按键追踪,见 `replayed_key_is_press`)。
enum XimOutput {
    Text(String),
    Key(XKeyEvent),
}

/// 回放按键是否有引擎语义:仅按下事件。IM 的 `IMFilterEventMask` 含
/// KeyReleaseMask,未被 IM 消费的释放事件也会经回放送回客户端;释放只在
/// IM 内用于按键状态追踪,按按下派发会二次触发文本与快捷键(退格/删除/
/// 撤销双执行,Enter/Esc 会意外结束编辑或选区会话)。
fn replayed_key_is_press(key: &XKeyEvent) -> bool {
    key.kind == X_KEY_PRESS
}

/// 打开的 XIM 文本输入通道:Xlib 独立连接 + IM/IC + 传输 fd。
/// `XOpenDisplay` 失败返回 None,壳回退核心键盘映射直输。
struct XimSession {
    dpy: *mut XDisplay,
    im: *mut XimOpaque,
    ic: *mut XicOpaque,
    /// IM 传输的内部连接 fd;就绪后交 `XProcessInternalConnection`。
    fds: Vec<c_int>,
}

impl Drop for XimSession {
    fn drop(&mut self) {
        unsafe {
            if !self.ic.is_null() {
                XUnsetICFocus(self.ic);
                XDestroyIC(self.ic);
            }
            if !self.im.is_null() {
                XCloseIM(self.im);
            }
            if !self.dpy.is_null() {
                XCloseDisplay(self.dpy);
            }
        }
    }
}

impl XimSession {
    /// 在独立 Xlib 连接上打开 XIM 并绑定选区窗;任一步失败只退回直输。
    fn open(window: xproto::Window) -> Option<Self> {
        unsafe {
            let locale_ok = ensure_x11_locale();
            let dpy = XOpenDisplay(ptr::null());
            if dpy.is_null() {
                return None;
            }
            let mut session = Self {
                dpy,
                im: ptr::null_mut(),
                ic: ptr::null_mut(),
                fds: Vec::new(),
            };
            if locale_ok {
                for modifier in XIM_MODIFIER_FALLBACKS {
                    if XSetLocaleModifiers(modifier.as_ptr()).is_null() {
                        continue;
                    }
                    let im = XOpenIM(dpy, ptr::null_mut(), ptr::null(), ptr::null());
                    if !im.is_null() {
                        session.im = im;
                        session.create_ic(window);
                        if !session.ic.is_null() {
                            break;
                        }
                        XCloseIM(im);
                        session.im = ptr::null_mut();
                    }
                }
            }
            session.refresh_fds();
            Some(session)
        }
    }

    fn poll_fds(&self) -> &[c_int] {
        &self.fds
    }

    /// XCreateIC(style=Nothing|Nothing + client/focus window，失败时回退 None|None)；
    /// 全部失败保持 ic=NULL。
    unsafe fn create_ic(&mut self, window: xproto::Window) {
        const XN_INPUT_STYLE: &[u8] = b"inputStyle\0";
        const XN_CLIENT_WINDOW: &[u8] = b"clientWindow\0";
        const XN_FOCUS_WINDOW: &[u8] = b"focusWindow\0";
        for style in [XIM_STYLE_NO_CLIENT_DRAW, XIM_STYLE_NONE_FALLBACK] {
            let ic = XCreateIC(
                self.im,
                XN_INPUT_STYLE.as_ptr().cast::<c_char>(),
                style,
                XN_CLIENT_WINDOW.as_ptr().cast::<c_char>(),
                window as c_ulong,
                XN_FOCUS_WINDOW.as_ptr().cast::<c_char>(),
                window as c_ulong,
                ptr::null::<c_char>(),
            );
            if !ic.is_null() {
                self.ic = ic;
                return;
            }
        }
    }

    /// 缓存 IM 传输 fd(Xlib 内部连接;数据由 XIM 协议层直读 socket)。
    unsafe fn refresh_fds(&mut self) {
        let mut list: *mut c_int = ptr::null_mut();
        let mut count: c_int = 0;
        if XInternalConnectionNumbers(self.dpy, &mut list, &mut count) != 0
            && !list.is_null()
            && count > 0
        {
            self.fds = std::slice::from_raw_parts(list, count as usize).to_vec();
        }
        if !list.is_null() {
            XFree(list.cast::<c_void>());
        }
    }

    /// 告知 IM 选区窗持有输入焦点。
    fn focus(&self) {
        if !self.ic.is_null() {
            unsafe { XSetICFocus(self.ic) };
        }
    }

    /// 退出文本输入态时释放 IC 焦点，避免 IM 在非输入态抢占快捷键。
    fn unfocus(&self) {
        if !self.ic.is_null() {
            unsafe { XUnsetICFocus(self.ic) };
        }
    }

    /// 尽力通知 XIM 候选窗位置（Fcitx5/IBus XIM 桥支持通过 `XNSpotLocation` 跟随光标）。
    fn set_spot_location(&self, x: i32, y: i32) {
        if self.ic.is_null() {
            return;
        }
        const XN_PREEDIT_ATTRIBUTES: &[u8] = b"preeditAttributes\0";
        const XN_SPOT_LOCATION: &[u8] = b"spotLocation\0";
        let spot = XPoint {
            x: x.clamp(i16::MIN as i32, i16::MAX as i32) as i16,
            y: y.clamp(i16::MIN as i32, i16::MAX as i32) as i16,
        };
        unsafe {
            let list = XVaCreateNestedList(
                0,
                XN_SPOT_LOCATION.as_ptr().cast::<c_char>(),
                &spot as *const XPoint,
                ptr::null::<c_char>(),
            );
            if !list.is_null() {
                let _ = XSetICValues(
                    self.ic,
                    XN_PREEDIT_ATTRIBUTES.as_ptr().cast::<c_char>(),
                    list,
                    ptr::null::<c_char>(),
                );
                XFree(list);
            }
        }
    }

    /// 把按键转发给 IM(XFilterEvent);返回 true 表示事件已被 IM 消费。
    /// 未被消费时事件可能被本地 compose 改写(keycode=0),调用方按改写后处理。
    fn forward_key(&mut self, key: &mut XKeyEvent, window: xproto::Window) -> bool {
        if self.ic.is_null() {
            return false;
        }
        key.display = self.dpy;
        let mut buf = XEventBuf::from_key(key);
        let filtered = unsafe { XFilterEvent(&mut buf, window as c_ulong) } != 0;
        if !filtered {
            *key = buf.key();
        }
        filtered
    }

    /// 轮询 IM 传输与 Xlib 队列:回放按键/提交文本以输出形式返回。
    /// `wait_ms` 仅作用第一轮(转发后等回放);其后只做非阻塞轮询。
    fn drain(&mut self, wait_ms: c_int) -> Vec<XimOutput> {
        let mut out = Vec::new();
        let mut first = true;
        loop {
            let timeout = if first { wait_ms } else { 0 };
            first = false;
            if !self.service_internal(timeout) {
                break;
            }
            self.collect(&mut out);
            if out.len() >= XIM_DRAIN_MAX_EVENTS {
                break;
            }
        }
        self.collect(&mut out);
        out
    }

    /// select/poll 语义:IM fd 就绪时交 Xlib 生成内部事件(回塞队列)。
    fn service_internal(&mut self, timeout_ms: c_int) -> bool {
        if self.fds.is_empty() {
            return false;
        }
        let mut pfds: Vec<libc::pollfd> = self
            .fds
            .iter()
            .map(|fd| libc::pollfd {
                fd: *fd,
                events: libc::POLLIN,
                revents: 0,
            })
            .collect();
        let ready =
            unsafe { libc::poll(pfds.as_mut_ptr(), pfds.len() as libc::nfds_t, timeout_ms) };
        if ready <= 0 {
            return false;
        }
        for pfd in &pfds {
            if pfd.revents & libc::POLLIN != 0 {
                unsafe { XProcessInternalConnection(self.dpy, pfd.fd) };
            }
        }
        true
    }

    /// 清空 Xlib 队列:协议事件先过 `XFilterEvent`,回放/提交转输出。
    fn collect(&mut self, out: &mut Vec<XimOutput>) {
        loop {
            if out.len() >= XIM_DRAIN_MAX_EVENTS {
                return;
            }
            if unsafe { XPending(self.dpy) } <= 0 {
                return;
            }
            let mut buf = XEventBuf::zeroed();
            unsafe { XNextEvent(self.dpy, &mut buf) };
            let key = buf.key();
            let filtered = unsafe { XFilterEvent(&mut buf, 0) } != 0;
            if key.kind == X_KEY_PRESS && key.keycode == 0 {
                // 提交串:keycode=0 的合成事件,查 lookup 取文本。
                if let Some(text) = self.lookup_utf8(&buf.key()) {
                    out.push(XimOutput::Text(text));
                }
            } else if !filtered && (key.kind == X_KEY_PRESS || key.kind == X_KEY_RELEASE) {
                // 释放回放同样收集,但分派时按 kind 忽略(见 replayed_key_is_press)。
                out.push(XimOutput::Key(key));
            }
        }
    }

    /// 文本输入:XIM 打开时走 Xutf8LookupString(含组合/提交),否则回退
    /// XLookupString 的 keysym 直映射。IME 不可用不影响其余交互。
    fn text_for(&self, key: &XKeyEvent) -> Option<String> {
        if !self.ic.is_null() {
            if let Some(text) = self.lookup_utf8(key) {
                if !text.is_empty() {
                    return Some(text);
                }
            }
        }
        self.lookup_direct(key)
    }

    /// Xutf8LookupString:提交串与直输文本统一 UTF-8;缓冲区不足时扩容量试。
    fn lookup_utf8(&self, key: &XKeyEvent) -> Option<String> {
        if self.ic.is_null() {
            return None;
        }
        let mut event = *key;
        event.display = self.dpy;
        let mut size = 64usize;
        loop {
            let mut bytes = vec![0u8; size];
            let mut keysym: c_ulong = 0;
            let mut status: c_int = 0;
            let n = unsafe {
                Xutf8LookupString(
                    self.ic,
                    &mut event,
                    bytes.as_mut_ptr().cast::<c_char>(),
                    bytes.len() as c_int,
                    &mut keysym,
                    &mut status,
                )
            };
            if status == X_BUFFER_OVERFLOW && size < 4096 {
                size *= 4;
                continue;
            }
            if n <= 0 {
                return None;
            }
            let len = (n as usize).min(bytes.len());
            return Some(String::from_utf8_lossy(&bytes[..len]).into_owned());
        }
    }

    /// 无 IC 时的直输:XLookupString 取 keysym,再用 keysym→字符映射,
    /// 避免依赖 locale 编码。
    fn lookup_direct(&self, key: &XKeyEvent) -> Option<String> {
        let mut event = *key;
        event.display = self.dpy;
        let mut buf = [0 as c_char; 8];
        let mut keysym: c_ulong = 0;
        let n = unsafe {
            XLookupString(
                &mut event,
                buf.as_mut_ptr(),
                buf.len() as c_int,
                &mut keysym,
                ptr::null_mut(),
            )
        };
        if let Some(ch) = keysym_to_char(keysym as u32) {
            return Some(ch.to_string());
        }
        if n > 0 {
            let bytes = unsafe {
                std::slice::from_raw_parts(buf.as_ptr().cast::<u8>(), (n as usize).min(buf.len()))
            };
            if let Ok(text) = std::str::from_utf8(bytes) {
                let text = text.trim_end_matches('\0');
                if !text.is_empty() {
                    return Some(text.to_string());
                }
            }
        }
        None
    }
}

/// keysym → 可提交字符:ASCII/拉丁文与 Unicode 段(0x01000000+码点);
/// 功能键/方向键等 XK_* 段不产生文本。
fn keysym_to_char(keysym: u32) -> Option<char> {
    let code = if keysym >= 0x0100_0000 {
        keysym & 0x00ff_ffff
    } else {
        keysym
    };
    let printable = keysym >= 0x0100_0000 || matches!(code, 0x20..=0x7e | 0xa0..=0xff);
    if !printable {
        return None;
    }
    char::from_u32(code).filter(|ch| !ch.is_control())
}

/// 按当前 Shift 状态从核心键盘表取 keysym 并映射为直输字符。
fn direct_text_from_map(keyboard: &KeyboardMap, key: &XKeyEvent) -> Option<String> {
    let shift = key.state & u32::from(KeyButMask::SHIFT) != 0;
    keyboard
        .keysym_for(key.keycode as u8, shift)
        .and_then(keysym_to_char)
        .map(|ch| ch.to_string())
}

/// 驱动一次原生覆盖层会话(区域/窗口/整帧工作区):创建 override-redirect
/// 全屏窗并泵事件直到引擎终态。
pub fn pick_workspace(
    frame: &Frame,
    monitor: &MonitorGeom,
    request: WorkspaceRequest,
    flags: FeatureFlags,
    annotation_options: AnnotationOptions,
    hooks: ShellHooks,
) -> Result<WorkspaceOutcome, CaptureError> {
    let composer = Composer::new(frame)?.with_workspace_fixed(request.mode.is_fixed());
    let (frame_w, frame_h) = composer.size();
    let width = frame_w.min(monitor.physical_width).max(1) as i32;
    let height = frame_h.min(monitor.physical_height).max(1) as i32;
    let bytes = frame.rgba.len();

    let (conn, screen_num) = x11rb::connect(None).map_err(|_| shell_unavailable())?;
    let screen = &conn.setup().roots[screen_num];
    let depth = screen.root_depth;
    // 呈现打包假设 32bpp/32bit 扫描对齐;其它格式显式报错而非输出错图。
    let format = conn
        .setup()
        .pixmap_formats
        .iter()
        .find(|format| format.depth == depth)
        .ok_or_else(|| CaptureError::api("error.capture.x11_pixel_format"))?;
    if format.bits_per_pixel != 32 || format.scanline_pad != 32 {
        return Err(CaptureError::api(
            "error.capture.x11_pixel_format_unsupported",
        ));
    }
    let layout = root_visual_layout(conn.setup(), screen)
        .ok_or_else(|| CaptureError::api("error.capture.x11_visual_format"))?;
    let keyboard = KeyboardMap::new(&conn)?;

    let window = conn.generate_id().map_err(|_| id_failed())?;
    let gc = conn.generate_id().map_err(|_| id_failed())?;
    let surface = Surface {
        conn: &conn,
        window,
        gc,
        depth,
    };

    conn.create_window(
        COPY_DEPTH_FROM_PARENT,
        window,
        screen.root,
        monitor.physical_x as i16,
        monitor.physical_y as i16,
        width as u16,
        height as u16,
        0,
        WindowClass::INPUT_OUTPUT,
        COPY_FROM_PARENT,
        &CreateWindowAux::new()
            .override_redirect(1)
            .save_under(1)
            .background_pixmap(NONE)
            .event_mask(
                EventMask::EXPOSURE
                    | EventMask::BUTTON_PRESS
                    | EventMask::BUTTON_RELEASE
                    | EventMask::POINTER_MOTION
                    | EventMask::KEY_PRESS
                    | EventMask::KEY_RELEASE,
            ),
    )
    .map_err(|_| window_failed())?
    .check()
    .map_err(|_| window_failed())?;
    conn.create_gc(gc, window, &CreateGCAux::new())
        .map_err(|_| window_failed())?
        .check()
        .map_err(|_| window_failed())?;

    // 光标集:Crosshair 为 pixmap 双色十字,其余为字体字形;
    // 字体/字形缺失时对应提示退回服务器默认指针(不阻断交互)。
    let cursors = CursorSet::build(&conn, frame.scale);
    let grab_cursor = cursors.cursor(CursorHint::Crosshair);

    // R21 文本输入:独立 Xlib 连接上开 XIM(XOpenIM/XCreateIC);失败只失去
    // IME,直输仍回退核心键盘映射。文字工具在 X11 原生壳始终可用。
    let xim = XimSession::open(window);
    let mut annotation_options = annotation_options;
    annotation_options.text_input = true;

    // 管道先于 worker/state:函数返回时先丢 worker(不 join),再关唤醒 fd。
    let snap_context = SnapContext::new(
        (monitor.physical_x, monitor.physical_y),
        (monitor.logical_x, monitor.logical_y),
        frame.scale,
    );
    let wake = SnapWake::open();
    let worker = SnapWorker::spawn(FrameSnap::new(
        crate::capture::snap::platform_provider(),
        snap_context,
        (width as u32, height as u32),
    ));
    let mut state = ShellState {
        hooks,
        canvas: Canvas {
            // 注入冻结帧 DPI 缩放:chrome(放大镜面板)光标命中需要。
            engine: SelectionEngine::new(width as u32, height as u32, flags)
                .with_scale(frame.scale)
                .with_workspace(request)
                .with_annotation_options(annotation_options)
                // R7:只记录能力。命中在 worker 上执行;不可用时请求得到空栈。
                // Wayland 不走本壳(见 linux_wayland.rs),由各自路径处理。
                .with_snap(crate::capture::snap::platform_provider(), snap_context),
            composer,
            scratch: vec![0; bytes],
            present: create_present_buffer(&conn, bytes),
            width,
            height,
            layout,
            last_scene: None,
        },
        cursors,
        cursor_hint: Some(CursorHint::Crosshair),
        outcome: None,
        window_outcome: None,
        timing: std::env::var_os("CROPMARK_CAPTURE_TIMING").is_some(),
        xim,
        xim_focused: false,
        snap: Some(worker),
    };

    // 窗口光标兜底:抓取失败时窗口属性仍能显示十字(与抓取光标一致)。
    if grab_cursor != NONE {
        let _ = conn.change_window_attributes(
            window,
            &ChangeWindowAttributesAux::new().cursor(grab_cursor),
        );
    }

    // 首帧合成前种子化。QueryPointer(root) 失败、指针不在本屏或落在帧外时
    // 保持光标无效,避免把 (0,0) 画成放大镜。此处不查询吸附。
    let root = screen.root;
    seed_pointer_before_present(
        &mut state.canvas.engine,
        query_root_pointer(&conn, root),
        monitor.physical_x,
        monitor.physical_y,
    );
    // 种子本身不查吸附。有效指针只入队,首帧不等待命中。
    if state.canvas.engine.cursor_valid() {
        let (x, y) = state.canvas.engine.cursor();
        let _ = state
            .canvas
            .engine
            .handle_event(InputEvent::PointerMove { x, y });
        submit_snap(&mut state);
    }

    // 首帧先合成并写入窗口再映射,避免映射瞬间闪黑(ADR-007:合成只在
    // 引擎 Redraw 时发生,Expose 直接呈现缓存)。
    present(&mut state, &surface);
    conn.map_window(window).map_err(|_| window_failed())?;
    let _ = conn.flush();
    // 映射成功后注册活动壳:取消原子经服务器全局 intern,关闭请求从任意
    // 连接发送;窗口在收尾处销毁后才清除注册。
    let cancel_atom = conn
        .intern_atom(false, b"CROPMARK_SHELL_CANCEL")
        .ok()
        .and_then(|cookie| cookie.reply().ok())
        .map(|reply| reply.atom)
        .unwrap_or(0);
    ACTIVE_SHELL_WINDOW.store(window, Ordering::SeqCst);
    ACTIVE_SHELL_CANCEL_ATOM.store(cancel_atom, Ordering::SeqCst);
    grab_inputs(&conn, window, grab_cursor);
    // R8: XIM 焦点仅在文本输入态（accepts_text_input()）按需激活，
    // 启动处于普通框选/选窗态时不聚焦 IC，避免输入法拦截全局快捷键。
    sync_xim_state(&mut state);
    let _ = conn.flush();

    pump_until_done(&mut state, &surface, &keyboard, wake.as_ref());

    // 收尾:解除抓取、销毁资源;呈现段的 server 侧 attach 在此释放。
    let _ = conn.ungrab_keyboard(CURRENT_TIME);
    let _ = conn.ungrab_pointer(CURRENT_TIME);
    let _ = conn.destroy_window(window);
    ACTIVE_SHELL_WINDOW.store(0, Ordering::SeqCst);
    ACTIVE_SHELL_CANCEL_ATOM.store(0, Ordering::SeqCst);
    let _ = conn.free_gc(gc);
    state.cursors.free(&conn);
    if let PresentBuffer::Shm(segment) = &state.canvas.present {
        let _ = conn.shm_detach(segment.seg);
    }
    let _ = conn.flush();
    Ok(match state.outcome.take() {
        Some(outcome) => WorkspaceOutcome::Region(outcome),
        None => match state.window_outcome.take() {
            Some(window) => WorkspaceOutcome::Window(window),
            None => WorkspaceOutcome::Region(RegionOutcome::Cancelled),
        },
    })
}

/// X11 `QueryPointer` 根坐标是 i16。负的副屏原点必须符号扩展。
fn root_coord(value: i16) -> i32 {
    i32::from(value)
}

/// 根窗口指针 → 选区帧像素。
///
/// 减去显示器物理原点。点不在半开帧 `[0, frame)` 内时返回 `None`:
/// `seed_cursor` 会把越界点钳到边缘并标成有效,首帧就会画错位置的放大镜。
/// 帧内再钳到最后一个可采样像素。坐标已是 X11 物理像素,不乘 `frame.scale`。
fn map_root_pointer_to_frame(
    root_x: i32,
    root_y: i32,
    origin_x: i32,
    origin_y: i32,
    frame_w: u32,
    frame_h: u32,
) -> Option<(i32, i32)> {
    let frame_w = frame_w.max(1);
    let frame_h = frame_h.max(1);
    let x = i64::from(root_x) - i64::from(origin_x);
    let y = i64::from(root_y) - i64::from(origin_y);
    if x < 0 || y < 0 || x >= i64::from(frame_w) || y >= i64::from(frame_h) {
        return None;
    }
    let max_x = i64::from(frame_w) - 1;
    let max_y = i64::from(frame_h) - 1;
    Some((
        i32::try_from(x.clamp(0, max_x)).ok()?,
        i32::try_from(y.clamp(0, max_y)).ok()?,
    ))
}

/// `present` / `map_window` 之前种子化。
/// `pointer == None` 表示 `QueryPointer(root)` 失败或指针不在本 X screen。
fn seed_pointer_before_present(
    engine: &mut SelectionEngine,
    pointer: Option<(i32, i32)>,
    origin_x: i32,
    origin_y: i32,
) {
    let Some((root_x, root_y)) = pointer else {
        return;
    };
    let (width, height) = engine.size();
    if let Some((x, y)) =
        map_root_pointer_to_frame(root_x, root_y, origin_x, origin_y, width, height)
    {
        engine.seed_cursor(x, y);
    }
}

fn query_root_pointer(conn: &RustConnection, root: xproto::Window) -> Option<(i32, i32)> {
    let reply = conn.query_pointer(root).ok()?.reply().ok()?;
    if !reply.same_screen {
        return None;
    }
    Some((root_coord(reply.root_x), root_coord(reply.root_y)))
}

fn shell_unavailable() -> CaptureError {
    CaptureError::unavailable("error.capture.x11_connect")
}

fn id_failed() -> CaptureError {
    CaptureError::api("error.capture.x11_alloc")
}

fn window_failed() -> CaptureError {
    CaptureError::api("error.capture.window_open")
}

/// 从 allowed_depths 找根视觉的掩码,生成像素打包布局。
fn root_visual_layout(setup: &Setup, screen: &Screen) -> Option<VisualLayout> {
    let visual = screen
        .allowed_depths
        .iter()
        .find(|depth| depth.depth == screen.root_depth)?
        .visuals
        .iter()
        .find(|visual: &&Visualtype| visual.visual_id == screen.root_visual)?;
    if visual.red_mask | visual.green_mask | visual.blue_mask == 0 {
        return None;
    }
    Some(VisualLayout {
        red: ChannelPack::new(visual.red_mask),
        green: ChannelPack::new(visual.green_mask),
        blue: ChannelPack::new(visual.blue_mask),
        msb_first: setup.image_byte_order == ImageOrder::MSB_FIRST,
    })
}

/// 抓取指针与键盘,保证选区期间独占输入;失败仅记录(鼠标路径仍可用)。
fn grab_inputs(conn: &RustConnection, window: xproto::Window, cursor: xproto::Cursor) {
    let pointer = conn
        .grab_pointer(
            false,
            window,
            EventMask::BUTTON_PRESS | EventMask::BUTTON_RELEASE | EventMask::POINTER_MOTION,
            GrabMode::ASYNC,
            GrabMode::ASYNC,
            window,
            cursor,
            CURRENT_TIME,
        )
        .ok()
        .and_then(|cookie| cookie.reply().ok())
        .map(|reply| reply.status == GrabStatus::SUCCESS);
    let keyboard = conn
        .grab_keyboard(
            false,
            window,
            CURRENT_TIME,
            GrabMode::ASYNC,
            GrabMode::ASYNC,
        )
        .ok()
        .and_then(|cookie| cookie.reply().ok())
        .map(|reply| reply.status == GrabStatus::SUCCESS);
    if std::env::var_os("CROPMARK_CAPTURE_TIMING").is_some() {
        eprintln!("Cropmark X11 grabs: pointer={pointer:?}, keyboard={keyboard:?}");
    }
}

/// MIT-SHM 探测:扩展存在 + 段 attach 成功才启用;否则回退 socket 缓冲。
fn create_present_buffer(conn: &RustConnection, len: usize) -> PresentBuffer {
    match create_shm_segment(conn, len) {
        Some(segment) => PresentBuffer::Shm(segment),
        None => PresentBuffer::Socket(vec![0; len]),
    }
}

/// 建共享内存段并 attach 到 X server(checked:attach 失败立即回退)。
fn create_shm_segment(conn: &RustConnection, len: usize) -> Option<ShmSegment> {
    let present = conn
        .extension_information(shm::X11_EXTENSION_NAME)
        .ok()
        .flatten()
        .is_some();
    if !present || len == 0 {
        return None;
    }
    unsafe {
        let shmid = libc::shmget(libc::IPC_PRIVATE, len, libc::IPC_CREAT | 0o600);
        if shmid < 0 {
            return None;
        }
        let addr = libc::shmat(shmid, std::ptr::null(), 0) as *mut u8;
        if addr as isize == -1 || addr.is_null() {
            let _ = libc::shmctl(shmid, libc::IPC_RMID, std::ptr::null_mut());
            return None;
        }
        // 标记删除:两侧 detach 后自动回收,进程崩溃也不残留。
        let _ = libc::shmctl(shmid, libc::IPC_RMID, std::ptr::null_mut());
        // shmat 之后的任何失败都必须解除本进程映射,否则段标记了 IPC_RMID
        // 也要等到进程退出才回收(本函数可能每帧重试,泄漏会累积)。
        let Ok(seg) = conn.generate_id() else {
            let _ = libc::shmdt(addr.cast());
            return None;
        };
        let attach_failed = match conn.shm_attach(seg, shmid as u32, false) {
            Ok(cookie) => cookie.check().is_err(),
            Err(_) => true,
        };
        if attach_failed {
            let _ = libc::shmdt(addr.cast());
            return None;
        }
        Some(ShmSegment { seg, addr, len })
    }
}

/// 手动泵事件直到引擎给出终态;连接错误按取消处理(会话层恢复原状)。
///
/// 不调用 `wait_for_event`:那会把 UI 钉在 X 事件上,吸附结果无法及时重绘。
/// 先排空已缓冲事件,再 `poll` X fd、结果管道与 XIM,超时 `SNAP_POLL_TIMEOUT_MS`。
/// worker 卡在自己的 X 连接上时,本循环仍处理 Esc/拖选,并且不 join。
fn pump_until_done(
    state: &mut ShellState,
    surface: &Surface<'_>,
    keyboard: &KeyboardMap,
    wake: Option<&SnapWake>,
) {
    let x_fd = surface.conn.stream().as_raw_fd();
    loop {
        match drain_x_events(state, surface, keyboard) {
            Ok(true) | Err(()) => return,
            Ok(false) => {}
        }
        if flush_xim(state, surface, keyboard) {
            return;
        }
        apply_ready_snap(state, surface);
        let _ = surface.conn.flush();
        if !wait_shell_io(x_fd, wake, state) {
            return;
        }
    }
}

fn drain_x_events(
    state: &mut ShellState,
    surface: &Surface<'_>,
    keyboard: &KeyboardMap,
) -> Result<bool, ()> {
    loop {
        match surface.conn.poll_for_event() {
            Ok(Some(event)) => {
                if handle_shell_event(state, surface, keyboard, event) {
                    return Ok(true);
                }
            }
            Ok(None) => return Ok(false),
            Err(_) => return Err(()),
        }
    }
}

fn sync_x11_modifiers(state: &mut ShellState, surface: &Surface<'_>, mask: u16) {
    let shift = mask & u16::from(KeyButMask::SHIFT) != 0;
    let ctrl = mask & u16::from(KeyButMask::CONTROL) != 0;
    let alt = mask & u16::from(KeyButMask::MOD1) != 0;
    let _ = feed_event(
        state,
        surface,
        InputEvent::ModifiersChanged { shift, ctrl, alt },
    );
}

fn modifier_mask_after_key(
    keyboard: &KeyboardMap,
    keycode: u8,
    prev_mask: u16,
    pressed: bool,
) -> Option<u16> {
    let bit = match keyboard.plain_keysym(keycode)? {
        XK_SHIFT_L | XK_SHIFT_R => u16::from(KeyButMask::SHIFT),
        XK_CONTROL_L | XK_CONTROL_R => u16::from(KeyButMask::CONTROL),
        XK_ALT_L | XK_ALT_R => u16::from(KeyButMask::MOD1),
        _ => return None,
    };
    Some(if pressed {
        prev_mask | bit
    } else {
        prev_mask & !bit
    })
}

fn handle_shell_event(
    state: &mut ShellState,
    surface: &Surface<'_>,
    keyboard: &KeyboardMap,
    event: XEvent,
) -> bool {
    match event {
        XEvent::ButtonPress(e) => {
            sync_x11_modifiers(state, surface, u16::from(e.state));
            match e.detail {
                1 => feed_event(
                    state,
                    surface,
                    InputEvent::LeftDown {
                        x: e.event_x as i32,
                        y: e.event_y as i32,
                    },
                ),
                3 => feed_event(
                    state,
                    surface,
                    InputEvent::RightDown {
                        x: e.event_x as i32,
                        y: e.event_y as i32,
                    },
                ),
                // R7:滚轮按钮 4/5 在命中栈父子层级间切换高亮(引擎在无高亮
                // 时忽略)。不等待 worker。
                4 => feed_event(state, surface, InputEvent::Wheel { delta: 1 }),
                5 => feed_event(state, surface, InputEvent::Wheel { delta: -1 }),
                _ => false,
            }
        }
        XEvent::ButtonRelease(e) if e.detail == 1 => {
            sync_x11_modifiers(state, surface, u16::from(e.state));
            feed_event(
                state,
                surface,
                InputEvent::LeftUp {
                    x: e.event_x as i32,
                    y: e.event_y as i32,
                },
            )
        }
        XEvent::MotionNotify(e) => {
            sync_x11_modifiers(state, surface, u16::from(e.state));
            feed_event(
                state,
                surface,
                InputEvent::PointerMove {
                    x: e.event_x as i32,
                    y: e.event_y as i32,
                },
            )
        }
        XEvent::KeyPress(e) => {
            if let Some(next_mask) = modifier_mask_after_key(keyboard, e.detail, u16::from(e.state), true) {
                sync_x11_modifiers(state, surface, next_mask);
            } else {
                sync_x11_modifiers(state, surface, u16::from(e.state));
            }
            handle_key_press(state, surface, keyboard, &e)
        }
        XEvent::KeyRelease(e) => {
            if let Some(next_mask) = modifier_mask_after_key(keyboard, e.detail, u16::from(e.state), false) {
                sync_x11_modifiers(state, surface, next_mask);
            }
            handle_key_release(state, surface, keyboard, &e)
        }
        // 无效验请求的错误回执会以事件形式送达;选区窗的绘制/抓取
        // 请求均为尽力而为,忽略错误继续泵。
        XEvent::Error(_) => false,
        // stale 重置的关闭请求:取消本壳,结果由会话层代际校验丢弃。
        XEvent::ClientMessage(e) => {
            if e.type_ == ACTIVE_SHELL_CANCEL_ATOM.load(Ordering::SeqCst) {
                state.outcome = Some(RegionOutcome::Cancelled);
                true
            } else {
                false
            }
        }
        // Expose:直接呈现缓存位图,不重合成(ADR-007)。
        XEvent::Expose(_) => {
            put_frame(surface, &state.canvas);
            false
        }
        _ => false,
    }
}

/// 等 X/管道/XIM。返回 false 表示壳连接断开,按取消离开。
fn wait_shell_io(x_fd: i32, wake: Option<&SnapWake>, state: &ShellState) -> bool {
    let xim_fds: Vec<c_int> = state
        .xim
        .as_ref()
        .map(|xim| xim.poll_fds().to_vec())
        .unwrap_or_default();
    let mut pfds = shell_poll_fds(x_fd, wake.map(|item| item.read_fd), &xim_fds);
    let ready = unsafe {
        libc::poll(
            pfds.as_mut_ptr(),
            pfds.len() as libc::nfds_t,
            SNAP_POLL_TIMEOUT_MS,
        )
    };
    if ready < 0 {
        return std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR);
    }
    if let Some(wake) = wake {
        let signaled = pfds.iter().any(|pfd| {
            pfd.fd == wake.read_fd && (pfd.revents & (libc::POLLIN | libc::POLLHUP)) != 0
        });
        if signaled {
            wake.drain();
        }
    }
    !pfds
        .first()
        .is_some_and(|pfd| pfd.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0)
}

/// 构造 IM 用的按键事件(display 由 XimSession 填入;坐标为物理像素)。
#[allow(clippy::too_many_arguments)]
fn key_event_for(
    surface: &Surface<'_>,
    kind: c_int,
    detail: u8,
    time: u32,
    event_x: i16,
    event_y: i16,
    root_x: i16,
    root_y: i16,
    state_mask: u16,
    root: xproto::Window,
) -> XKeyEvent {
    XKeyEvent {
        kind,
        serial: 0,
        send_event: 0,
        display: ptr::null_mut(),
        window: surface.window as c_ulong,
        root: root as c_ulong,
        subwindow: 0,
        time: time as c_ulong,
        x: event_x as c_int,
        y: event_y as c_int,
        x_root: root_x as c_int,
        y_root: root_y as c_int,
        state: state_mask as c_uint,
        keycode: detail as c_uint,
        same_screen: 1,
    }
}

/// 依 `engine.accepts_text_input()` 同步 XIM 焦点与候选窗位置。
fn sync_xim_state(state: &mut ShellState) {
    let accepts = state.canvas.engine.accepts_text_input();
    let caret = accepts.then(|| {
        let (x, y) = state.canvas.engine.text_caret().unwrap_or((0, 0));
        let line_h = state.canvas.engine.active_text_line_height().ceil() as i32;
        (x, y + line_h)
    });
    let Some(xim) = state.xim.as_ref() else {
        state.xim_focused = false;
        return;
    };
    if accepts != state.xim_focused {
        if accepts {
            xim.focus();
        } else {
            xim.unfocus();
        }
        state.xim_focused = accepts;
    }
    if let Some((x, y)) = caret {
        xim.set_spot_location(x, y);
    }
}

/// 按键:仅在文本输入态且非明确控制快捷键时交 IM 转发(被消费的按键由回放/提交
/// 输出继续处理),否则按壳内映射处理(Enter/Esc/Tab/Space/方向/Ctrl+K/C/S/Z/Y)。
fn handle_key_press(
    state: &mut ShellState,
    surface: &Surface<'_>,
    keyboard: &KeyboardMap,
    event: &xproto::KeyPressEvent,
) -> bool {
    let mut key = key_event_for(
        surface,
        X_KEY_PRESS,
        event.detail,
        event.time,
        event.event_x,
        event.event_y,
        event.root_x,
        event.root_y,
        u16::from(event.state),
        event.root,
    );
    let is_control_shortcut = keyboard
        .shortcut_key(event.detail, u16::from(event.state))
        .is_some();
    let forward_to_xim = should_forward_key_to_xim(
        state.canvas.engine.accepts_text_input(),
        u16::from(event.state),
        is_control_shortcut,
    );
    let (forwarded, outputs) = if forward_to_xim {
        match state.xim.as_mut() {
            Some(xim) => {
                let forwarded = xim.forward_key(&mut key, surface.window);
                (forwarded, xim.drain(XIM_KEY_DRAIN_MS))
            }
            None => (false, Vec::new()),
        }
    } else {
        (false, Vec::new())
    };
    let mut done = false;
    for output in outputs {
        done |= apply_xim_output(state, surface, keyboard, output);
    }
    if forwarded {
        sync_xim_state(state);
        return done;
    }
    done || handle_key_event(state, surface, keyboard, &key)
}

/// 释放事件仅在文本输入态供 IM 追踪按键状态;其回放不产生引擎动作。
fn handle_key_release(
    state: &mut ShellState,
    surface: &Surface<'_>,
    keyboard: &KeyboardMap,
    event: &xproto::KeyReleaseEvent,
) -> bool {
    if !state.canvas.engine.accepts_text_input() {
        return false;
    }
    let outputs = match state.xim.as_mut() {
        Some(xim) => {
            let mut key = key_event_for(
                surface,
                X_KEY_RELEASE,
                event.detail,
                event.time,
                event.event_x,
                event.event_y,
                event.root_x,
                event.root_y,
                u16::from(event.state),
                event.root,
            );
            let _ = xim.forward_key(&mut key, surface.window);
            xim.drain(0)
        }
        None => Vec::new(),
    };
    let mut done = false;
    for output in outputs {
        done |= apply_xim_output(state, surface, keyboard, output);
    }
    done
}

/// 应用 IM 输出:提交串进引擎(仅文本编辑态);回放按键只有按下事件进入
/// 壳内映射,释放事件(IM 按键追踪回放)直接忽略。
fn apply_xim_output(
    state: &mut ShellState,
    surface: &Surface<'_>,
    keyboard: &KeyboardMap,
    output: XimOutput,
) -> bool {
    match output {
        XimOutput::Text(text) => feed_text(state, surface, text),
        XimOutput::Key(key) => {
            if replayed_key_is_press(&key) {
                handle_key_event(state, surface, keyboard, &key)
            } else {
                false
            }
        }
    }
}

/// 非阻塞处理 IM 传输数据(与按键无直接对应的异步回放/提交)。
fn flush_xim(state: &mut ShellState, surface: &Surface<'_>, keyboard: &KeyboardMap) -> bool {
    let outputs = match state.xim.as_mut() {
        Some(xim) => xim.drain(0),
        None => Vec::new(),
    };
    let mut done = false;
    for output in outputs {
        done |= apply_xim_output(state, surface, keyboard, output);
    }
    done
}

/// 单次按键的壳内语义:逻辑键(含 Ctrl+Z/Y/K/C/S)与文本直输;控制键不插入文本。
fn handle_key_event(
    state: &mut ShellState,
    surface: &Surface<'_>,
    keyboard: &KeyboardMap,
    key: &XKeyEvent,
) -> bool {
    let shift = key.state & u32::from(KeyButMask::SHIFT) != 0;
    let ctrl = key.state & u32::from(KeyButMask::CONTROL) != 0;
    let alt = key.state & u32::from(KeyButMask::MOD1) != 0;
    let keycode = key.keycode as u8;
    let typing = state.canvas.engine.accepts_text_input();
    let logical = keyboard
        .shortcut_key(keycode, key.state as u16)
        .or_else(|| {
            let mapped = keyboard.logical_key(keycode);
            // 文本输入态（文字标注或窗口速搜抽屉）下字母键/空格属于输入内容；
            // Ctrl/Alt 组合也不作为工具/模式/取色/格式/切模式快捷键。
            if matches!(
                mapped,
                Some(
                    LogicalKey::Tool(_)
                        | LogicalKey::Mode(_)
                        | LogicalKey::CopyColor
                        | LogicalKey::CycleColorFormat
                        | LogicalKey::ToggleRuler
                        | LogicalKey::ToggleEyedropper
                        | LogicalKey::HistoryPrev
                        | LogicalKey::HistoryNext
                        | LogicalKey::Space
                )
            ) && (typing || ctrl || alt)
            {
                None
            } else {
                mapped
            }
        });
    if let Some(logical) = logical {
        if feed_event(
            state,
            surface,
            InputEvent::Key {
                key: logical,
                shift,
            },
        ) {
            return true;
        }
    }
    // 控制键不进入文本输入(与 Windows 壳丢弃 WM_CHAR 控制字符一致);
    // 修饰组合(Ctrl/Alt/Super)同样不产生文本。
    if key.state
        & (u32::from(KeyButMask::CONTROL)
            | u32::from(KeyButMask::MOD1)
            | u32::from(KeyButMask::MOD4))
        != 0
    {
        return false;
    }
    if logical.is_some() {
        return false;
    }
    // 非文本输入态时没有落点:直接跳过,避免无意义重合成。
    if !state.canvas.engine.accepts_text_input() {
        return false;
    }
    let text = match state.xim.as_ref() {
        Some(xim) => xim.text_for(key),
        None => direct_text_from_map(keyboard, key),
    };
    match text {
        Some(text) => feed_text(state, surface, text),
        None => false,
    }
}

/// 文本进入引擎(文字标注或窗口速搜抽屉;空串丢弃)。
fn feed_text(state: &mut ShellState, surface: &Surface<'_>, text: String) -> bool {
    if text.is_empty() || !state.canvas.engine.accepts_text_input() {
        return false;
    }
    feed_event(state, surface, InputEvent::Text(text))
}

/// 依引擎当前提示切换光标(X11 光标提示,ADR-5);提示未变时跳过。切换
/// 全部尽力而为:字体缺失、抓取不存在(BadGrab)等错误只会显示默认指针,
/// 不影响选择/确认/取消。
fn sync_cursor(state: &mut ShellState, surface: &Surface<'_>) {
    let (x, y) = state.canvas.engine.cursor();
    let hint = state.canvas.engine.cursor_for(x, y);
    if state.cursor_hint == Some(hint) {
        return;
    }
    state.cursor_hint = Some(hint);
    let cursor = state.cursors.cursor(hint);
    if cursor == NONE {
        return;
    }
    // 窗口属性覆盖"未抓取/抓取失败"时的指针;活动抓取(存在时)另经
    // ChangeActivePointerGrab 立即换光标,否则服务器回 BadGrab 错误事件,
    // 由泵内忽略。
    let _ = surface.conn.change_window_attributes(
        surface.window,
        &ChangeWindowAttributesAux::new().cursor(cursor),
    );
    let _ = surface.conn.change_active_pointer_grab(
        cursor,
        CURRENT_TIME,
        EventMask::BUTTON_PRESS | EventMask::BUTTON_RELEASE | EventMask::POINTER_MOTION,
    );
}

/// 与 Windows 壳同构的 EngineOutcome 处理:Redraw→重呈现、
/// Confirmed→Preview、Cancelled→取消、Action→会话侧完成或复制色值。
fn publish_notice(state: &mut ShellState) {
    if let Some(message) = state.canvas.engine.take_notice() {
        (state.hooks.notify)(&message);
    }
}

fn feed_event(state: &mut ShellState, surface: &Surface<'_>, event: InputEvent) -> bool {
    if matches!(
        event,
        InputEvent::Key {
            key: LogicalKey::PasteAction,
            ..
        }
    ) && state.canvas.engine.accepts_text_input()
    {
        let composing = state
            .canvas
            .engine
            .preedit_text()
            .is_some_and(|preedit| !preedit.is_empty());
        if !composing {
            if let Some(text) = (state.hooks.read_clipboard_text)() {
                if !text.is_empty() {
                    return feed_event(state, surface, InputEvent::Text(text));
                }
            }
        }
        return false;
    }
    let outcome = state.canvas.engine.handle_event(event);
    publish_notice(state);
    if let Some(enabled) = state.canvas.engine.take_window_shadow_change() {
        (state.hooks.set_window_shadow)(enabled);
    }
    if state.canvas.engine.take_pending_windows_load() {
        let windows = (state.hooks.load_windows)();
        state.canvas.engine.set_workspace_windows(windows);
    }
    sync_cursor(state, surface);
    sync_xim_state(state);
    // 请求交给 worker 后立刻返回;高亮在 poll 到结果时再 present。
    submit_snap(state);
    match outcome {
        EngineOutcome::Redraw => {
            present(state, surface);
            false
        }
        EngineOutcome::WindowSelected(index) => {
            if let Some(request) = window_capture_request(&mut state.canvas.engine, index) {
                state.window_outcome = Some(request);
                return true;
            }
            false
        }
        EngineOutcome::Confirmed(rect) => {
            state.outcome = Some(RegionOutcome::Preview(
                rect,
                state.canvas.engine.annotations().to_vec(),
            ));
            true
        }
        EngineOutcome::Cancelled => {
            state.outcome = Some(RegionOutcome::Cancelled);
            true
        }
        EngineOutcome::Action(action) => match action {
            SelectionAction::Annotate => {
                if let Some(outcome) = annotate_outcome(&state.canvas.engine) {
                    state.outcome = Some(outcome);
                    return true;
                }
                false
            }
            SelectionAction::Cancel => {
                // 引擎在菜单路径已把「取消」译为 Cancelled;此支仅为防御。
                state.outcome = Some(RegionOutcome::Cancelled);
                true
            }
            SelectionAction::CopyColor => {
                copy_color_value(state);
                false
            }
            // R1/R5:以当前选区开始长截图滚动会话,初始方向纵向。
            SelectionAction::LongCapture => {
                if let Some(rect) = state.canvas.engine.selection() {
                    let annotations = state.canvas.engine.annotations().to_vec();
                    state.outcome = Some(RegionOutcome::LongCapture(
                        rect,
                        annotations,
                        CaptureAxis::default(),
                    ));
                    return true;
                }
                false
            }
            // R3:以当前选区开始录制会话（非阻塞立即交由录屏就绪/倒计时流程处理）。
            SelectionAction::Recording => {
                if let Some(outcome) = recording_outcome(&state.canvas.engine) {
                    state.outcome = Some(outcome);
                    return true;
                }
                false
            }
            // R2:取字提交区域,工作区覆盖层打开后自动进入取字。
            SelectionAction::Ocr => {
                if let Some(outcome) = ocr_outcome(&state.canvas.engine) {
                    state.outcome = Some(outcome);
                    return true;
                }
                false
            }
            // R4:识别二维码提交区域,工作区覆盖层打开后自动开始本地识别。
            SelectionAction::Qr => {
                if let Some(outcome) = qr_outcome(&state.canvas.engine) {
                    state.outcome = Some(outcome);
                    return true;
                }
                false
            }
            // 标注工具条动作由引擎内部消费,不会到达这里;防御性忽略。
            SelectionAction::Tool(_)
            | SelectionAction::Mode(_)
            | SelectionAction::Undo
            | SelectionAction::Redo
            | SelectionAction::Delete
            | SelectionAction::More => false,
            quiet => {
                if let (Some(rect), Some(action)) =
                    (state.canvas.engine.selection(), quiet_action_for(quiet))
                {
                    state.outcome = Some(RegionOutcome::Quiet(
                        rect,
                        action,
                        state.canvas.engine.annotations().to_vec(),
                    ));
                    return true;
                }
                false
            }
        },
    }
}

/// 「标注」动作到壳结果的映射:引擎尚无选区时返回 None,会话继续等待。
fn annotate_outcome(engine: &SelectionEngine) -> Option<RegionOutcome> {
    engine
        .selection()
        .map(|rect| RegionOutcome::Annotate(rect, engine.annotations().to_vec()))
}

/// R2:「取字」动作到壳结果的映射;与「标注」同形,会话层据此置 pending_ocr。
fn ocr_outcome(engine: &SelectionEngine) -> Option<RegionOutcome> {
    engine
        .selection()
        .map(|rect| RegionOutcome::Ocr(rect, engine.annotations().to_vec()))
}

/// R4:「识别二维码」动作到壳结果的映射;会话层据此置 pending_qr。
fn qr_outcome(engine: &SelectionEngine) -> Option<RegionOutcome> {
    engine
        .selection()
        .map(|rect| RegionOutcome::Qr(rect, engine.annotations().to_vec()))
}

/// R3:「录屏」动作到壳结果的映射;会话层据此启动录制会话。
fn recording_outcome(engine: &SelectionEngine) -> Option<RegionOutcome> {
    engine
        .selection()
        .map(|rect| RegionOutcome::Recording(rect, engine.annotations().to_vec()))
}

/// 操作条/菜单动作到静默完成动作的映射;标注/取字/二维码/录屏/取消/复制色值
/// 与标注工具条动作不在此列。
fn quiet_action_for(action: SelectionAction) -> Option<QuietAction> {
    match action {
        SelectionAction::Copy => Some(QuietAction::Copy),
        SelectionAction::Save => Some(QuietAction::Save),
        SelectionAction::QuickSave => Some(QuietAction::QuickSave),
        SelectionAction::Pin => Some(QuietAction::Pin),
        SelectionAction::Annotate
        | SelectionAction::Ocr
        | SelectionAction::Qr
        | SelectionAction::Cancel
        | SelectionAction::CopyColor
        | SelectionAction::Tool(_)
        | SelectionAction::Mode(_)
        | SelectionAction::Undo
        | SelectionAction::Redo
        | SelectionAction::Delete
        | SelectionAction::LongCapture
        | SelectionAction::Recording
        | SelectionAction::More => None,
    }
}

/// C 键取色:按引擎光标与当前激活色值格式（HEX/RGB/HSL）采样并触发反馈。
fn copy_color_value(state: &mut ShellState) {
    let cursor = state.canvas.engine.cursor();
    if state.canvas.engine.ruler_active() {
        if let Some(readout) = state.canvas.composer.ruler_readout(
            cursor,
            state.canvas.engine.ruler_line(),
            state.canvas.engine.scale(),
        ) {
            (state.hooks.copy_color)(&readout, &readout);
        }
        return;
    }
    let pixel = state.canvas.composer.sample(cursor.0, cursor.1);
    let formatted = composer::format_color(pixel, state.canvas.engine.color_format());
    (state.hooks.copy_color)(&formatted, &formatted);
}

/// 单次合成耗时(仅 Redraw 路径调用;ADR-007 护栏的可观察基线)。
fn compose_canvas(canvas: &mut Canvas) -> Option<(Duration, composer::IntRect)> {
    let started = Instant::now();
    let (w, h) = canvas.composer.size();
    let expected = w as usize * h as usize * 4;
    // 壳侧防御:compose_* 要求 out 长度与冻结帧严格一致,越界会 panic;
    // 长度不符时跳过本次合成而非崩溃。
    if canvas.scratch.len() == expected && canvas.present.len() == expected {
        let scene = canvas.engine.scene();
        let overlay = canvas.engine.annotation_overlay();
        let dirty = if let Some(window_overlay) = canvas.engine.window_overlay() {
            canvas.composer.compose_into_dirty_window(
                &scene,
                &window_overlay,
                &mut canvas.scratch,
                canvas.last_scene.as_ref(),
            )
        } else {
            canvas.composer.compose_into_dirty(
                &scene,
                &overlay,
                &mut canvas.scratch,
                canvas.last_scene.as_ref(),
            )
        };
        let layout = canvas.layout;
        let present = canvas.present.as_mut_slice();
        pack_rgba_to_x_rect(&canvas.scratch, present, w as i32, h as i32, &layout, dirty);
        canvas.last_scene = Some(scene);
        return Some((started.elapsed(), dirty));
    }
    None
}

/// RGBA→X 像素打包:按根视觉掩码组像素值,再按服务器字节序写 4 字节单元。
/// 长度不齐时,剩余尾部不参与交换。
#[cfg(test)]
fn pack_rgba_to_x(src: &[u8], dst: &mut [u8], layout: &VisualLayout) {
    for (s, d) in src.chunks_exact(4).zip(dst.chunks_exact_mut(4)) {
        let pixel = layout.red.pack(s[0]) | layout.green.pack(s[1]) | layout.blue.pack(s[2]);
        if layout.msb_first {
            d[0] = (pixel >> 24) as u8;
            d[1] = (pixel >> 16) as u8;
            d[2] = (pixel >> 8) as u8;
            d[3] = pixel as u8;
        } else {
            d[0] = pixel as u8;
            d[1] = (pixel >> 8) as u8;
            d[2] = (pixel >> 16) as u8;
            d[3] = (pixel >> 24) as u8;
        }
    }
}

/// 仅打包脏矩形内的 RGBA→X 像素，避免每次移动扫完整屏。
fn pack_rgba_to_x_rect(
    src: &[u8],
    dst: &mut [u8],
    width: i32,
    height: i32,
    layout: &VisualLayout,
    rect: composer::IntRect,
) {
    if width <= 0 || height <= 0 || rect.is_empty() {
        return;
    }
    let stride = width as usize * 4;
    let y0 = rect.y.max(0) as usize;
    let y1 = rect.bottom().min(height) as usize;
    let x0 = rect.x.max(0) as usize;
    let x1 = rect.right().min(width) as usize;
    if y0 >= y1 || x0 >= x1 {
        return;
    }
    for y in y0..y1 {
        let row = y * stride;
        let start = row + x0 * 4;
        let end = row + x1 * 4;
        if end > src.len() || end > dst.len() {
            break;
        }
        for (s, d) in src[start..end]
            .chunks_exact(4)
            .zip(dst[start..end].chunks_exact_mut(4))
        {
            let pixel = layout.red.pack(s[0]) | layout.green.pack(s[1]) | layout.blue.pack(s[2]);
            if layout.msb_first {
                d[0] = (pixel >> 24) as u8;
                d[1] = (pixel >> 16) as u8;
                d[2] = (pixel >> 8) as u8;
                d[3] = pixel as u8;
            } else {
                d[0] = pixel as u8;
                d[1] = (pixel >> 8) as u8;
                d[2] = (pixel >> 16) as u8;
                d[3] = (pixel >> 24) as u8;
            }
        }
    }
}

/// 仅在引擎要求 Redraw 时重合成并上屏;Expose 路径直接呈现缓存位图。
fn present(state: &mut ShellState, surface: &Surface<'_>) {
    let started = if state.timing {
        Some(Instant::now())
    } else {
        None
    };
    let composed = compose_canvas(&mut state.canvas);
    if let Some((_, dirty)) = composed {
        put_frame_dirty(surface, &state.canvas, dirty);
    }
    if let Some(started) = started {
        eprintln!(
            "Cropmark overlay {}x{} present: compose+pack={:?}, total={:?}",
            state.canvas.width,
            state.canvas.height,
            composed.map(|(elapsed, _)| elapsed),
            started.elapsed()
        );
    }
}

/// 仅把脏矩形区域写入窗口：MIT-SHM 精确子矩形直传，socket 仅上传脏行带。
fn put_frame_dirty(surface: &Surface<'_>, canvas: &Canvas, dirty: composer::IntRect) {
    if dirty.is_empty() {
        return;
    }
    let x0 = dirty.x.clamp(0, canvas.width.max(0));
    let y0 = dirty.y.clamp(0, canvas.height.max(0));
    let x1 = dirty.right().clamp(x0, canvas.width.max(0));
    let y1 = dirty.bottom().clamp(y0, canvas.height.max(0));
    let w = x1 - x0;
    let h = y1 - y0;
    if w <= 0 || h <= 0 {
        return;
    }
    if x0 == 0 && y0 == 0 && w >= canvas.width && h >= canvas.height {
        put_frame(surface, canvas);
        return;
    }
    match &canvas.present {
        PresentBuffer::Shm(segment) => {
            let _ = surface.conn.shm_put_image(
                surface.window,
                surface.gc,
                canvas.width as u16,
                canvas.height as u16,
                x0 as u16,
                y0 as u16,
                w as u16,
                h as u16,
                x0 as i16,
                y0 as i16,
                surface.depth,
                u8::from(ImageFormat::Z_PIXMAP),
                false,
                segment.seg,
                0,
            );
        }
        PresentBuffer::Socket(buf) => {
            let stride = (canvas.width as usize).max(1) * 4;
            let end = y1 as usize * stride;
            if end <= buf.len() {
                let band_rows = (PUT_IMAGE_BAND_LIMIT / stride).max(1);
                let mut cur_y = y0 as usize;
                while cur_y < y1 as usize {
                    let rows = band_rows.min(y1 as usize - cur_y);
                    let row_start = cur_y * stride;
                    let row_end = (cur_y + rows) * stride;
                    let _ = surface.conn.put_image(
                        ImageFormat::Z_PIXMAP,
                        surface.window,
                        surface.gc,
                        canvas.width as u16,
                        rows as u16,
                        0,
                        cur_y as i16,
                        0,
                        surface.depth,
                        &buf[row_start..row_end],
                    );
                    cur_y += rows;
                }
            } else {
                put_frame(surface, canvas);
                return;
            }
        }
    }
    let _ = surface.conn.flush();
}

/// 把呈现缓冲写入窗口:MIT-SHM 单请求直传,回退路径按行分带 XPutImage。
fn put_frame(surface: &Surface<'_>, canvas: &Canvas) {
    match &canvas.present {
        PresentBuffer::Shm(segment) => {
            let _ = surface.conn.shm_put_image(
                surface.window,
                surface.gc,
                canvas.width as u16,
                canvas.height as u16,
                0,
                0,
                canvas.width as u16,
                canvas.height as u16,
                0,
                0,
                surface.depth,
                u8::from(ImageFormat::Z_PIXMAP),
                false,
                segment.seg,
                0,
            );
        }
        PresentBuffer::Socket(buf) => {
            put_image_banded(
                surface.conn,
                surface.window,
                surface.gc,
                surface.depth,
                canvas.width,
                canvas.height,
                buf,
            );
        }
    }
    let _ = surface.conn.flush();
}

/// XPutImage 分带上传:每带 ≤ `PUT_IMAGE_BAND_LIMIT`,适配保守的
/// max-request-length(4K 全帧 33MiB 会超过部分服务器的单请求上限)。
fn put_image_banded(
    conn: &RustConnection,
    window: xproto::Window,
    gc: xproto::Gcontext,
    depth: u8,
    width: i32,
    height: i32,
    data: &[u8],
) {
    let stride = (width as usize).max(1) * 4;
    if data.len() < stride * height as usize {
        return;
    }
    let band_rows = (PUT_IMAGE_BAND_LIMIT / stride).max(1);
    let mut y = 0usize;
    while y < height as usize {
        let rows = band_rows.min(height as usize - y);
        let start = y * stride;
        let end = (y + rows) * stride;
        let _ = conn.put_image(
            ImageFormat::Z_PIXMAP,
            window,
            gc,
            width as u16,
            rows as u16,
            0,
            y as i16,
            0,
            depth,
            &data[start..end],
        );
        y += rows;
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Condvar, Mutex};

    use super::*;
    use crate::capture::buffer::{accept_buffer, RawBuffer};
    use crate::capture::geometry::PhysicalRect;
    use crate::capture::selection::{CursorHint, EngineState};
    use crate::capture::snap::{
        SnapCapability, SnapHit, SnapKind, SnapProvider, SnapRect, SnapStack,
    };

    fn test_frame(width: u32, height: u32, scale: f64) -> Frame {
        let mut frame = accept_buffer(RawBuffer::ready(
            width,
            height,
            vec![80u8; (width * height * 4) as usize],
        ))
        .unwrap();
        frame.scale = scale;
        frame
    }

    fn engine_from_frame(frame: &Frame) -> SelectionEngine {
        SelectionEngine::new(frame.width, frame.height, FeatureFlags::default())
            .with_scale(frame.scale)
    }

    #[test]
    fn snap_wait_includes_x11_wakeup_and_xim_with_short_timeout() {
        assert!(SNAP_POLL_TIMEOUT_MS > 0 && SNAP_POLL_TIMEOUT_MS <= 32);
        let fds = shell_poll_fds(3, Some(7), &[9]);
        assert_eq!(fds.len(), 3);
        assert_eq!(fds[0].fd, 3);
        assert_eq!(fds[1].fd, 7);
        assert_eq!(fds[2].fd, 9);
        assert!(fds.iter().all(|fd| fd.events == libc::POLLIN));
        let x_only = shell_poll_fds(4, None, &[]);
        assert_eq!(x_only.len(), 1);
        assert_eq!(x_only[0].fd, 4);
    }

    #[derive(Debug)]
    struct HitGate {
        hits: Mutex<Vec<i32>>,
        hit_cv: Condvar,
        permits: Mutex<usize>,
        permit_cv: Condvar,
        done: Mutex<usize>,
        done_cv: Condvar,
    }

    impl HitGate {
        fn new() -> Self {
            Self {
                hits: Mutex::new(Vec::new()),
                hit_cv: Condvar::new(),
                permits: Mutex::new(0),
                permit_cv: Condvar::new(),
                done: Mutex::new(0),
                done_cv: Condvar::new(),
            }
        }

        fn record(&self, x: i32) {
            self.hits
                .lock()
                .unwrap_or_else(|err| err.into_inner())
                .push(x);
            self.hit_cv.notify_all();
        }

        fn wait_hits(&self, count: usize) {
            let mut hits = self.hits.lock().unwrap_or_else(|err| err.into_inner());
            let started = Instant::now();
            while hits.len() < count {
                let remaining = Duration::from_secs(2)
                    .checked_sub(started.elapsed())
                    .expect("timed out waiting for snap hits");
                let (guard, status) = self
                    .hit_cv
                    .wait_timeout(hits, remaining)
                    .unwrap_or_else(|err| err.into_inner());
                hits = guard;
                if status.timed_out() {
                    panic!("timed out waiting for {count} hits, saw {}", hits.len());
                }
            }
        }

        fn wait_permit(&self) {
            let mut permits = self.permits.lock().unwrap_or_else(|err| err.into_inner());
            while *permits == 0 {
                permits = self
                    .permit_cv
                    .wait(permits)
                    .unwrap_or_else(|err| err.into_inner());
            }
            *permits -= 1;
        }

        fn release(&self) {
            *self.permits.lock().unwrap_or_else(|err| err.into_inner()) += 1;
            self.permit_cv.notify_one();
        }

        fn mark_done(&self) {
            *self.done.lock().unwrap_or_else(|err| err.into_inner()) += 1;
            self.done_cv.notify_all();
        }

        fn wait_done(&self) {
            let mut done = self.done.lock().unwrap_or_else(|err| err.into_inner());
            let started = Instant::now();
            while *done == 0 {
                let remaining = Duration::from_secs(2)
                    .checked_sub(started.elapsed())
                    .expect("timed out waiting for snap hit to finish");
                let (guard, status) = self
                    .done_cv
                    .wait_timeout(done, remaining)
                    .unwrap_or_else(|err| err.into_inner());
                done = guard;
                if status.timed_out() {
                    panic!("timed out waiting for snap hit to finish");
                }
            }
        }
    }

    #[derive(Debug)]
    struct BlockingWindowProvider {
        gate: &'static HitGate,
    }

    impl SnapProvider for BlockingWindowProvider {
        fn capability(&self) -> SnapCapability {
            SnapCapability::WindowOnly {
                reason_key: "error.capture.snap_control_unavailable",
            }
        }

        fn hit(&self, _context: SnapContext, x: i32, y: i32) -> SnapStack {
            self.gate.record(x);
            self.gate.wait_permit();
            self.gate.mark_done();
            SnapStack::new(vec![SnapHit {
                kind: SnapKind::Window,
                rect: SnapRect::new(x, y, 40, 20),
                label: Some("dialog".into()),
            }])
        }
    }

    #[test]
    fn exchange_snap_submits_without_waiting_for_x11_hit() {
        let gate: &'static HitGate = Box::leak(Box::new(HitGate::new()));
        let provider: &'static BlockingWindowProvider =
            Box::leak(Box::new(BlockingWindowProvider { gate }));
        let context = SnapContext::new((0, 0), (0, 0), 1.0);
        let mut engine =
            SelectionEngine::new(200, 100, FeatureFlags::default()).with_snap(provider, context);
        let worker = SnapWorker::spawn(FrameSnap::new(provider, context, engine.size()));

        engine.handle_event(InputEvent::PointerMove { x: 12, y: 8 });
        let started = Instant::now();
        submit_snap_request(&mut engine, &worker);
        assert!(!apply_snap_results(&mut engine, &worker));
        assert!(started.elapsed() < Duration::from_millis(200));
        assert!(engine.snap_highlight().is_none());

        gate.wait_hits(1);
        gate.release();
        let result = worker
            .poll_timeout(Duration::from_secs(2))
            .expect("window hit");
        assert!(engine.apply_snap_result(result));
        assert_eq!(
            engine.snap_highlight(),
            Some(PhysicalRect {
                x: 12,
                y: 8,
                width: 40,
                height: 20,
            })
        );
    }

    #[test]
    fn dropping_the_snap_worker_does_not_wait_for_a_stuck_hit() {
        let gate: &'static HitGate = Box::leak(Box::new(HitGate::new()));
        let provider: &'static BlockingWindowProvider =
            Box::leak(Box::new(BlockingWindowProvider { gate }));
        let context = SnapContext::new((0, 0), (0, 0), 1.0);
        let worker = SnapWorker::spawn(FrameSnap::new(provider, context, (80, 60)));
        worker.submit(crate::capture::snap::SnapRequest {
            generation: 1,
            cursor: (3, 4),
        });
        gate.wait_hits(1);
        let started = Instant::now();
        drop(worker);
        assert!(started.elapsed() < Duration::from_millis(200));
        gate.release();
        gate.wait_done();
    }

    const XK_D_LOWER: u32 = 0x64;
    const XK_Q_LOWER: u32 = 0x71;

    /// min_keycode=8、每键 2 列的小键盘表:8=Return,9=Esc,10/11/12/13=方向,
    /// 14=c,17-21=Keypad Enter/方向,22='Q';shift 列(奇数索引)填 NoSymbol
    /// 验证回退,15 的第 0 列无效、16/22 不在引擎语义内。
    /// 'A'/'B' 已是工具快捷键,未映射字母改用 'D'/'Q'。
    fn test_keyboard_map() -> KeyboardMap {
        KeyboardMap {
            min_keycode: 8,
            per_keycode: 2,
            keysyms: vec![
                XK_RETURN,
                NO_SYMBOL,
                XK_ESCAPE,
                NO_SYMBOL,
                XK_LEFT,
                NO_SYMBOL,
                XK_UP,
                NO_SYMBOL,
                XK_RIGHT,
                NO_SYMBOL,
                XK_DOWN,
                NO_SYMBOL,
                XK_C_LOWER,
                NO_SYMBOL,
                NO_SYMBOL,
                XK_C_UPPER,
                NO_SYMBOL,
                XK_D_LOWER,
                XK_KP_ENTER,
                NO_SYMBOL,
                XK_KP_LEFT,
                NO_SYMBOL,
                XK_KP_UP,
                NO_SYMBOL,
                XK_KP_RIGHT,
                NO_SYMBOL,
                XK_KP_DOWN,
                NO_SYMBOL,
                XK_Q_LOWER,
                NO_SYMBOL,
            ],
        }
    }

    #[test]
    fn keysyms_map_to_engine_logical_keys() {
        let map = test_keyboard_map();
        assert_eq!(map.logical_key(8), Some(LogicalKey::Enter));
        assert_eq!(map.logical_key(9), Some(LogicalKey::Escape));
        assert_eq!(map.logical_key(10), Some(LogicalKey::ArrowLeft));
        assert_eq!(map.logical_key(11), Some(LogicalKey::ArrowUp));
        assert_eq!(map.logical_key(12), Some(LogicalKey::ArrowRight));
        assert_eq!(map.logical_key(13), Some(LogicalKey::ArrowDown));
        assert_eq!(map.logical_key(14), Some(LogicalKey::CopyColor));
        // 15:第 0 列 NoSymbol 回退到第 1 列(大写 C 同样是取字键)。
        assert_eq!(map.logical_key(15), Some(LogicalKey::CopyColor));
        // 16:'D' 为选区吸管快捷键;17-21:数字小键盘的 Enter/方向键与主键盘同义。
        assert_eq!(map.logical_key(16), Some(LogicalKey::ToggleEyedropper));
        assert_eq!(map.logical_key(17), Some(LogicalKey::Enter));
        assert_eq!(map.logical_key(18), Some(LogicalKey::ArrowLeft));
        assert_eq!(map.logical_key(19), Some(LogicalKey::ArrowUp));
        assert_eq!(map.logical_key(20), Some(LogicalKey::ArrowRight));
        assert_eq!(map.logical_key(21), Some(LogicalKey::ArrowDown));
        // 22:'Q' 不在引擎语义内;23:超出表尾。
        assert_eq!(map.logical_key(22), None);
        assert_eq!(map.logical_key(23), None);
        // 超出键盘表范围。
        assert_eq!(map.logical_key(7), None);
        assert_eq!(map.logical_key(100), None);
    }

    #[test]
    fn tool_keysyms_map_to_annotation_tools() {
        let map = KeyboardMap {
            min_keycode: 8,
            per_keycode: 1,
            keysyms: vec![
                XK_A_LOWER, XK_R_LOWER, XK_E_LOWER, XK_H_LOWER, XK_M_LOWER, XK_T_LOWER, XK_N_LOWER,
                XK_S_LOWER, XK_G_LOWER, XK_K_LOWER, XK_X_LOWER, XK_L_LOWER, XK_P_LOWER, XK_B_LOWER,
                XK_A_UPPER, XK_B_UPPER, XK_D_LOWER,
            ],
        };
        assert_eq!(
            map.logical_key(8),
            Some(LogicalKey::Tool(AnnotationTool::Arrow))
        );
        assert_eq!(
            map.logical_key(9),
            Some(LogicalKey::Tool(AnnotationTool::Rect))
        );
        assert_eq!(
            map.logical_key(10),
            Some(LogicalKey::Tool(AnnotationTool::Ellipse))
        );
        assert_eq!(
            map.logical_key(11),
            Some(LogicalKey::Tool(AnnotationTool::Highlighter))
        );
        assert_eq!(
            map.logical_key(12),
            Some(LogicalKey::Tool(AnnotationTool::Mosaic))
        );
        assert_eq!(
            map.logical_key(13),
            Some(LogicalKey::Tool(AnnotationTool::Text))
        );
        assert_eq!(
            map.logical_key(14),
            Some(LogicalKey::Tool(AnnotationTool::Number))
        );
        assert_eq!(
            map.logical_key(15),
            Some(LogicalKey::Tool(AnnotationTool::Spotlight))
        );
        assert_eq!(
            map.logical_key(16),
            Some(LogicalKey::Tool(AnnotationTool::Magnifier))
        );
        assert_eq!(
            map.logical_key(17),
            Some(LogicalKey::Tool(AnnotationTool::Sticker))
        );
        assert_eq!(
            map.logical_key(18),
            Some(LogicalKey::Tool(AnnotationTool::Erase))
        );
        assert_eq!(map.logical_key(19), Some(LogicalKey::Mode(ToolMode::Line)));
        assert_eq!(map.logical_key(20), Some(LogicalKey::Mode(ToolMode::Pen)));
        assert_eq!(map.logical_key(21), Some(LogicalKey::Mode(ToolMode::Blur)));
        assert_eq!(
            map.logical_key(22),
            Some(LogicalKey::Tool(AnnotationTool::Arrow))
        );
        assert_eq!(map.logical_key(23), Some(LogicalKey::Mode(ToolMode::Blur)));
        assert_eq!(map.logical_key(24), Some(LogicalKey::ToggleEyedropper));
    }

    #[test]
    fn backspace_and_delete_map_to_engine_delete() {
        let map = KeyboardMap {
            min_keycode: 8,
            per_keycode: 2,
            keysyms: vec![
                XK_BACKSPACE,
                NO_SYMBOL,
                XK_DELETE,
                NO_SYMBOL,
                XK_RETURN,
                NO_SYMBOL,
            ],
        };
        assert_eq!(map.logical_key(8), Some(LogicalKey::Delete));
        assert_eq!(map.logical_key(9), Some(LogicalKey::Delete));
        assert_eq!(map.logical_key(10), Some(LogicalKey::Enter));
    }

    #[test]
    fn shortcut_keys_require_ctrl_and_shift_selects_redo() {
        let map = KeyboardMap {
            min_keycode: 8,
            per_keycode: 2,
            keysyms: vec![
                XK_Z_LOWER, NO_SYMBOL,
                XK_Y_LOWER, NO_SYMBOL,
                XK_K_LOWER, NO_SYMBOL,
                XK_C_LOWER, NO_SYMBOL,
                XK_S_LOWER, NO_SYMBOL,
                XK_TAB, NO_SYMBOL,
                XK_ISO_LEFT_TAB, NO_SYMBOL,
                XK_SPACE, NO_SYMBOL,
            ],
        };
        let ctrl = u16::from(KeyButMask::CONTROL);
        let shift = u16::from(KeyButMask::SHIFT);
        assert_eq!(map.shortcut_key(8, 0), None);
        assert_eq!(map.shortcut_key(8, ctrl), Some(LogicalKey::Undo));
        assert_eq!(map.shortcut_key(8, ctrl | shift), Some(LogicalKey::Redo));
        assert_eq!(map.shortcut_key(9, ctrl), Some(LogicalKey::Redo));
        assert_eq!(map.shortcut_key(9, ctrl | shift), Some(LogicalKey::Redo));
        assert_eq!(map.shortcut_key(10, ctrl), Some(LogicalKey::WindowPicker));
        assert_eq!(map.shortcut_key(11, ctrl), Some(LogicalKey::CopyAction));
        assert_eq!(map.shortcut_key(12, ctrl), Some(LogicalKey::SaveAction));
        assert_eq!(map.logical_key(13), Some(LogicalKey::Tab));
        assert_eq!(map.logical_key(14), Some(LogicalKey::Tab));
        assert_eq!(map.logical_key(15), Some(LogicalKey::Space));
    }

    #[test]
    fn xim_gating_and_modifier_fallbacks_follow_r8() {
        // X11/Xlib.h: XIMPreeditNothing = 0x0008, XIMStatusNothing = 0x0400;
        // XIMPreeditNone = 0x0010, XIMStatusNone = 0x0800。
        assert_eq!(XIM_STYLE_NO_CLIENT_DRAW, 0x0008 | 0x0400);
        assert_eq!(XIM_STYLE_NONE_FALLBACK, 0x0010 | 0x0800);

        let modifiers: Vec<&str> = XIM_MODIFIER_FALLBACKS
            .iter()
            .map(|c| c.to_str().unwrap())
            .collect();
        assert_eq!(modifiers, vec!["", "@im=fcitx", "@im=ibus", "@im=none"]);

        let ctrl = u16::from(KeyButMask::CONTROL);
        let alt = u16::from(KeyButMask::MOD1);
        let super_key = u16::from(KeyButMask::MOD4);
        // 非文本输入态绝不转发至 XIM（保护全局快捷键）。
        assert!(!should_forward_key_to_xim(false, 0, false));
        assert!(!should_forward_key_to_xim(false, ctrl, false));
        // 文本输入态下：普通按键与 Ctrl+Space（非控制快捷键）放行至 XIM，
        // Ctrl+K/C/S/Z/Y 控制快捷键及 Alt/Super 组合不交给 XIM。
        assert!(should_forward_key_to_xim(true, 0, false));
        assert!(should_forward_key_to_xim(true, ctrl, false));
        assert!(!should_forward_key_to_xim(true, ctrl, true));
        assert!(!should_forward_key_to_xim(true, alt, false));
        assert!(!should_forward_key_to_xim(true, super_key, false));
    }

    #[test]
    fn shift_column_keysym_falls_back_when_unshifted_is_no_symbol() {
        let map = KeyboardMap {
            min_keycode: 8,
            per_keycode: 2,
            keysyms: vec![0x61, 0x41, NO_SYMBOL, 0x42, NO_SYMBOL, NO_SYMBOL],
        };
        assert_eq!(map.keysym_for(8, false), Some(0x61));
        assert_eq!(map.keysym_for(8, true), Some(0x41));
        // 第 0 列 NoSymbol → 回退第 1 列;两列都空 → None。
        assert_eq!(map.keysym_for(9, false), Some(0x42));
        assert_eq!(map.keysym_for(10, false), None);
    }

    #[test]
    fn keysym_to_char_accepts_printable_and_unicode_only() {
        assert_eq!(keysym_to_char(0x61), Some('a'));
        assert_eq!(keysym_to_char(0x7e), Some('~'));
        assert_eq!(keysym_to_char(0xe9), Some('é'));
        // 方向键/回车/功能键等 XK_* 段不产生文本。
        assert_eq!(keysym_to_char(XK_RETURN), None);
        assert_eq!(keysym_to_char(XK_LEFT), None);
        assert_eq!(keysym_to_char(0xffbe), None);
        assert_eq!(keysym_to_char(XK_BACKSPACE), None);
        // 0x01000000|码点 段(Unicode keysym)。
        assert_eq!(keysym_to_char(0x0100_4e2d), Some('中'));
        // 空格与拉丁文补段。
        assert_eq!(keysym_to_char(0x20), Some(' '));
    }

    /// 构造壳内按键事件的测试样本(display 由 XIM 转发时填充)。
    fn test_key_event(kind: c_int, keycode: u32) -> XKeyEvent {
        XKeyEvent {
            kind,
            serial: 0,
            send_event: 0,
            display: ptr::null_mut(),
            window: 0x1234,
            root: 0,
            subwindow: 0,
            time: 0,
            x: 0,
            y: 0,
            x_root: 0,
            y_root: 0,
            state: 0,
            keycode,
            same_screen: 1,
        }
    }

    /// 回归:IM 也会回放未消费的 KeyRelease(ibus 的 IMFilterEventMask 含
    /// KeyReleaseMask);释放回放没有引擎语义,若进入 handle_key_event 会
    /// 二次触发文本与快捷键(Enter/Esc 意外结束编辑或选区会话)。
    #[test]
    fn xim_replayed_release_keys_have_no_engine_semantics() {
        // Enter/Esc/退格/字母等代表性键:按下可派发,释放回放全部拦下。
        for keycode in [8u32, 9, 22, 38] {
            assert!(replayed_key_is_press(&test_key_event(X_KEY_PRESS, keycode)));
            assert!(!replayed_key_is_press(&test_key_event(
                X_KEY_RELEASE,
                keycode
            )));
        }
    }

    #[test]
    fn x_event_buf_roundtrips_key_layout() {
        let key = XKeyEvent {
            kind: X_KEY_PRESS,
            serial: 7,
            send_event: 0,
            display: ptr::null_mut(),
            window: 0x1234,
            root: 0x99,
            subwindow: 0,
            time: 42,
            x: 3,
            y: 4,
            x_root: 5,
            y_root: 6,
            state: u32::from(KeyButMask::SHIFT),
            keycode: 38,
            same_screen: 1,
        };
        let buf = XEventBuf::from_key(&key);
        let read = buf.key();
        assert_eq!(read.window, key.window);
        assert_eq!(read.keycode, key.keycode);
        assert_eq!(read.state, key.state);
        assert_eq!(read.kind, X_KEY_PRESS);
        assert!(std::mem::size_of::<XEventBuf>() >= std::mem::size_of::<XKeyEvent>());
    }

    #[test]
    fn empty_keyboard_table_maps_nothing() {
        let map = KeyboardMap {
            min_keycode: 8,
            per_keycode: 0,
            keysyms: Vec::new(),
        };
        assert_eq!(map.logical_key(8), None);
    }

    #[test]
    fn cursor_glyphs_map_hints_to_cursor_font_shapes() {
        assert_eq!(cursor_glyph(CursorHint::Crosshair), None);
        assert_ne!(cursor_glyph(CursorHint::Crosshair), Some(XC_CROSSHAIR));
        assert_eq!(cursor_glyph(CursorHint::Move), Some(XC_FLEUR));
        assert_eq!(
            cursor_glyph(CursorHint::ResizeNS),
            Some(XC_SB_V_DOUBLE_ARROW)
        );
        assert_eq!(
            cursor_glyph(CursorHint::ResizeEW),
            Some(XC_SB_H_DOUBLE_ARROW)
        );
        assert_eq!(
            cursor_glyph(CursorHint::ResizeNWSE),
            Some(XC_TOP_LEFT_CORNER)
        );
        assert_eq!(
            cursor_glyph(CursorHint::ResizeNESW),
            Some(XC_TOP_RIGHT_CORNER)
        );
        // 可点击 chrome 与放大镜面板都用默认箭头。
        assert_eq!(cursor_glyph(CursorHint::Pointer), Some(XC_LEFT_PTR));
        assert_eq!(cursor_glyph(CursorHint::Arrow), Some(XC_LEFT_PTR));
    }

    fn assert_dual_color_crosshair(sprite: CrosshairSprite) {
        let (cx, cy) = sprite.hotspot();
        let half = sprite.thickness / 2;
        assert_eq!(sprite.size % 2, 1);
        assert_eq!((cx, cy), (sprite.size / 2, sprite.size / 2));
        assert!(sprite.thickness >= 3 && sprite.thickness % 2 == 1);
        // 中心热点像素镂空:热点仍对准指针像素,但该像素透明。
        assert_eq!(sprite.pixel(cx, cy), CrosshairPixel::Empty);
        assert_eq!(sprite.pixel(cx + 1, cy), CrosshairPixel::Core);
        assert_eq!(sprite.pixel(cx, cy + 1), CrosshairPixel::Core);
        assert_eq!(sprite.pixel(cx + half + 1, cy + half), CrosshairPixel::Core);
        assert_eq!(
            sprite.pixel(cx + half + 1, cy + half + 1),
            CrosshairPixel::Outline
        );
        assert_eq!(
            sprite.pixel(cx, cy.saturating_sub(sprite.arm + 1)),
            CrosshairPixel::Outline
        );
        assert_eq!(sprite.pixel(0, 0), CrosshairPixel::Empty);
    }

    #[test]
    fn dual_color_crosshair_has_light_core_and_dark_outline() {
        assert_dual_color_crosshair(CrosshairSprite::for_scale(1.0));
        assert_dual_color_crosshair(CrosshairSprite::fallback());
        let sprite = CrosshairSprite::fallback();
        let source = pack_bitmap(
            sprite.size,
            |x, y| sprite.pixel(x, y) == CrosshairPixel::Core,
            true,
            32,
        );
        let mask = pack_bitmap(
            sprite.size,
            |x, y| sprite.pixel(x, y) != CrosshairPixel::Empty,
            true,
            32,
        );
        assert!(source.iter().any(|byte| *byte != 0));
        assert!(mask.iter().any(|byte| *byte != 0));
        assert_ne!(source, mask);
    }

    #[test]
    fn crosshair_sprite_scales_arm_with_frame_scale() {
        let base = CrosshairSprite::for_scale(1.0);
        assert_eq!(base.arm, CrosshairSprite::BASE_ARM);
        assert_eq!(base.thickness, 3);
        // 200% 时臂长翻倍;线芯 3*2=6,抬到奇数 7,边长仍为奇数。
        let scaled = CrosshairSprite::for_scale(2.0);
        assert_eq!(scaled.arm, base.arm * 2);
        assert_eq!(scaled.thickness, 7);
        assert_eq!(scaled.size % 2, 1);
        assert_dual_color_crosshair(scaled);
    }

    #[test]
    fn cursor_slots_are_distinct_except_pointer_and_arrow() {
        let slots = [
            cursor_slot(CursorHint::Crosshair),
            cursor_slot(CursorHint::Move),
            cursor_slot(CursorHint::ResizeNS),
            cursor_slot(CursorHint::ResizeEW),
            cursor_slot(CursorHint::ResizeNWSE),
            cursor_slot(CursorHint::ResizeNESW),
        ];
        assert_eq!(slots, [0, 1, 2, 3, 4, 5]);
        assert_eq!(
            cursor_slot(CursorHint::Pointer),
            cursor_slot(CursorHint::Arrow)
        );
        assert!(!slots.contains(&cursor_slot(CursorHint::Pointer)));
        for hint in [
            CursorHint::Crosshair,
            CursorHint::Move,
            CursorHint::ResizeNS,
            CursorHint::ResizeEW,
            CursorHint::ResizeNWSE,
            CursorHint::ResizeNESW,
            CursorHint::Pointer,
            CursorHint::Arrow,
        ] {
            assert!(cursor_slot(hint) < CURSOR_SLOT_COUNT);
        }
    }

    /// 字体/字形不可用的槽位解析为 NONE:光标切换失败只退回默认指针,
    /// 不产生错误路径,也不阻断交互。
    #[test]
    fn unavailable_cursor_slots_resolve_to_none() {
        let mut set = CursorSet {
            font: NONE,
            font_open: false,
            cursors: [NONE; CURSOR_SLOT_COUNT],
        };
        assert_eq!(set.cursor(CursorHint::Crosshair), NONE);
        assert_eq!(set.cursor(CursorHint::ResizeNWSE), NONE);
        // 部分槽位构建成功后,其余提示仍解析为 NONE。
        set.cursors[cursor_slot(CursorHint::ResizeEW)] = 42;
        assert_eq!(set.cursor(CursorHint::ResizeEW), 42);
        assert_eq!(set.cursor(CursorHint::ResizeNS), NONE);
        // Pointer/Arrow 共用槽:一个可用则两者都可用。
        set.cursors[cursor_slot(CursorHint::Pointer)] = 43;
        assert_eq!(set.cursor(CursorHint::Arrow), 43);
    }

    #[test]
    fn quiet_actions_map_and_exclude_annotate_cancel_color() {
        assert_eq!(
            quiet_action_for(SelectionAction::Copy),
            Some(QuietAction::Copy)
        );
        assert_eq!(
            quiet_action_for(SelectionAction::Save),
            Some(QuietAction::Save)
        );
        assert_eq!(
            quiet_action_for(SelectionAction::QuickSave),
            Some(QuietAction::QuickSave)
        );
        assert_eq!(
            quiet_action_for(SelectionAction::Pin),
            Some(QuietAction::Pin)
        );
        // R2:取字不再是静默动作,它提交区域并打开工作区覆盖层。
        assert_eq!(quiet_action_for(SelectionAction::Ocr), None);
        // R4:二维码识别同样提交区域,走工作区面板而不是静默动作。
        assert_eq!(quiet_action_for(SelectionAction::Qr), None);
        // R3:录屏由会话层启动,不走静默完成。
        assert_eq!(quiet_action_for(SelectionAction::Recording), None);
        assert_eq!(quiet_action_for(SelectionAction::Annotate), None);
        assert_eq!(quiet_action_for(SelectionAction::Cancel), None);
        assert_eq!(quiet_action_for(SelectionAction::CopyColor), None);
    }

    #[test]
    fn ocr_outcome_needs_a_selection_and_keeps_rect() {
        let mut engine = SelectionEngine::new(320, 200, FeatureFlags::default());
        assert_eq!(ocr_outcome(&engine), None);
        engine.handle_event(InputEvent::LeftDown { x: 5, y: 6 });
        engine.handle_event(InputEvent::PointerMove { x: 35, y: 46 });
        engine.handle_event(InputEvent::LeftUp { x: 35, y: 46 });
        let rect = engine.selection().unwrap();
        assert_eq!(
            ocr_outcome(&engine),
            Some(RegionOutcome::Ocr(rect, Vec::new()))
        );
    }

    #[test]
    fn qr_outcome_needs_a_selection_and_keeps_rect() {
        let mut engine = SelectionEngine::new(320, 200, FeatureFlags::default());
        assert_eq!(qr_outcome(&engine), None);
        engine.handle_event(InputEvent::LeftDown { x: 5, y: 6 });
        engine.handle_event(InputEvent::PointerMove { x: 35, y: 46 });
        engine.handle_event(InputEvent::LeftUp { x: 35, y: 46 });
        let rect = engine.selection().unwrap();
        assert_eq!(
            qr_outcome(&engine),
            Some(RegionOutcome::Qr(rect, Vec::new()))
        );
    }

    #[test]
    fn recording_outcome_needs_a_selection_and_keeps_rect() {
        let mut engine = SelectionEngine::new(320, 200, FeatureFlags::default());
        assert_eq!(recording_outcome(&engine), None);
        engine.handle_event(InputEvent::LeftDown { x: 5, y: 6 });
        engine.handle_event(InputEvent::PointerMove { x: 35, y: 46 });
        engine.handle_event(InputEvent::LeftUp { x: 35, y: 46 });
        let rect = engine.selection().unwrap();
        assert_eq!(
            recording_outcome(&engine),
            Some(RegionOutcome::Recording(rect, Vec::new()))
        );
    }

    #[test]
    fn annotate_outcome_needs_a_selection_and_keeps_rect() {
        let mut engine = SelectionEngine::new(320, 200, FeatureFlags::default());
        assert_eq!(annotate_outcome(&engine), None);
        engine.handle_event(InputEvent::LeftDown { x: 5, y: 6 });
        engine.handle_event(InputEvent::PointerMove { x: 35, y: 46 });
        engine.handle_event(InputEvent::LeftUp { x: 35, y: 46 });
        let rect = engine.selection().unwrap();
        assert_eq!(
            annotate_outcome(&engine),
            Some(RegionOutcome::Annotate(rect, Vec::new()))
        );
    }

    #[test]
    fn pack_rgba_to_x_matches_typical_bgra_layout() {
        let src = [0x2D, 0xD4, 0xBF, 255, 1, 2, 3, 4];
        let mut dst = vec![0u8; 8];
        pack_rgba_to_x(&src, &mut dst, &VisualLayout::typical());
        // 像素 0x2DD4BF,LSBFirst 字节序:B,G,R,pad。
        assert_eq!(dst, vec![0xBF, 0xD4, 0x2D, 0, 3, 2, 1, 0]);
        // 长度不齐时,剩余尾部不参与交换。
        let src = [0x2D, 0xD4, 0xBF, 255, 9];
        let mut dst = vec![0u8; 5];
        pack_rgba_to_x(&src, &mut dst, &VisualLayout::typical());
        assert_eq!(dst, vec![0xBF, 0xD4, 0x2D, 0, 0]);
    }

    #[test]
    fn pack_rgba_to_x_honors_msb_first_order() {
        let src = [0x2D, 0xD4, 0xBF, 255];
        let mut dst = vec![0u8; 4];
        let mut layout = VisualLayout::typical();
        layout.msb_first = true;
        pack_rgba_to_x(&src, &mut dst, &layout);
        assert_eq!(dst, vec![0, 0x2D, 0xD4, 0xBF]);
    }

    #[test]
    fn channel_pack_scales_sub_byte_masks() {
        // 5 位量程:255 → 31,0 → 0,128 → 16(四舍五入)。
        let five_bit = ChannelPack::new(0x001f);
        assert_eq!(five_bit.pack(255), 31);
        assert_eq!(five_bit.pack(0), 0);
        assert_eq!(five_bit.pack(128), 16);
        // 掩码位移:0x03e0 → shift=5。
        assert_eq!(ChannelPack::new(0x03e0).shift, 5);
        // 掩码缺失的通道恒为 0(不移位,防溢出)。
        assert_eq!(ChannelPack::new(0).pack(255), 0);
    }

    #[test]
    fn color_text_is_hex_plus_rgb() {
        let pixel = [0x2D, 0xD4, 0xBF, 255];
        let text = format!(
            "{} {}",
            composer::hex_readout(pixel),
            composer::rgb_readout(pixel)
        );
        assert_eq!(text, "#2DD4BF R 45 G 212 B 191");
    }

    #[test]
    fn compose_skips_on_mismatched_buffer_lengths() {
        let frame = accept_buffer(RawBuffer::ready(4, 4, vec![9u8; 64])).unwrap();
        let composer = Composer::new(&frame).unwrap();
        let mut canvas = Canvas {
            engine: engine_from_frame(&frame),
            composer,
            scratch: vec![0; 64],
            present: PresentBuffer::Socket(vec![0; 8]), // 故意错误长度:防御路径不 panic。
            width: 4,
            height: 4,
            layout: VisualLayout::typical(),
            last_scene: None,
        };
        assert!(compose_canvas(&mut canvas).is_none());
    }

    #[test]
    fn selection_engine_uses_frame_scale_for_magnifier_hit() {
        let cursor = (40, 40);
        let scaled_frame = test_frame(800, 800, 2.0);
        let mut scaled = engine_from_frame(&scaled_frame);
        scaled.handle_event(InputEvent::PointerMove {
            x: cursor.0,
            y: cursor.1,
        });
        let size = scaled.size();
        let unscaled_panel = composer::magnifier_rect(cursor, size, 1.0);
        let scaled_panel = composer::magnifier_rect(cursor, size, 2.0);
        let mut probe = None;
        for y in scaled_panel.y..scaled_panel.bottom() {
            for x in scaled_panel.x..scaled_panel.right() {
                if !unscaled_panel.contains(x, y) {
                    probe = Some((x, y));
                    break;
                }
            }
            if probe.is_some() {
                break;
            }
        }
        let (x, y) = probe.expect("scale 2.0 magnifier should extend past 1.0");
        assert_eq!(scaled.cursor_for(x, y), CursorHint::Arrow);

        let unscaled_frame = test_frame(800, 800, 1.0);
        let mut unscaled = engine_from_frame(&unscaled_frame);
        unscaled.handle_event(InputEvent::PointerMove {
            x: cursor.0,
            y: cursor.1,
        });
        assert_eq!(unscaled.cursor_for(x, y), CursorHint::Crosshair);
    }

    #[test]
    fn root_coord_sign_extends_negative_monitor_space() {
        assert_eq!(root_coord(-1920), -1920);
        assert_eq!(root_coord(-1), -1);
        assert_ne!(root_coord(-1), 65_535);
        assert_eq!(root_coord(i16::MIN), i32::from(i16::MIN));
        assert_eq!(root_coord(i16::MAX), i32::from(i16::MAX));
    }

    #[test]
    fn root_pointer_maps_monitors_and_clamps_inside_frame() {
        // 主屏右下角最后一个像素。
        assert_eq!(
            map_root_pointer_to_frame(1919, 1079, 0, 0, 1920, 1080),
            Some((1919, 1079))
        );
        // 右侧副屏:根坐标减物理原点,不乘 scale。
        assert_eq!(
            map_root_pointer_to_frame(2000, 40, 1920, 0, 1920, 1080),
            Some((80, 40))
        );
        // 左侧副屏(负原点)与上方副屏。
        assert_eq!(
            map_root_pointer_to_frame(-100, 250, -1920, 100, 1920, 1080),
            Some((1820, 150))
        );
        assert_eq!(
            map_root_pointer_to_frame(10, -40, 0, -1080, 1920, 1080),
            Some((10, 1040))
        );
        // 帧原点本身是合法种子,包括映射结果恰好为 (0,0)。
        assert_eq!(
            map_root_pointer_to_frame(-1920, -100, -1920, -100, 1920, 1080),
            Some((0, 0))
        );
        // 帧外不钳进边缘:恰好等于宽/高,或落在另一块屏上,都不 seed。
        assert_eq!(
            map_root_pointer_to_frame(1920, 1079, 0, 0, 1920, 1080),
            None
        );
        assert_eq!(
            map_root_pointer_to_frame(1919, 1080, 0, 0, 1920, 1080),
            None
        );
        assert_eq!(
            map_root_pointer_to_frame(100, 100, 1920, 0, 1920, 1080),
            None
        );
        assert_eq!(map_root_pointer_to_frame(-1, 10, 0, 0, 1920, 1080), None);
        // 原点下溢用 i64 相减,不得回绕成帧内坐标。
        assert_eq!(
            map_root_pointer_to_frame(0, 0, i32::MIN, i32::MIN, 320, 200),
            None
        );
    }

    #[test]
    fn cursor_is_seeded_before_present_and_map() {
        let src = include_str!("linux.rs");
        let start = src.find("pub fn pick_workspace(").expect("pick_workspace");
        let body = &src[start..];
        let seed = body
            .find("seed_pointer_before_present(")
            .expect("seed before present");
        let present = body
            .find("present(&mut state, &surface)")
            .expect("first present");
        let map = body.find("conn.map_window(window)").expect("map_window");
        assert!(
            seed < present,
            "cursor must be seeded before the first present"
        );
        assert!(present < map, "first present happens before map_window");
    }

    #[test]
    fn pointer_seed_skips_failure_and_outside_frame_and_keeps_click() {
        let modes = [
            FeatureFlags::default(),
            FeatureFlags {
                long_capture: true,
                ..FeatureFlags::default()
            },
            FeatureFlags {
                recording: true,
                recording_entry: true,
                record_fps: 30,
                ..FeatureFlags::default()
            },
        ];
        for flags in modes {
            let mut engine = SelectionEngine::new(1920, 1080, flags).with_scale(2.0);
            // QueryPointer 失败:首帧光标仍无效,放大镜不会钉在 (0,0)。
            seed_pointer_before_present(&mut engine, None, 0, 0);
            assert!(!engine.cursor_valid());
            assert_eq!(engine.cursor(), (0, 0));
            assert!(!engine.scene().cursor_valid);
            assert_eq!(engine.cursor_for(40, 40), CursorHint::Crosshair);

            // 帧外(含 seed_cursor 会钳到角落的越界点)不 seed。
            seed_pointer_before_present(&mut engine, Some((-30, 5_000)), 0, 0);
            seed_pointer_before_present(&mut engine, Some((1920, 1080)), 0, 0);
            seed_pointer_before_present(&mut engine, Some((100, 80)), 1920, 0);
            assert!(!engine.cursor_valid());
            assert_eq!(engine.cursor(), (0, 0));

            // 2x chrome 缩放不改变 X11 物理像素映射。
            seed_pointer_before_present(&mut engine, Some((2100, 80)), 1920, 0);
            assert!(engine.cursor_valid());
            assert_eq!(engine.cursor(), (180, 80));
            assert_eq!(engine.scene().cursor, (180, 80));
            assert_ne!(engine.cursor(), (0, 0));

            // 不移动直接单击仍采用按下坐标,而不是种子或左上角。
            // 零位移松开不产生选区。
            engine.handle_event(InputEvent::LeftDown { x: 180, y: 80 });
            engine.handle_event(InputEvent::LeftUp { x: 180, y: 80 });
            assert_eq!(engine.cursor(), (180, 80));
            assert!(engine.cursor_valid());
            assert!(engine.selection().is_none());

            engine.handle_event(InputEvent::LeftDown { x: 640, y: 480 });
            engine.handle_event(InputEvent::LeftUp { x: 640, y: 480 });
            assert_eq!(engine.cursor(), (640, 480));
            assert!(engine.cursor_valid());
            assert!(engine.selection().is_none());
        }

        let frame = test_frame(400, 300, 1.0);
        let composer = Composer::new(&frame).unwrap();
        let mut engine = engine_from_frame(&frame);
        seed_pointer_before_present(&mut engine, None, 0, 0);
        let hidden = composer.compose(&engine.scene());
        let mut artifact = engine.scene();
        artifact.cursor_valid = true;
        let forced = composer.compose(&artifact);
        assert!(
            hidden != forced,
            "unknown cursor must not draw the origin magnifier"
        );

        seed_pointer_before_present(&mut engine, Some((350, 250)), 0, 0);
        assert_eq!(engine.cursor(), (350, 250));
        let seeded = composer.compose(&engine.scene());
        assert!(seeded != hidden, "in-frame seed must show the magnifier");
        assert!(
            seeded != forced,
            "seeded magnifier must not stay at the origin"
        );
    }

    #[test]
    fn toolbar_action_fires_on_left_up_not_press() {
        // 1.5 倍主行约 660px 宽。320 宽帧会把复制中心钳到屏缘,命中撤销。
        let frame = test_frame(960, 200, 1.5);
        let mut engine = engine_from_frame(&frame);
        engine.handle_event(InputEvent::LeftDown { x: 40, y: 30 });
        engine.handle_event(InputEvent::PointerMove { x: 200, y: 120 });
        engine.handle_event(InputEvent::LeftUp { x: 200, y: 120 });
        assert!(engine.scene().toolbar_visible);

        // 主行复制(非取消:取消走 Cancelled),验证松开才产出 Action。
        let toolbar = engine.unified_toolbar().expect("toolbar");
        let (expected, rect) = toolbar
            .buttons
            .into_iter()
            .find(|(action, _)| *action == SelectionAction::Copy)
            .expect("copy button");
        let (cx, cy) = rect.center();
        assert!(
            cx >= 0 && cy >= 0 && cx < frame.width as i32 && cy < frame.height as i32,
            "copy center ({cx},{cy}) must stay inside the frame"
        );
        assert_eq!(
            engine.handle_event(InputEvent::LeftDown { x: cx, y: cy }),
            EngineOutcome::Redraw
        );
        assert!(matches!(
            engine.state(),
            EngineState::PressingChrome { action } if *action == expected
        ));
        assert!(engine.scene().toolbar_visible);
        assert_eq!(
            engine.handle_event(InputEvent::LeftUp { x: cx, y: cy }),
            EngineOutcome::Action(expected)
        );
    }

    #[test]
    fn put_image_banded_splits_by_request_limit() {
        // 宽 256(步长 1KiB):每带 1024 行;总高 2048 → 两带。
        let width = 256;
        let height = 2048;
        let data = vec![7u8; width as usize * 4 * height as usize];
        // 仅验证分带数学:band_rows 与循环推进可通过边界值断言。
        let stride = width as usize * 4;
        let band_rows = (PUT_IMAGE_BAND_LIMIT / stride).max(1);
        assert_eq!(band_rows, 1024);
        assert_eq!((height as usize).div_ceil(band_rows), 2);
        // 分带覆盖全部行且不越界。
        let mut covered = 0usize;
        let mut y = 0usize;
        while y < height as usize {
            let rows = band_rows.min(height as usize - y);
            assert!(rows > 0 && y + rows <= height as usize);
            covered += rows;
            y += rows;
        }
        assert_eq!(covered, height as usize);
        assert!(data.len() >= stride * height as usize);
    }

    /// ADR-007 预算护栏:4K 冻结帧下选区+操作条+放大镜场景的 compose+pack
    /// 耗时基线(无 X 连接也可测量;呈现在 X 实机上人工复核)。
    /// 手动运行:`cargo test --release shell::linux -- --ignored --nocapture`。
    #[test]
    #[ignore = "耗时基线,手动 --release --nocapture 运行"]
    fn four_k_compose_pack_budget() {
        let (w, h) = (3840u32, 2160u32);
        let bytes = vec![80u8; (w * h * 4) as usize];
        let frame = accept_buffer(RawBuffer::ready(w, h, bytes)).unwrap();
        let mut canvas = Canvas {
            engine: engine_from_frame(&frame),
            composer: Composer::new(&frame).unwrap(),
            scratch: vec![0; frame.rgba.len()],
            present: PresentBuffer::Socket(vec![0; frame.rgba.len()]),
            width: w as i32,
            height: h as i32,
            layout: VisualLayout::typical(),
            last_scene: None,
        };
        canvas
            .engine
            .handle_event(InputEvent::LeftDown { x: 600, y: 400 });
        canvas
            .engine
            .handle_event(InputEvent::PointerMove { x: 2600, y: 1800 });
        canvas
            .engine
            .handle_event(InputEvent::LeftUp { x: 2600, y: 1800 });
        let scene = canvas.engine.scene();
        assert!(scene.selection.is_some() && scene.toolbar_visible);
        assert!(compose_canvas(&mut canvas).is_some());
        let mut worst = Duration::ZERO;
        let mut total = Duration::ZERO;
        let rounds = 60;
        for _ in 0..rounds {
            let (elapsed, _) = compose_canvas(&mut canvas).expect("lengths match");
            worst = worst.max(elapsed);
            total += elapsed;
        }
        eprintln!(
            "4K compose+pack: rounds={rounds}, avg={:?}, worst={:?}",
            total / rounds,
            worst
        );
    }
}
