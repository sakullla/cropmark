//! macOS 元素级命中 provider:窗口级 `CGWindowListCopyWindowInfo`,控件级
//! Accessibility API(AXUIElement)。native 取值由 `macos_sck.m` 的
//! `cropmark_snap_*` 完成,本模块只做坐标换算、过滤与命中栈组装(纯逻辑
//! 可单测)。
//!
//! 坐标契约:壳传入 `SnapContext` 与帧像素查询点。`SnapContext.origin` 是
//! `NSScreen.frame` 原点 × backingScale(AppKit 底原点、y 向上),帧内 y
//! 向下;这里先把帧像素按 `scale` 还原为显示器内逻辑点,再翻成 CG 全局点
//! 坐标(y 向下,主屏左上为原点)查询,返回矩形换算回 `SnapContext.origin`
//! 同基的屏幕物理像素,由 `FrameSnap` 平移裁进帧内。
//!
//! 控件级需要辅助功能授权:`capability` 用 `AXIsProcessTrusted` 预检,未授权
//! 返回 `WindowOnly`(说明词条沿用
//! `error.capture.snap_control_unavailable`);进入选区后由主线程经
//! `AXIsProcessTrustedWithOptions` 给出一次系统授权提示(系统本地化文案),
//! 未授权则只保留窗口级。窗口级依赖屏幕录制权限
//! (`CGPreflightScreenCaptureAccess`,截取流程已具备),不具备时返回
//! `Unavailable`,沿用自由框选说明。
//!
//! 命中栈自最深控件到顶层窗口:AX 链取指针处最深元素并逐级向上收集,
//! 顶层窗口由 CGWindowList 的前后序提供;同坐标重叠的窗口自顶向下依次入栈
//! 供滚轮切层级。`hit` 在 `SnapWorker` 上执行,只用会话开始时主线程预计算的
//! 显示器几何和 AX 授权结果,再调用线程安全的 CGWindowList 与 AX 链;不调用
//! `NSScreen` / AppKit,也不在 worker 上弹授权。AX 消息超时压到 250ms;任何
//! native 调用失败都按本次无命中(空栈)降级,不 panic、不阻断选区交互。

use std::os::raw::c_char;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard};

use super::{SnapCapability, SnapContext, SnapHit, SnapKind, SnapProvider, SnapRect, SnapStack};

/// 控件级降级说明词条(现有能力说明机制,catalog.json 已本地化)。
const CONTROL_FALLBACK_KEY: &str = "error.capture.snap_control_unavailable";
/// 窗口级/检测不可用说明词条(自由框选回退)。
const UNAVAILABLE_KEY: &str = "error.capture.snap_unavailable";

/// AX 链入栈上限(不含顶层窗口)。
const MAX_CONTROL_HITS: usize = 16;
/// 同坐标重叠窗口入栈上限(CGWindowList 前后序自顶向下)。
const MAX_WINDOW_HITS: usize = 8;
/// 标题/标签缓冲长度(与 `macos_sck.m` 结构体一致)。
const TITLE_CAP: usize = 256;
/// AXRole 缓冲长度(与 `macos_sck.m` 结构体一致)。
const ROLE_CAP: usize = 64;

/// 显示器几何(CG/AX 全局点坐标 ↔ 帧物理像素的换算基准)。
#[repr(C)]
#[derive(Debug, Clone, Copy)]
struct CropmarkSnapDisplay {
    logical_x: i32,
    logical_y: i32,
    logical_w: u32,
    logical_h: u32,
    /// 主屏高度(点):CG 全局点坐标 y 向下与 AppKit 底原点的翻转基准。
    primary_h: i32,
}

/// 指针处的一个在屏窗口(CG 全局点坐标)。
#[repr(C)]
#[derive(Clone, Copy)]
struct CropmarkSnapWindow {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
    pid: i32,
    title: [c_char; TITLE_CAP],
}

/// AX 链中的一个元素(CG 全局点坐标,自最深到浅层)。
#[repr(C)]
#[derive(Clone, Copy)]
struct CropmarkSnapAxItem {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
    role: [c_char; ROLE_CAP],
    label: [c_char; TITLE_CAP],
}

extern "C" {
    /// 屏幕录制权限预检:窗口级 CGWindowList 是否可用。
    fn cropmark_snap_window_level_available() -> i32;
    /// 辅助功能授权预检(不弹窗)。
    fn cropmark_snap_ax_trusted() -> i32;
    /// 未授权时每进程给出一次系统授权提示;返回当前信任状态。
    fn cropmark_snap_ax_prompt_if_needed() -> i32;
    /// 按逻辑原点匹配显示器;0 成功。
    fn cropmark_snap_display(logical_x: i32, logical_y: i32, out: *mut CropmarkSnapDisplay) -> i32;
    /// 指针处自顶向下的在屏窗口列表(CG 全局点);0 成功,count 可为 0。
    fn cropmark_snap_windows_at(
        x: f64,
        y: f64,
        out: *mut CropmarkSnapWindow,
        cap: i32,
        count: *mut i32,
    ) -> i32;
    /// 指定进程指针处自最深到窗口的 AX 链(CG 全局点);0 成功。
    fn cropmark_snap_ax_chain(
        pid: i32,
        x: f64,
        y: f64,
        out: *mut CropmarkSnapAxItem,
        cap: i32,
        count: *mut i32,
    ) -> i32;
}

/// 主线程预计算的显示器几何。worker 只读,不按逻辑原点回查 `NSScreen`。
struct SessionGeometry {
    logical_origin: (i32, i32),
    display: CropmarkSnapDisplay,
}

static SESSION: Mutex<Option<SessionGeometry>> = Mutex::new(None);
/// 主线程发布的控件级授权。worker 只读;未发布时不做 AX 链。
static AX_CONTROLS: AtomicBool = AtomicBool::new(false);

fn session_lock() -> MutexGuard<'static, Option<SessionGeometry>> {
    SESSION.lock().unwrap_or_else(|err| err.into_inner())
}

/// 主线程:解析当前显示器几何,并在需要时给出一次 AX 授权提示。
/// worker 启动前调用。几何或授权失败不 panic,命中降级为空栈或窗口级。
pub(crate) fn prepare_session(logical_origin: (i32, i32)) {
    let display = display_geometry(logical_origin.0, logical_origin.1);
    *session_lock() = display.map(|display| SessionGeometry {
        logical_origin,
        display,
    });
    let trusted = unsafe { cropmark_snap_ax_prompt_if_needed() } != 0;
    AX_CONTROLS.store(trusted, Ordering::Release);
}

/// 选区结束:丢掉几何,避免下一次会话或已分离的 worker 误用。
pub(crate) fn end_session() {
    *session_lock() = None;
    AX_CONTROLS.store(false, Ordering::Release);
}

fn session_display(logical_origin: (i32, i32)) -> Option<CropmarkSnapDisplay> {
    let session = session_lock();
    cached_display(session.as_ref(), logical_origin)
}

fn cached_display(
    session: Option<&SessionGeometry>,
    logical_origin: (i32, i32),
) -> Option<CropmarkSnapDisplay> {
    let session = session?;
    if session.logical_origin != logical_origin {
        return None;
    }
    Some(session.display)
}

fn ax_controls_published() -> bool {
    AX_CONTROLS.load(Ordering::Acquire)
}

/// 已授权且窗口有属主进程时才走 AX 链。pid 0 没有可查询的应用。
fn use_ax_chain(ax_published: bool, pid: i32) -> bool {
    ax_published && pid > 0
}

/// 平台 provider 单例。几何与授权在会话槽里,不放在 provider 上,
/// 以便 `FrameSnap` 继续持有 `'static` provider。
pub fn provider() -> &'static dyn SnapProvider {
    &MacosSnapProvider
}

#[derive(Debug)]
struct MacosSnapProvider;

impl SnapProvider for MacosSnapProvider {
    fn capability(&self) -> SnapCapability {
        capability_for(
            unsafe { cropmark_snap_window_level_available() } != 0,
            unsafe { cropmark_snap_ax_trusted() } != 0,
        )
    }

    fn hit(&self, context: SnapContext, x: i32, y: i32) -> SnapStack {
        // worker 线程:不调用 NSScreen,也不弹 AX 授权提示。
        let Some(display) = session_display(context.logical_origin) else {
            return SnapStack::empty();
        };
        let (cg_x, cg_y) = cg_point(context, display, x, y);
        let windows = windows_at(cg_x, cg_y);
        let Some(top_pid) = windows.first().map(|window| window.pid) else {
            // 桌面/本进程窗口之下没有可吸附目标:保持自由框选。
            return SnapStack::empty();
        };
        let controls = if use_ax_chain(ax_controls_published(), top_pid) {
            ax_chain(top_pid, cg_x, cg_y)
        } else {
            Vec::new()
        };
        assemble_stack(context, display, &controls, &windows)
    }
}

/// 能力判定(纯逻辑,便于单测):屏幕录制权限缺失时窗口级也不可用,走
/// `Unavailable` 与自由框选说明;辅助功能未授权时明确回退窗口级,不伪造
/// 控件级。
fn capability_for(window_level_available: bool, ax_trusted: bool) -> SnapCapability {
    if !window_level_available {
        return SnapCapability::Unavailable {
            reason_key: UNAVAILABLE_KEY,
        };
    }
    if ax_trusted {
        SnapCapability::Full
    } else {
        SnapCapability::WindowOnly {
            reason_key: CONTROL_FALLBACK_KEY,
        }
    }
}

/// 主线程按逻辑原点取当前显示器几何;显示器几何异常时按本次无命中处理
/// (不做错误坐标换算)。调用 `NSScreen`,worker 不得进入这里。
fn display_geometry(logical_x: i32, logical_y: i32) -> Option<CropmarkSnapDisplay> {
    let mut display = CropmarkSnapDisplay {
        logical_x: 0,
        logical_y: 0,
        logical_w: 0,
        logical_h: 0,
        primary_h: 0,
    };
    let status = unsafe { cropmark_snap_display(logical_x, logical_y, &mut display) };
    if status != 0 || display.logical_w == 0 || display.logical_h == 0 || display.primary_h <= 0 {
        return None;
    }
    Some(display)
}

fn windows_at(cg_x: f64, cg_y: f64) -> Vec<CropmarkSnapWindow> {
    let mut raw = vec![empty_window(); MAX_WINDOW_HITS];
    let mut count = 0i32;
    let status = unsafe {
        cropmark_snap_windows_at(cg_x, cg_y, raw.as_mut_ptr(), raw.len() as i32, &mut count)
    };
    if status != 0 {
        return Vec::new();
    }
    raw.truncate(count.max(0) as usize);
    raw
}

fn ax_chain(pid: i32, cg_x: f64, cg_y: f64) -> Vec<CropmarkSnapAxItem> {
    let mut raw = vec![empty_ax_item(); MAX_CONTROL_HITS];
    let mut count = 0i32;
    let status = unsafe {
        cropmark_snap_ax_chain(
            pid,
            cg_x,
            cg_y,
            raw.as_mut_ptr(),
            raw.len() as i32,
            &mut count,
        )
    };
    if status != 0 {
        return Vec::new();
    }
    raw.truncate(count.max(0) as usize);
    raw
}

fn empty_window() -> CropmarkSnapWindow {
    CropmarkSnapWindow {
        x: 0.0,
        y: 0.0,
        width: 0.0,
        height: 0.0,
        pid: 0,
        title: [0; TITLE_CAP],
    }
}

fn empty_ax_item() -> CropmarkSnapAxItem {
    CropmarkSnapAxItem {
        x: 0.0,
        y: 0.0,
        width: 0.0,
        height: 0.0,
        role: [0; ROLE_CAP],
        label: [0; TITLE_CAP],
    }
}

/// CG 全局点坐标系矩形(y 向下,主屏左上为原点)。
#[derive(Debug, Clone, Copy, PartialEq)]
struct CgRect {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}

impl CgRect {
    /// 有限且至少 1×1;异常 native 值不进入命中栈。
    fn usable(self) -> bool {
        self.x.is_finite()
            && self.y.is_finite()
            && self.width.is_finite()
            && self.height.is_finite()
            && self.width >= 1.0
            && self.height >= 1.0
    }
}

/// 帧像素 → CG 全局点:显示器内按 scale 还原逻辑点,再由帧向下翻回 CG 的
/// y 向下(主屏左上原点)。
fn cg_point(context: SnapContext, display: CropmarkSnapDisplay, x: i32, y: i32) -> (f64, f64) {
    let scale = context.scale;
    let local_x = f64::from(x) / scale;
    let local_y = f64::from(y) / scale;
    let display_top = f64::from(display.logical_y) + f64::from(display.logical_h);
    let cg_x = f64::from(display.logical_x) + local_x;
    let cg_y = f64::from(display.primary_h) - display_top + local_y;
    (cg_x, cg_y)
}

/// CG 全局点矩形 → 屏幕物理像素(与 `SnapContext.origin` 同基:AppKit 底
/// 原点 × scale,帧内 y 向下)。
fn physical_rect(context: SnapContext, display: CropmarkSnapDisplay, rect: CgRect) -> SnapRect {
    let scale = context.scale;
    let cg_min_y =
        f64::from(display.primary_h) - f64::from(display.logical_y) - f64::from(display.logical_h);
    let x = (rect.x - f64::from(display.logical_x)) * scale;
    let y = (rect.y - cg_min_y) * scale;
    SnapRect::new(
        context.origin.0.saturating_add(x.round() as i32),
        context.origin.1.saturating_add(y.round() as i32),
        (rect.width * scale).round().max(0.0) as u32,
        (rect.height * scale).round().max(0.0) as u32,
    )
}

/// 组装命中栈(纯逻辑):控件自最深到浅层在前,顶层窗口及其下重叠窗口按
/// CGWindowList 前后序在后;AXWindow 及以上不重复入栈,零尺寸与连续同矩形
/// 的包裹层被过滤。
fn assemble_stack(
    context: SnapContext,
    display: CropmarkSnapDisplay,
    controls: &[CropmarkSnapAxItem],
    windows: &[CropmarkSnapWindow],
) -> SnapStack {
    let mut hits = Vec::new();
    let mut previous: Option<SnapRect> = None;
    for item in controls {
        if role_text(&item.role) == "AXWindow" {
            break;
        }
        let rect = CgRect {
            x: item.x,
            y: item.y,
            width: item.width,
            height: item.height,
        };
        if !rect.usable() {
            continue;
        }
        let frame = physical_rect(context, display, rect);
        if frame.width == 0 || frame.height == 0 || previous == Some(frame) {
            continue;
        }
        previous = Some(frame);
        hits.push(SnapHit {
            kind: SnapKind::Control,
            rect: frame,
            label: text(&item.label),
        });
    }
    for window in windows {
        let rect = CgRect {
            x: window.x,
            y: window.y,
            width: window.width,
            height: window.height,
        };
        if !rect.usable() {
            continue;
        }
        let frame = physical_rect(context, display, rect);
        if frame.width == 0 || frame.height == 0 {
            continue;
        }
        hits.push(SnapHit {
            kind: SnapKind::Window,
            rect: frame,
            label: text(&window.title),
        });
    }
    SnapStack::new(hits)
}

/// NUL 结尾的 C 字符串缓冲 → Option<String>(空串视为缺失)。不要求缓冲
/// 一定以 NUL 结尾,避免异常 native 写入越界。
fn text(buffer: &[c_char]) -> Option<String> {
    let end = buffer
        .iter()
        .position(|&byte| byte == 0)
        .unwrap_or(buffer.len());
    if end == 0 {
        return None;
    }
    let bytes: Vec<u8> = buffer[..end].iter().map(|&byte| byte as u8).collect();
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

fn role_text(buffer: &[c_char]) -> String {
    text(buffer).unwrap_or_default()
}
