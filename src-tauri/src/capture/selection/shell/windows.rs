//! Windows 区域选区壳:Win32 全屏置顶窗 + 消息泵 + StretchDIBits 呈现。
//!
//! 交互语义全部由平台无关选区引擎(`capture::selection`)决定;本壳只把
//! 鼠标(左/右/移动)与键盘(方向键/Shift/Enter/Esc/C)事件以物理像素坐标
//! 喂给引擎,并把引擎的合成位图 present 到屏幕(ADR-001/006)。右键=菜单、
//! Esc=取消;Enter 确认;操作条/菜单动作经 `RegionOutcome` 交回会话层分发。
//! 元素吸附不在 UI 线程同步查询:引擎只产生请求,`SnapWorker` 命中后
//! `PostMessage` `WM_SNAP_RESULT`,壳再取结果并重绘。没有结果时立即返回,
//! 移动、取消和自由框选不等待 UIA。首帧前读到的有效指针在窗口句柄绑定后
//! 入队,不依赖第一条移动消息,也不在首帧上等待命中。

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::c_void;
#[cfg(test)]
use std::sync::atomic::AtomicU32;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows::core::PCWSTR;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateBitmap, CreateDIBSection, DeleteObject, GetDC, ReleaseDC, ScreenToClient,
    SetDIBitsToDevice, SetStretchBltMode, StretchDIBits, UpdateWindow, ValidateRect, BITMAPINFO,
    BITMAPINFOHEADER, BI_RGB, COLORONCOLOR, DIB_RGB_COLORS, RGBQUAD, SRCCOPY,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{
    AttachThreadInput, GetCurrentProcessId, GetCurrentThreadId,
};
use windows::Win32::UI::HiDpi::{
    GetAwarenessFromDpiAwarenessContext, GetThreadDpiAwarenessContext,
};
use windows::Win32::UI::Input::Ime::{
    ImmAssociateContextEx, ImmGetCompositionStringW, ImmGetContext, ImmNotifyIME,
    ImmReleaseContext, ImmSetCandidateWindow, ImmSetCompositionWindow, CANDIDATEFORM, CFS_EXCLUDE,
    CFS_POINT, COMPOSITIONFORM, CPS_CANCEL, GCS_COMPSTR, GCS_RESULTSTR, HIMC, IACE_DEFAULT,
    IME_COMPOSITION_STRING, ISC_SHOWUICOMPOSITIONWINDOW, NI_COMPOSITIONSTR,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, ReleaseCapture, SetCapture};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateCursor, CreateIconIndirect, CreateWindowExW, DefWindowProcW, DestroyWindow,
    DispatchMessageW, GetClientRect, GetCursorPos, GetForegroundWindow, GetMessageW,
    GetSystemMetrics, GetWindowThreadProcessId, LoadCursorW, PeekMessageW, PostMessageW,
    PostQuitMessage, RegisterClassExW, SetCursor, SetForegroundWindow, SetWindowPos, ShowWindow,
    TranslateMessage, CS_HREDRAW, CS_VREDRAW, HCURSOR, HWND_TOPMOST, ICONINFO, IDC_ARROW, IDC_HAND,
    IDC_SIZEALL, IDC_SIZENESW, IDC_SIZENS, IDC_SIZENWSE, IDC_SIZEWE, MSG, PM_NOREMOVE, PM_REMOVE,
    SM_CXCURSOR, SM_CYCURSOR, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW, SW_SHOW,
    SW_SHOWNOACTIVATE, WM_APP, WM_CHAR, WM_CLOSE, WM_DESTROY, WM_ERASEBKGND, WM_IME_COMPOSITION,
    WM_IME_ENDCOMPOSITION, WM_IME_SETCONTEXT, WM_IME_STARTCOMPOSITION, WM_KEYDOWN, WM_KEYUP,
    WM_KILLFOCUS, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_PAINT, WM_QUIT,
    WM_RBUTTONDOWN, WM_SETCURSOR, WM_SETFOCUS, WM_SYSKEYDOWN, WM_SYSKEYUP, WNDCLASSEXW,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

#[cfg(test)]
use crate::annotate::Annotation;
use crate::capture::buffer::Frame;
use crate::capture::error::CaptureError;
use crate::capture::geometry::MonitorGeom;
#[cfg(test)]
use crate::capture::geometry::PhysicalRect;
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
use crate::capture::snap;

const CLASS: &str = "CropmarkRegionOverlay";
#[cfg(test)]
static CLASS_SERIAL: AtomicU32 = AtomicU32::new(1);
/// worker 命中完成后投递的私有消息。壳只 poll 已完成的结果,不在这里调用 UIA。
const WM_SNAP_RESULT: u32 = WM_APP + 0x53;

/// 当前活动壳窗口句柄(0 = 无)。会话层在 stale 重置时经
/// `request_shell_close` 从任意线程请求关闭,泵退出后旧结果按代际丢弃。
static ACTIVE_SHELL_HWND: AtomicIsize = AtomicIsize::new(0);

// 虚拟键码(直接使用数值,不为修饰键状态引入新的 windows crate feature)。
const VK_BACK: u32 = 0x08;
const VK_TAB: u32 = 0x09;
const VK_SHIFT: u32 = 0x10;
const VK_CONTROL: u32 = 0x11;
const VK_MENU: u32 = 0x12;
const VK_RETURN: u32 = 0x0D;
const VK_ESCAPE: u32 = 0x1B;
const VK_SPACE: u32 = 0x20;
const VK_END: u32 = 0x23;
const VK_HOME: u32 = 0x24;
const VK_C: u32 = 0x43;
const VK_D: u32 = 0x44;
const VK_F: u32 = 0x46;
const VK_U: u32 = 0x55;
const VK_V: u32 = 0x56;
const VK_Y: u32 = 0x59;
const VK_Z: u32 = 0x5A;
const VK_OEM_COMMA: u32 = 0xBC;
const VK_OEM_PERIOD: u32 = 0xBE;
const VK_DELETE: u32 = 0x2E;
const VK_LEFT: u32 = 0x25;
const VK_UP: u32 = 0x26;
const VK_RIGHT: u32 = 0x27;
const VK_DOWN: u32 = 0x28;
const VK_F4: u32 = 0x73;
// 标注工具快捷键(与预览编辑器一致:A/R/E/L/M/B/H/P/N/T)。
const VK_A: u32 = 0x41;
const VK_B: u32 = 0x42;
const VK_E: u32 = 0x45;
const VK_G: u32 = 0x47;
const VK_H: u32 = 0x48;
const VK_K: u32 = 0x4B;
const VK_L: u32 = 0x4C;
const VK_M: u32 = 0x4D;
const VK_N: u32 = 0x4E;
const VK_P: u32 = 0x50;
const VK_R: u32 = 0x52;
const VK_S: u32 = 0x53;
const VK_T: u32 = 0x54;
const VK_X: u32 = 0x58;

/// 引擎 + 合成/呈现缓冲。独立成结构使呈现路径可脱离旧壳窗口句柄测量。
struct Canvas {
    engine: SelectionEngine,
    composer: Composer,
    /// 引擎输出的 RGBA 合成帧(长度与冻结帧一致)。
    scratch: Vec<u8>,
    /// 呈现用 BGRA 缓冲(StretchDIBits 32bpp BI_RGB 按 BGR 序读取;
    /// 实测 BI_BITFIELDS 直读 RGBA 的掩码路径 blit 慢一个数量级,不用)。
    present_buf: Vec<u8>,
    width: i32,
    height: i32,
    /// 上一帧场景;脏矩形合成用。首帧为 None。
    last_scene: Option<Scene>,
}

struct ShellState {
    hooks: ShellHooks,
    canvas: Canvas,
    shift_down: bool,
    /// Ctrl 按下状态:即时标注的撤销/重做/复制/保存/粘贴/键盘调边快捷键判定。
    ctrl_down: bool,
    /// Alt 按下状态:已选定态 Alt+方向键步进调边判定。
    alt_down: bool,
    ime_enabled: bool,
    high_surrogate: Option<u16>,
    outcome: Option<RegionOutcome>,
    /// Window 工作区确认的窗口抓取请求;与 `outcome` 互斥。
    window_outcome: Option<WindowCaptureRequest>,
    timing: bool,
    /// 冻结帧 DPI 缩放(frame.scale):十字光标按它 keyed 重建。
    scale: f64,
    /// 是否曾真正获得焦点:仅"获得过焦点后又失去"才触发失焦取消,
    /// 防止建窗时 SetForegroundWindow 被前台锁拒绝/焦点弹跳导致的
    /// 建窗即 KILLFOCUS 误取消(用户表现为"触发后毫无反应")。
    had_focus: bool,
    created_at: Instant,
    /// 会话级吸附线程。未注入时只自由框选(测试壳默认如此)。
    snap: Option<SnapSession>,
}

/// 本会话的吸附线程,以及它用来 `PostMessage` 的窗口句柄。
/// 句柄在窗口创建前为 0;销毁时先清零,卡住的 hit 之后不会再投递。
struct SnapSession {
    hwnd: Arc<AtomicIsize>,
    worker: SnapWorker,
}

impl SnapSession {
    fn start(
        provider: &'static dyn snap::SnapProvider,
        context: snap::SnapContext,
        frame: (u32, u32),
    ) -> Self {
        let hwnd = Arc::new(AtomicIsize::new(0));
        let wake_hwnd = Arc::clone(&hwnd);
        let worker = SnapWorker::spawn_with_wake(
            snap::FrameSnap::new(provider, context, frame),
            Some(Arc::new(move || post_snap_result(&wake_hwnd))),
        );
        Self { hwnd, worker }
    }

    fn bind(&self, hwnd: HWND) {
        self.hwnd.store(hwnd.0 as isize, Ordering::SeqCst);
    }
}

impl Drop for SnapSession {
    fn drop(&mut self) {
        self.hwnd.store(0, Ordering::SeqCst);
    }
}

fn post_snap_result(hwnd: &AtomicIsize) {
    let value = hwnd.load(Ordering::SeqCst);
    if value == 0 {
        return;
    }
    unsafe {
        let _ = PostMessageW(
            Some(HWND(value as *mut c_void)),
            WM_SNAP_RESULT,
            WPARAM(0),
            LPARAM(0),
        );
    }
}

thread_local! {
    static STATE: RefCell<Option<ShellState>> = const { RefCell::new(None) };
}

/// 驱动一次原生覆盖层会话(区域/窗口/整帧工作区):创建全屏置顶窗并泵
/// 消息直到引擎给出终态。
pub fn pick_workspace(
    frame: &Frame,
    monitor: &MonitorGeom,
    request: WorkspaceRequest,
    flags: FeatureFlags,
    annotation_options: AnnotationOptions,
    hooks: ShellHooks,
) -> Result<WorkspaceOutcome, CaptureError> {
    run_shell(frame, monitor, request, flags, annotation_options, hooks)
}

/// 请求关闭当前选区壳(线程安全,可从任意线程调用):wm_close 走默认窗口
/// 过程销毁窗口并退出消息泵。无活动壳时为 no-op;壳返回的结果由会话层
/// 代际校验丢弃(ADR-16)。
pub fn request_shell_close() {
    let value = ACTIVE_SHELL_HWND.load(Ordering::SeqCst);
    if value == 0 {
        return;
    }
    unsafe {
        let _ = PostMessageW(
            Some(HWND(value as *mut c_void)),
            WM_CLOSE,
            WPARAM(0),
            LPARAM(0),
        );
    }
}

pub fn shell_is_active() -> bool {
    ACTIVE_SHELL_HWND.load(Ordering::SeqCst) != 0
}

/// 选区壳抢走前台之前的窗口。长截图要把焦点还回去,否则滚轮打在本进程上,页面不动。
static PRE_CAPTURE_FOREGROUND: AtomicIsize = AtomicIsize::new(0);

fn remember_foreground(except: HWND) {
    unsafe {
        let previous = GetForegroundWindow();
        if previous.0.is_null() || previous == except {
            return;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(previous, Some(&mut pid));
        if pid == 0 || pid == GetCurrentProcessId() {
            return;
        }
        PRE_CAPTURE_FOREGROUND.store(previous.0 as isize, Ordering::SeqCst);
    }
}

/// 长截图控制窗显示后调用:不激活控制窗,并把焦点还给截图前的窗口。
pub fn restore_pre_capture_foreground() {
    let raw = PRE_CAPTURE_FOREGROUND.swap(0, Ordering::SeqCst);
    if raw == 0 {
        return;
    }
    let hwnd = HWND(raw as *mut c_void);
    unsafe {
        if SetForegroundWindow(hwnd).as_bool() {
            return;
        }
        let fg = GetForegroundWindow();
        let fg_thread = GetWindowThreadProcessId(fg, None);
        let this_thread = GetCurrentThreadId();
        if fg_thread != 0 && fg_thread != this_thread {
            let _ = AttachThreadInput(fg_thread, this_thread, true);
            let _ = SetForegroundWindow(hwnd);
            let _ = AttachThreadInput(fg_thread, this_thread, false);
        } else {
            let _ = SetForegroundWindow(hwnd);
        }
    }
}

/// 控制窗置顶但不抢走键盘焦点,避免滚轮落到这块小窗上。
pub fn show_scroll_control_unfocused(hwnd: HWND) {
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
        );
    }
    restore_pre_capture_foreground();
}

fn run_shell(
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
    let snap_context = snap::SnapContext::new(
        (monitor.physical_x, monitor.physical_y),
        (monitor.logical_x, monitor.logical_y),
        frame.scale,
    );
    // 能力在本线程取一次;命中只在 worker 线程执行。
    let snap_session = SnapSession::start(
        snap::platform_provider(),
        snap_context,
        (width as u32, height as u32),
    );
    STATE.with(|slot| {
        *slot.borrow_mut() = Some(ShellState {
            hooks,
            canvas: Canvas {
                // 注入冻结帧 DPI 缩放:chrome(放大镜面板)光标命中需要。
                engine: SelectionEngine::new(width as u32, height as u32, flags)
                    .with_scale(frame.scale)
                    .with_workspace(request)
                    .with_annotation_options(annotation_options)
                    // R7:元素级吸附(窗口/控件命中栈);平台检测不可用时
                    // provider 返回空栈,仅自由框选。
                    .with_snap(snap::platform_provider(), snap_context),
                composer,
                scratch: vec![0; bytes],
                present_buf: vec![0; bytes],
                width,
                height,
                last_scene: None,
            },
            shift_down: false,
            ctrl_down: false,
            alt_down: false,
            ime_enabled: false,
            high_surrogate: None,
            outcome: None,
            window_outcome: None,
            timing: std::env::var_os("CROPMARK_CAPTURE_TIMING").is_some(),
            scale: frame.scale,
            had_focus: false,
            created_at: Instant::now(),
            snap: Some(snap_session),
        });
    });
    // UpdateWindow 会在第一条指针消息前触发 WM_PAINT。先按显示器物理原点
    // 映射指针;读失败或落在帧外则保持无效,避免首帧在 (0,0) 画放大镜。
    // 吸附请求必须等 bind 之后:此前 worker 还不能 PostMessage,命中完成会丢唤醒。
    let screen = read_screen_cursor();
    STATE.with(|slot| {
        if let Some(state) = slot.borrow_mut().as_mut() {
            seed_frame_cursor(
                &mut state.canvas.engine,
                screen,
                (monitor.physical_x, monitor.physical_y),
                (width, height),
            );
        }
    });
    let hwnd = match unsafe {
        drain_thread_quit();
        create_overlay_window(
            monitor.physical_x,
            monitor.physical_y,
            width,
            height,
            frame.scale,
        )
    } {
        Ok(hwnd) => hwnd,
        Err(error) => {
            STATE.with(|slot| {
                slot.borrow_mut().take();
            });
            return Err(error);
        }
    };
    STATE.with(|slot| {
        if let Some(state) = slot.borrow_mut().as_mut() {
            // A 4K first paint may take longer than the focus grace period.
            state.created_at = Instant::now();
            if let Some(snap) = state.snap.as_ref() {
                snap.bind(hwnd);
            }
            // 句柄已可唤醒。有效种子只入队,首帧已经画出,这里不等 UIA。
            submit_seeded_snap(state);
        }
    });
    unsafe {
        log_present_diagnostics(
            hwnd,
            (frame_w, frame_h),
            (monitor.physical_width, monitor.physical_height),
            frame.scale as f32,
        );
    }
    ACTIVE_SHELL_HWND.store(hwnd.0 as isize, Ordering::SeqCst);
    unsafe {
        pump();
    }
    // 先丢掉 worker 的窗口句柄再销毁,避免把结果投到已销毁或被复用的 hwnd。
    let state = STATE.with(|slot| slot.borrow_mut().take());
    ACTIVE_SHELL_HWND.store(0, Ordering::SeqCst);
    unsafe {
        let _ = DestroyWindow(hwnd);
        drain_thread_quit();
    }
    Ok(match state {
        Some(mut state) => match state.window_outcome.take() {
            Some(window) => WorkspaceOutcome::Window(window),
            None => WorkspaceOutcome::Region(
                state.outcome.take().unwrap_or(RegionOutcome::Cancelled),
            ),
        },
        None => WorkspaceOutcome::Region(RegionOutcome::Cancelled),
    })
}

fn publish_notice(state: &mut ShellState) {
    if let Some(message) = state.canvas.engine.take_notice() {
        (state.hooks.notify)(&message);
    }
}

/// 把引擎记下的最新光标交给 worker。没有会话或没有新请求时立即返回。
fn submit_pending_snap(state: &mut ShellState) {
    if state.snap.is_none() {
        return;
    }
    let Some(request) = state.canvas.engine.take_snap_request() else {
        return;
    };
    let Some(snap) = state.snap.as_ref() else {
        return;
    };
    snap.worker.submit(request);
}

/// 把首帧前的有效指针交给 worker。`seed_cursor` 本身不产生请求;
/// 须在 `SnapSession::bind` 之后调用,否则命中完成时窗口句柄仍为 0,唤醒被丢掉。
/// 不调用 provider,也不等待命中。光标无效或没有会话时立即返回。
fn submit_seeded_snap(state: &mut ShellState) {
    if state.snap.is_none() || !state.canvas.engine.cursor_valid() {
        return;
    }
    let (x, y) = state.canvas.engine.cursor();
    let _ = state
        .canvas
        .engine
        .handle_event(InputEvent::PointerMove { x, y });
    submit_pending_snap(state);
}

/// `WM_SNAP_RESULT`:取走已完成的结果并在命中变化时重绘。无结果则立即返回。
fn apply_snap_wake(state: &mut ShellState, hwnd: HWND) {
    if state.outcome.is_some() {
        return;
    }
    let mut results = Vec::new();
    if let Some(snap) = state.snap.as_ref() {
        while let Some(result) = snap.worker.poll() {
            results.push(result);
        }
    }
    let mut changed = false;
    for result in results {
        changed |= state.canvas.engine.apply_snap_result(result);
    }
    if changed {
        present(state.timing, hwnd, &mut state.canvas);
    }
}

/// 把一次输入事件交给引擎并处理其输出;返回 true 表示会话已到终态。
fn feed_event(state: &mut ShellState, event: InputEvent, hwnd: HWND) -> bool {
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
                    return feed_event(state, InputEvent::Text(text), hwnd);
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
    submit_pending_snap(state);
    match outcome {
        EngineOutcome::Redraw => {
            present(state.timing, hwnd, &mut state.canvas);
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
            let annotations = state.canvas.engine.annotations().to_vec();
            state.outcome = Some(RegionOutcome::Preview(rect, annotations));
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
            // 标注工具条动作(工具切换/撤销/重做/删除/更多)在引擎内消费,
            // 不会到达这里;防御性忽略,不结束会话。
            SelectionAction::Tool(_)
            | SelectionAction::Undo
            | SelectionAction::Redo
            | SelectionAction::Delete
            | SelectionAction::More => false,
            quiet => {
                if let (Some(rect), Some(action)) =
                    (state.canvas.engine.selection(), quiet_action_for(quiet))
                {
                    let annotations = state.canvas.engine.annotations().to_vec();
                    state.outcome = Some(RegionOutcome::Quiet(rect, action, annotations));
                    return true;
                }
                false
            }
        },
    }
}

/// 失焦兜底:Esc/Enter 只会送到前台窗口,overlay 失焦后键盘输入永远丢失,
/// 不取消会让消息泵永挂、会话 busy 卡死(Snipaste 惯例:失焦即取消)。
/// toast 反馈窗是 focused(false),不会触发本路径。返回 true 表示应退出泵。
fn cancel_on_focus_loss(state: &mut ShellState) -> bool {
    if state.outcome.is_some() {
        return false;
    }
    state.outcome = Some(RegionOutcome::Cancelled);
    true
}

fn foreground_belongs_to_self() -> bool {
    use windows::Win32::System::Threading::GetCurrentProcessId;
    unsafe {
        let fg = GetForegroundWindow();
        if fg.0.is_null() {
            return false;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(fg, Some(&mut pid));
        pid == GetCurrentProcessId()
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

/// C 键取色或像素标尺复制尺寸读数:按当前模式采样并触发反馈。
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

/// 十字像素:浅色线芯 + 纯黑描边 + 外侧白边;Empty 为透明。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CrosshairPixel {
    Empty,
    Core,
    Outline,
    Halo,
}

/// 运行时十字规格(奇数边长,热点在交叉点)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CrosshairSprite {
    size: usize,
    arm: usize,
    /// 线芯宽度(物理像素,奇数)。100% 为 3;更高缩放抬到奇数,使热点仍在中心像素。
    thickness: usize,
}

impl CrosshairSprite {
    /// 1x 基准臂长(物理像素);实际臂长按 frame.scale 缩放。
    const BASE_ARM: usize = 10;
    /// 纯黑描边宽度。单像素近黑边在压暗选区外会消失。
    const OUTLINE_PX: usize = 2;
    /// 黑边外侧的白边,让黑边在深色压暗画面上仍能分开。
    const HALO_PX: usize = 1;

    /// 100% 线芯宽度。随 scale 成倍加粗,偶数结果再加 1,保证奇数宽。
    fn thickness_for_scale(scale: f64) -> usize {
        let raw = ((3.0 * scale.max(0.1)).round() as usize).max(3);
        if raw % 2 == 0 {
            raw + 1
        } else {
            raw
        }
    }

    fn from_parts(arm: usize, thickness: usize) -> Self {
        let radius = arm.max(thickness / 2) + Self::OUTLINE_PX + Self::HALO_PX + 1;
        Self {
            size: radius * 2 + 1,
            arm,
            thickness,
        }
    }

    /// 最小位图(光标创建失败时的兜底规格)。线芯、黑边和白边都保留。
    fn fallback() -> Self {
        Self::from_parts(3, 3)
    }

    /// 按冻结帧 DPI 缩放:臂长与线芯随 frame.scale 变(200% 时臂长翻倍,
    /// 线芯从 3 加到 7)。边长保持奇数,热点在交叉点。
    fn for_scale(scale: f64) -> Self {
        let arm = ((Self::BASE_ARM as f64) * scale.max(0.1)).round().max(3.0) as usize;
        Self::from_parts(arm, Self::thickness_for_scale(scale))
    }

    fn hotspot(self) -> (usize, usize) {
        let center = self.size / 2;
        (center, center)
    }

    /// 线芯:横竖臂宽为 `thickness`,沿臂距中心 1..=arm。中心热点由 `pixel` 镂空。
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

    fn touches_core(self, x: usize, y: usize, reach: usize) -> bool {
        let x0 = x.saturating_sub(reach);
        let y0 = y.saturating_sub(reach);
        let x1 = (x + reach).min(self.size - 1);
        let y1 = (y + reach).min(self.size - 1);
        for ny in y0..=y1 {
            for nx in x0..=x1 {
                if self.is_core(nx, ny) {
                    return true;
                }
            }
        }
        false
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
        if self.touches_core(x, y, Self::OUTLINE_PX) {
            return CrosshairPixel::Outline;
        }
        if self.touches_core(x, y, Self::OUTLINE_PX + Self::HALO_PX) {
            return CrosshairPixel::Halo;
        }
        CrosshairPixel::Empty
    }

    fn rgba(self) -> Vec<u8> {
        let mut out = vec![0u8; self.size * self.size * 4];
        for y in 0..self.size {
            for x in 0..self.size {
                let i = (y * self.size + x) * 4;
                let color = match self.pixel(x, y) {
                    CrosshairPixel::Core => [0xf7, 0xf7, 0xf7, 0xff],
                    CrosshairPixel::Outline => [0x00, 0x00, 0x00, 0xff],
                    CrosshairPixel::Halo => [0xff, 0xff, 0xff, 0xff],
                    CrosshairPixel::Empty => [0, 0, 0, 0],
                };
                out[i..i + 4].copy_from_slice(&color);
            }
        }
        out
    }
}

/// 引擎光标提示 → Win32 系统光标资源。Crosshair 走运行时双色十字,
/// 不映射 IDC_CROSS(ADR-1)。
fn cursor_resource(hint: CursorHint) -> Option<PCWSTR> {
    match hint {
        CursorHint::Move => Some(IDC_SIZEALL),
        CursorHint::ResizeNS => Some(IDC_SIZENS),
        CursorHint::ResizeEW => Some(IDC_SIZEWE),
        CursorHint::ResizeNWSE => Some(IDC_SIZENWSE),
        CursorHint::ResizeNESW => Some(IDC_SIZENESW),
        CursorHint::Pointer => Some(IDC_HAND),
        CursorHint::Arrow => Some(IDC_ARROW),
        CursorHint::Crosshair => None,
    }
}

/// Crosshair 提示(及窗口类默认光标)使用的双色十字;按 frame.scale
/// keyed 缓存,缩放变化时重建而非进程级单例。创建失败时仍回退到
/// 更小的双色位图/单色 AND-XOR 十字,绝不 LoadCursorW(IDC_CROSS)。
fn crosshair_cursor(scale: f64) -> HCURSOR {
    static HANDLES: OnceLock<Mutex<HashMap<u64, isize>>> = OnceLock::new();
    let cache = HANDLES.get_or_init(|| Mutex::new(HashMap::new()));
    let mut cache = cache
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let value = *cache
        .entry(scale.to_bits())
        .or_insert_with(|| create_dual_crosshair_cursor(scale).0 as isize);
    HCURSOR(value as *mut c_void)
}

fn cursor_handle(hint: CursorHint, scale: f64) -> Option<HCURSOR> {
    match cursor_resource(hint) {
        Some(resource) => unsafe { LoadCursorW(None, resource).ok() },
        None => {
            let cursor = crosshair_cursor(scale);
            (!cursor.is_invalid()).then_some(cursor)
        }
    }
}

fn create_dual_crosshair_cursor(scale: f64) -> HCURSOR {
    unsafe {
        create_color_cursor(CrosshairSprite::for_scale(scale))
            .or_else(|| create_color_cursor(CrosshairSprite::fallback()))
            .or_else(|| create_mono_cursor(CrosshairSprite::for_scale(scale)))
            .or_else(|| create_mono_cursor(CrosshairSprite::fallback()))
            .unwrap_or_default()
    }
}

/// 32bpp ARGB 彩色光标(浅色芯 + 深色描边,透明底)。
unsafe fn create_color_cursor(sprite: CrosshairSprite) -> Option<HCURSOR> {
    let size = sprite.size as i32;
    let rgba = sprite.rgba();
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: size,
            biHeight: -size,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        bmiColors: [RGBQUAD::default(); 1],
    };
    let mut bits: *mut c_void = std::ptr::null_mut();
    let color = CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;
    if bits.is_null() {
        let _ = DeleteObject(color.into());
        return None;
    }
    {
        let dest = std::slice::from_raw_parts_mut(bits.cast::<u8>(), sprite.size * sprite.size * 4);
        for (src, dst) in rgba.chunks_exact(4).zip(dest.chunks_exact_mut(4)) {
            dst[0] = src[2];
            dst[1] = src[1];
            dst[2] = src[0];
            dst[3] = src[3];
        }
    }
    let stride = sprite.size.div_ceil(16) * 2;
    let and_bits = vec![0xffu8; stride * sprite.size];
    let mask = CreateBitmap(size, size, 1, 1, Some(and_bits.as_ptr().cast::<c_void>()));
    if mask.is_invalid() {
        let _ = DeleteObject(color.into());
        return None;
    }
    let (hot_x, hot_y) = sprite.hotspot();
    let icon_info = ICONINFO {
        fIcon: false.into(),
        xHotspot: hot_x as u32,
        yHotspot: hot_y as u32,
        hbmMask: mask,
        hbmColor: color,
    };
    let icon = CreateIconIndirect(&icon_info);
    let _ = DeleteObject(color.into());
    let _ = DeleteObject(mask.into());
    icon.ok().map(|handle| HCURSOR(handle.0))
}

/// 彩色光标失败时的最小双色回退:AND/XOR 平面(白芯黑边)。
unsafe fn create_mono_cursor(sprite: CrosshairSprite) -> Option<HCURSOR> {
    let cx = GetSystemMetrics(SM_CXCURSOR).max(sprite.size as i32);
    let cy = GetSystemMetrics(SM_CYCURSOR).max(sprite.size as i32);
    if cx <= 0 || cy <= 0 {
        return None;
    }
    let width = cx as usize;
    let height = cy as usize;
    let stride = width.div_ceil(16) * 2;
    let mut and_plane = vec![0xffu8; stride * height];
    let mut xor_plane = vec![0u8; stride * height];
    let (hot_x, hot_y) = sprite.hotspot();
    let origin_x = width.saturating_sub(sprite.size) / 2;
    let origin_y = height.saturating_sub(sprite.size) / 2;
    for y in 0..sprite.size {
        for x in 0..sprite.size {
            let px = origin_x + x;
            let py = origin_y + y;
            let bit = 7 - (px % 8);
            let index = py * stride + px / 8;
            match sprite.pixel(x, y) {
                CrosshairPixel::Empty => {}
                // 浅芯:AND 清零 + XOR 置位 → 白色。
                CrosshairPixel::Core => {
                    and_plane[index] &= !(1 << bit);
                    xor_plane[index] |= 1 << bit;
                }
                // 深描边:仅 AND 清零 → 黑色。外侧白边与线芯一样画成白色。
                CrosshairPixel::Outline => {
                    and_plane[index] &= !(1 << bit);
                }
                CrosshairPixel::Halo => {
                    and_plane[index] &= !(1 << bit);
                    xor_plane[index] |= 1 << bit;
                }
            }
        }
    }
    CreateCursor(
        None,
        (origin_x + hot_x) as i32,
        (origin_y + hot_y) as i32,
        cx,
        cy,
        and_plane.as_ptr().cast::<c_void>(),
        xor_plane.as_ptr().cast::<c_void>(),
    )
    .ok()
}

fn map_virtual_key(vk: u32) -> Option<LogicalKey> {
    match vk {
        VK_RETURN => Some(LogicalKey::Enter),
        VK_ESCAPE => Some(LogicalKey::Escape),
        VK_TAB => Some(LogicalKey::Tab),
        VK_SPACE => Some(LogicalKey::Space),
        VK_HOME => Some(LogicalKey::Home),
        VK_END => Some(LogicalKey::End),
        VK_LEFT => Some(LogicalKey::ArrowLeft),
        VK_UP => Some(LogicalKey::ArrowUp),
        VK_RIGHT => Some(LogicalKey::ArrowRight),
        VK_DOWN => Some(LogicalKey::ArrowDown),
        VK_C => Some(LogicalKey::CopyColor),
        VK_D => Some(LogicalKey::ToggleEyedropper),
        VK_F => Some(LogicalKey::CycleColorFormat),
        VK_U => Some(LogicalKey::ToggleRuler),
        VK_OEM_COMMA => Some(LogicalKey::HistoryPrev),
        VK_OEM_PERIOD => Some(LogicalKey::HistoryNext),
        // 文本编辑的退格/删除(非编辑态下引擎忽略)。
        VK_BACK | VK_DELETE => Some(LogicalKey::Delete),
        // R5 注册表:工具快捷键(A/R/E/H/M/T/N/S/G/K/X)进入标注模式并选工具;
        // L/P/B 是合并工具的等效模式(直线/画笔/模糊)。C 保留为取色。
        // 非选中态/关闭即时标注时由引擎忽略。
        VK_A => Some(LogicalKey::Tool(AnnotationTool::Arrow)),
        VK_R => Some(LogicalKey::Tool(AnnotationTool::Rect)),
        VK_E => Some(LogicalKey::Tool(AnnotationTool::Ellipse)),
        VK_H => Some(LogicalKey::Tool(AnnotationTool::Highlighter)),
        VK_M => Some(LogicalKey::Tool(AnnotationTool::Mosaic)),
        VK_T => Some(LogicalKey::Tool(AnnotationTool::Text)),
        VK_N => Some(LogicalKey::Tool(AnnotationTool::Number)),
        VK_S => Some(LogicalKey::Tool(AnnotationTool::Spotlight)),
        VK_G => Some(LogicalKey::Tool(AnnotationTool::Magnifier)),
        VK_K => Some(LogicalKey::Tool(AnnotationTool::Sticker)),
        VK_X => Some(LogicalKey::Tool(AnnotationTool::Erase)),
        VK_L => Some(LogicalKey::Mode(ToolMode::Line)),
        VK_P => Some(LogicalKey::Mode(ToolMode::Pen)),
        VK_B => Some(LogicalKey::Mode(ToolMode::Blur)),
        _ => None,
    }
}

/// Ctrl 组合快捷键映射：撤销/重做、跨屏速搜抽屉(Ctrl+K)、快捷复制/保存/粘贴(Ctrl+C/S/V)。
fn map_ctrl_shortcut(vk: u32, shift: bool) -> Option<LogicalKey> {
    match vk {
        VK_Z => Some(if shift {
            LogicalKey::Redo
        } else {
            LogicalKey::Undo
        }),
        VK_Y => Some(LogicalKey::Redo),
        VK_K => Some(LogicalKey::WindowPicker),
        VK_C => Some(LogicalKey::CopyAction),
        VK_S => Some(LogicalKey::SaveAction),
        VK_V => Some(LogicalKey::PasteAction),
        _ => None,
    }
}

/// 单次合成耗时(首帧及 Redraw 路径调用;ADR-007 护栏的可观察基线)。
fn compose_canvas(canvas: &mut Canvas) -> Option<(Duration, composer::IntRect)> {
    let started = Instant::now();
    let (w, h) = canvas.composer.size();
    let expected = w as usize * h as usize * 4;
    // 壳侧防御:compose_* 要求 out 长度与冻结帧严格一致,越界会 panic;
    // 长度不符时跳过本次合成而非崩溃。
    if canvas.scratch.len() == expected && canvas.present_buf.len() == expected {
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
        swizzle_rect(
            &canvas.scratch,
            &mut canvas.present_buf,
            w as i32,
            h as i32,
            dirty,
        );
        canvas.last_scene = Some(scene);
        return Some((started.elapsed(), dirty));
    }
    None
}

/// RGBA→BGRA 通道交换,输出到呈现缓冲。
#[cfg(test)]
fn swizzle_rgba_to_bgra(src: &[u8], dst: &mut [u8]) {
    let pixels = (src.len().min(dst.len()) / 4) as i32;
    swizzle_rect(
        src,
        dst,
        pixels.max(1),
        1,
        composer::IntRect {
            x: 0,
            y: 0,
            width: pixels.max(1),
            height: 1,
        },
    );
}

/// 只交换脏矩形内的 R/B,避免每次鼠标移动扫完整屏。
fn swizzle_rect(src: &[u8], dst: &mut [u8], width: i32, height: i32, rect: composer::IntRect) {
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
            d[0] = s[2];
            d[1] = s[1];
            d[2] = s[0];
            d[3] = 255;
        }
    }
}

/// 仅在引擎要求 Redraw 时重合成;WM_PAINT 直接呈现缓存位图(ADR-007)。
fn present(timing: bool, hwnd: HWND, canvas: &mut Canvas) {
    let started = if timing { Some(Instant::now()) } else { None };
    let composed = compose_canvas(canvas);
    if let Some((_, dirty)) = composed {
        unsafe {
            blit_dirty(
                hwnd,
                canvas.width,
                canvas.height,
                &canvas.present_buf,
                dirty,
            )
        };
    }
    if let Some(started) = started {
        eprintln!(
            "Cropmark overlay {}x{} present: compose+swizzle={:?}, total={:?}",
            canvas.width,
            canvas.height,
            composed.map(|(elapsed, _)| elapsed),
            started.elapsed()
        );
    }
}

/// 呈现路径选择:客户区与冻结帧尺寸一致时 1:1 直拷(无插值/缩放),
/// 不一致(DPI 虚拟化或抓屏分辨率不同)才走按比例拉伸。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BlitPlan {
    /// 1:1 `SetDIBitsToDevice`。
    Exact,
    /// `StretchDIBits`(显式 COLORONCOLOR)。
    Scaled,
}

fn blit_plan(client: (i32, i32), source: (i32, i32)) -> BlitPlan {
    if client.0 == source.0 && client.1 == source.1 {
        BlitPlan::Exact
    } else {
        BlitPlan::Scaled
    }
}

/// 呈现一帧合成位图(R21 呈现诊断):
/// - 客户区与冻结帧尺寸一致(per-monitor v2 下恒等)时走 `SetDIBitsToDevice`
///   1:1 直拷,不经过任何拉伸/插值,选区画面与冻结帧物理像素一一对应;
/// - 尺寸不一致(DPI 虚拟化或抓屏分辨率不同)时才按比例 `StretchDIBits`,
///   并显式设置 `COLORONCOLOR`,避免默认 BLACKONWHITE 拉伸造成的模糊/色深减半。
unsafe fn blit(hwnd: HWND, width: i32, height: i32, bgra: &[u8]) {
    // 集成测试以空 hwnd 驱动 feed_event:跳过真实 blit。
    if hwnd.0.is_null() {
        return;
    }
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            biHeight: -height,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        bmiColors: [RGBQUAD::default(); 1],
    };
    let hdc = GetDC(Some(hwnd));
    if hdc.0.is_null() {
        return;
    }
    let mut client = RECT::default();
    let _ = GetClientRect(hwnd, &mut client);
    let dest_w = (client.right - client.left).max(1);
    let dest_h = (client.bottom - client.top).max(1);
    match blit_plan((dest_w, dest_h), (width, height)) {
        BlitPlan::Exact => {
            let _ = SetDIBitsToDevice(
                hdc,
                0,
                0,
                width as u32,
                height as u32,
                0,
                0,
                0,
                height as u32,
                bgra.as_ptr().cast::<c_void>(),
                &info,
                DIB_RGB_COLORS,
            );
        }
        BlitPlan::Scaled => {
            let _ = SetStretchBltMode(hdc, COLORONCOLOR);
            let _ = StretchDIBits(
                hdc,
                0,
                0,
                dest_w,
                dest_h,
                0,
                0,
                width,
                height,
                Some(bgra.as_ptr().cast::<c_void>()),
                &info,
                DIB_RGB_COLORS,
                SRCCOPY,
            );
        }
    }
    let _ = ReleaseDC(Some(hwnd), hdc);
}

/// 只把脏行带送到窗口。客户区与帧不一致时退回整帧 blit。
unsafe fn blit_dirty(hwnd: HWND, width: i32, height: i32, bgra: &[u8], dirty: composer::IntRect) {
    if hwnd.0.is_null() {
        return;
    }
    let mut client = RECT::default();
    let _ = GetClientRect(hwnd, &mut client);
    let dest_w = (client.right - client.left).max(1);
    let dest_h = (client.bottom - client.top).max(1);
    if blit_plan((dest_w, dest_h), (width, height)) != BlitPlan::Exact
        || dirty.is_empty()
        || (dirty.x <= 0 && dirty.y <= 0 && dirty.right() >= width && dirty.bottom() >= height)
    {
        blit(hwnd, width, height, bgra);
        return;
    }
    let y = dirty.y.clamp(0, height.max(0));
    let band_h = (dirty.bottom().min(height) - y).max(0);
    if band_h <= 0 {
        return;
    }
    let stride = width as usize * 4;
    let offset = y as usize * stride;
    if offset >= bgra.len() {
        return;
    }
    let hdc = GetDC(Some(hwnd));
    if hdc.0.is_null() {
        return;
    }
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            biHeight: -band_h,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        bmiColors: [RGBQUAD::default(); 1],
    };
    let _ = SetDIBitsToDevice(
        hdc,
        0,
        y,
        width as u32,
        band_h as u32,
        0,
        0,
        0,
        band_h as u32,
        bgra[offset..].as_ptr().cast::<c_void>(),
        &info,
        DIB_RGB_COLORS,
    );
    let _ = ReleaseDC(Some(hwnd), hdc);
}

/// R21 呈现诊断(仅 `CROPMARK_CAPTURE_TIMING` 门控):一行记录冻结帧、
/// 显示器物理尺寸、窗口客户区尺寸、冻结帧 scale 与进程 DPI 感知上下文。
/// 三者一致即为 1:1 无插值;客户区不一致时先定位抓屏分辨率还是窗口虚拟化。
unsafe fn log_present_diagnostics(hwnd: HWND, frame: (u32, u32), monitor: (u32, u32), scale: f32) {
    if std::env::var_os("CROPMARK_CAPTURE_TIMING").is_none() {
        return;
    }
    let mut client = RECT::default();
    let _ = GetClientRect(hwnd, &mut client);
    let awareness = GetAwarenessFromDpiAwarenessContext(GetThreadDpiAwarenessContext());
    eprintln!(
        "Cropmark overlay present: frame={}x{} monitor={}x{} client={}x{} scale={scale:.3} awareness={awareness:?}",
        frame.0,
        frame.1,
        monitor.0,
        monitor.1,
        (client.right - client.left).max(0),
        (client.bottom - client.top).max(0),
    );
}

unsafe fn create_overlay_window(
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    scale: f64,
) -> Result<HWND, CaptureError> {
    let instance =
        GetModuleHandleW(None).map_err(|_| CaptureError::api("error.capture.window_create"))?;
    // A registered class lives for the process lifetime. Reuse one per cursor scale.
    static CLASSES: OnceLock<Mutex<HashMap<u64, Vec<u16>>>> = OnceLock::new();
    let class_name = {
        let mut classes = CLASSES
            .get_or_init(Default::default)
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let key = scale.to_bits();
        if let std::collections::hash_map::Entry::Vacant(entry) = classes.entry(key) {
            let name: Vec<u16> = format!("{CLASS}{key}\0").encode_utf16().collect();
            let class = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(wnd_proc),
                hInstance: instance.into(),
                hCursor: crosshair_cursor(scale),
                lpszClassName: PCWSTR(name.as_ptr()),
                ..Default::default()
            };
            if RegisterClassExW(&class) == 0 {
                return Err(CaptureError::api("error.capture.window_register"));
            }
            entry.insert(name);
        }
        classes[&key].clone()
    };
    let hwnd = CreateWindowExW(
        WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
        PCWSTR(class_name.as_ptr()),
        PCWSTR::null(),
        WS_POPUP,
        x,
        y,
        w,
        h,
        None,
        None,
        Some(instance.into()),
        None,
    )
    .map_err(|_| CaptureError::api("error.capture.window_open"))?;
    // 框选时不启用输入法，否则中文模式会把 T 等工具快捷键当成拼音。
    let _ = ImmAssociateContextEx(hwnd, HIMC::default(), 0);
    remember_foreground(hwnd);
    let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), x, y, w, h, SWP_SHOWWINDOW);
    let _ = ShowWindow(hwnd, SW_SHOW);
    let _ = SetForegroundWindow(hwnd);
    let _ = UpdateWindow(hwnd);
    Ok(hwnd)
}

fn client_point(lparam: LPARAM) -> (i32, i32) {
    let packed = lparam.0 as u32;
    let x = packed as i16 as i32;
    let y = (packed >> 16) as i16 as i32;
    (x, y)
}

/// 客户区坐标 → 引擎物理像素。客户区与冻结帧尺寸不一致时(DPI 拉伸)
/// 按比例映射,否则选框会相对光标越拖越偏。
fn map_client_to_engine(x: i32, y: i32, client: RECT, engine_w: i32, engine_h: i32) -> (i32, i32) {
    let cw = (client.right - client.left).max(1) as i64;
    let ch = (client.bottom - client.top).max(1) as i64;
    let ew = engine_w.max(1) as i64;
    let eh = engine_h.max(1) as i64;
    if cw == ew && ch == eh {
        return (x, y);
    }
    ((x as i64 * ew / cw) as i32, (y as i64 * eh / ch) as i32)
}

/// 屏幕物理坐标 → 冻结帧坐标。减去当前显示器物理原点,不乘 DPI。
/// 帧外(其它显示器、负坐标、右/下开边界)返回 None;帧内再钳到最后一像素。
fn map_screen_to_frame(
    screen_x: i32,
    screen_y: i32,
    origin_x: i32,
    origin_y: i32,
    frame_w: i32,
    frame_h: i32,
) -> Option<(i32, i32)> {
    let frame_w = frame_w.max(1);
    let frame_h = frame_h.max(1);
    let x = i64::from(screen_x) - i64::from(origin_x);
    let y = i64::from(screen_y) - i64::from(origin_y);
    if x < 0 || y < 0 || x >= i64::from(frame_w) || y >= i64::from(frame_h) {
        return None;
    }
    let max_x = i64::from(frame_w - 1);
    let max_y = i64::from(frame_h - 1);
    Some((x.clamp(0, max_x) as i32, y.clamp(0, max_y) as i32))
}

fn read_screen_cursor() -> Option<(i32, i32)> {
    unsafe {
        let mut point = POINT::default();
        GetCursorPos(&mut point).ok()?;
        Some((point.x, point.y))
    }
}

/// 首帧前写入指针。`None` 或帧外不调用 `seed_cursor`,光标保持无效。
fn seed_frame_cursor(
    engine: &mut SelectionEngine,
    screen: Option<(i32, i32)>,
    origin: (i32, i32),
    frame: (i32, i32),
) -> bool {
    let Some((screen_x, screen_y)) = screen else {
        return false;
    };
    let Some((x, y)) =
        map_screen_to_frame(screen_x, screen_y, origin.0, origin.1, frame.0, frame.1)
    else {
        return false;
    };
    engine.seed_cursor(x, y);
    true
}

/// 优先 GetCursorPos + ScreenToClient(物理像素、捕获后窗外仍准);
/// 失败再退回 lParam 的 16 位客户区坐标。按下坐标每次重读,不用 seed。
unsafe fn engine_point(hwnd: HWND, lparam: LPARAM, engine_w: i32, engine_h: i32) -> (i32, i32) {
    let mut client = RECT::default();
    let _ = GetClientRect(hwnd, &mut client);
    let (x, y) = {
        let mut point = POINT::default();
        if GetCursorPos(&mut point).is_ok() && ScreenToClient(hwnd, &mut point).as_bool() {
            (point.x, point.y)
        } else {
            client_point(lparam)
        }
    };
    map_client_to_engine(x, y, client, engine_w, engine_h)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct ModifierKeys {
    shift: bool,
    ctrl: bool,
    alt: bool,
}

unsafe fn read_modifiers() -> ModifierKeys {
    ModifierKeys {
        shift: GetKeyState(VK_SHIFT as i32) < 0,
        ctrl: GetKeyState(VK_CONTROL as i32) < 0,
        alt: GetKeyState(VK_MENU as i32) < 0,
    }
}

fn modifiers_for_key_event(current: ModifierKeys, vk: u32, is_down: bool) -> ModifierKeys {
    if !is_down {
        return current;
    }
    let mut next = current;
    match vk {
        VK_SHIFT => next.shift = true,
        VK_CONTROL => next.ctrl = true,
        VK_MENU => next.alt = true,
        _ => {}
    }
    next
}

/// 仅在修饰键状态变化时更新壳缓存并通知引擎，避免高频鼠标移动产生多余重绘。
fn apply_modifiers(state: &mut ShellState, modifiers: ModifierKeys, hwnd: HWND) -> bool {
    if state.shift_down == modifiers.shift
        && state.ctrl_down == modifiers.ctrl
        && state.alt_down == modifiers.alt
    {
        return false;
    }
    state.shift_down = modifiers.shift;
    state.ctrl_down = modifiers.ctrl;
    state.alt_down = modifiers.alt;
    feed_event(
        state,
        InputEvent::ModifiersChanged {
            shift: state.shift_down,
            ctrl: state.ctrl_down,
            alt: state.alt_down,
        },
        hwnd,
    )
}

unsafe fn sync_modifiers(state: &mut ShellState, hwnd: HWND) -> bool {
    apply_modifiers(state, read_modifiers(), hwnd)
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_KILLFOCUS => {
            // 失焦即取消:键盘 Esc/Enter 只送前台窗口,失焦后继续泵只会永挂。
            // 但仅"曾获得焦点后又失去"才取消——建窗期 SetForegroundWindow 可能被
            // 前台锁拒绝,焦点弹跳产生的 KILLFOCUS 不得误杀会话(另留 500ms 宽限)。
            // 焦点落到本进程其它窗(toast/贴图/预览)时不取消,否则点贴图会
            // 拆掉覆盖层,鼠标尚未松开的点击穿透到下方置顶应用并把它关掉。
            if foreground_belongs_to_self() {
                return LRESULT(0);
            }
            let done = STATE.with(|slot| {
                let mut guard = slot.borrow_mut();
                let Some(state) = guard.as_mut() else {
                    return false;
                };
                if !state.had_focus || state.created_at.elapsed() < Duration::from_millis(500) {
                    return false;
                }
                log::debug!(
                    "capture overlay lost focus after {:?}",
                    state.created_at.elapsed()
                );
                cancel_on_focus_loss(state)
            });
            if done {
                let _ = ReleaseCapture();
                PostQuitMessage(0);
            }
            LRESULT(0)
        }
        WM_SETFOCUS => {
            let done = STATE.with(|slot| {
                let mut guard = slot.borrow_mut();
                let Some(state) = guard.as_mut() else {
                    return false;
                };
                state.had_focus = true;
                sync_modifiers(state, hwnd)
            });
            if done {
                let _ = ReleaseCapture();
                PostQuitMessage(0);
            }
            LRESULT(0)
        }
        WM_PAINT => {
            // 建窗时还没有输入事件,必须先合成首帧,否则零填充缓存会铺满黑屏。
            // 后续 WM_PAINT 复用缓存,只在引擎 Redraw 时更新合成。
            STATE.with(|slot| {
                if let Some(state) = slot.borrow_mut().as_mut() {
                    if state.canvas.last_scene.is_none() {
                        compose_canvas(&mut state.canvas);
                    }
                    blit(
                        hwnd,
                        state.canvas.width,
                        state.canvas.height,
                        &state.canvas.present_buf,
                    );
                }
            });
            let mut rect = RECT::default();
            let _ = GetClientRect(hwnd, &mut rect);
            let _ = ValidateRect(Some(hwnd), Some(&rect));
            LRESULT(0)
        }
        WM_SETCURSOR => {
            // 引擎光标提示(chrome 优先):菜单项/图标轨按钮→手型,放大镜面板→
            // 箭头,手柄/边→resize 箭头,选区内部→移动,其他→双色十字(ADR-1)。
            let (hint, scale) = STATE
                .with(|slot| {
                    slot.borrow().as_ref().map(|state| {
                        let (x, y) = state.canvas.engine.cursor();
                        (state.canvas.engine.cursor_for(x, y), state.scale)
                    })
                })
                .unwrap_or((CursorHint::Crosshair, 1.0));
            if let Some(cursor) = cursor_handle(hint, scale) {
                let _ = SetCursor(Some(cursor));
            }
            LRESULT(1)
        }
        WM_MOUSEMOVE | WM_LBUTTONDOWN | WM_LBUTTONUP | WM_RBUTTONDOWN => {
            if msg == WM_LBUTTONDOWN {
                cancel_preedit(hwnd);
                let _ = SetCapture(hwnd);
            }
            if msg == WM_LBUTTONUP {
                let _ = ReleaseCapture();
            }
            let (engine_w, engine_h) = STATE.with(|slot| {
                slot.borrow()
                    .as_ref()
                    .map(|state| (state.canvas.width, state.canvas.height))
                    .unwrap_or((1, 1))
            });
            let (x, y) = engine_point(hwnd, lparam, engine_w, engine_h);
            let event = match msg {
                WM_MOUSEMOVE => InputEvent::PointerMove { x, y },
                WM_LBUTTONDOWN => InputEvent::LeftDown { x, y },
                WM_LBUTTONUP => InputEvent::LeftUp { x, y },
                _ => InputEvent::RightDown { x, y },
            };
            let done = STATE.with(|slot| {
                let mut guard = slot.borrow_mut();
                let Some(state) = guard.as_mut() else {
                    return false;
                };
                if sync_modifiers(state, hwnd) {
                    return true;
                }
                feed_event(state, event, hwnd)
            });
            if done {
                let _ = ReleaseCapture();
                PostQuitMessage(0);
            } else if msg != WM_MOUSEMOVE {
                // 文字在按下时开始编辑，气泡在松开时开始。
                sync_text_input(hwnd);
            }
            LRESULT(0)
        }
        // R7:滚轮在命中栈父子层级间切换高亮;引擎在无高亮时忽略。
        WM_MOUSEWHEEL => {
            let delta = ((wparam.0 >> 16) as i16) as i32;
            let done = STATE.with(|slot| {
                let mut guard = slot.borrow_mut();
                let Some(state) = guard.as_mut() else {
                    return false;
                };
                feed_event(state, InputEvent::Wheel { delta }, hwnd)
            });
            if done {
                PostQuitMessage(0);
            }
            LRESULT(0)
        }
        WM_KEYDOWN | WM_KEYUP | WM_SYSKEYDOWN | WM_SYSKEYUP => {
            let vk = wparam.0 as u32;
            let is_down = msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN;
            let is_sys = msg == WM_SYSKEYDOWN || msg == WM_SYSKEYUP;
            if is_sys && vk == VK_F4 {
                return DefWindowProcW(hwnd, msg, wparam, lparam);
            }
            if is_down && vk == VK_ESCAPE && cancel_preedit(hwnd) {
                return LRESULT(0);
            }
            let (done, consumed) = STATE.with(|slot| {
                let mut guard = slot.borrow_mut();
                let Some(state) = guard.as_mut() else {
                    return (false, false);
                };
                if vk == VK_SHIFT || vk == VK_CONTROL || vk == VK_MENU {
                    let modifiers = modifiers_for_key_event(read_modifiers(), vk, is_down);
                    return (apply_modifiers(state, modifiers, hwnd), true);
                }
                if is_down {
                    if sync_modifiers(state, hwnd) {
                        return (true, true);
                    }
                    let shift = state.shift_down;
                    // Ctrl 组合快捷键:撤销/重做、速搜抽屉(Ctrl+K)、快捷复制/保存/粘贴(Ctrl+C/S/V)。
                    if state.ctrl_down {
                        if let Some(key) = map_ctrl_shortcut(vk, shift) {
                            return (feed_event(state, InputEvent::Key { key, shift }, hwnd), true);
                        }
                    }
                    if let Some(key) = map_virtual_key(vk) {
                        // Ctrl/Alt 组合不作为工具/模式/取色/格式/切模式快捷键。
                        if (state.ctrl_down || state.alt_down)
                            && matches!(
                                key,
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
                        {
                            return (false, false);
                        }
                        // 文本输入态（文字标注或窗口速搜抽屉）下，可打印字母与空格交 WM_CHAR/IME 处理。
                        if state.canvas.engine.accepts_text_input()
                            && matches!(
                                key,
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
                        {
                            return (false, false);
                        }
                        return (feed_event(state, InputEvent::Key { key, shift }, hwnd), true);
                    }
                }
                (false, false)
            });
            if done {
                PostQuitMessage(0);
            } else if is_down {
                // 抽屉开关(Ctrl+K / Esc)与文字标注起止均立即同步 IME 状态。
                sync_text_input(hwnd);
            }
            if is_sys && !consumed {
                return DefWindowProcW(hwnd, msg, wparam, lparam);
            }
            LRESULT(0)
        }
        WM_CHAR => {
            let ch = STATE.with(|slot| {
                let mut guard = slot.borrow_mut();
                let state = guard.as_mut()?;
                if !state.canvas.engine.accepts_text_input() {
                    return None;
                }
                decode_char(&mut state.high_surrogate, wparam.0 as u16)
            });
            if let Some(ch) = ch.filter(|ch| !ch.is_control()) {
                send_text_input(hwnd, InputEvent::Text(ch.to_string()));
                position_composition_window(hwnd);
            }
            LRESULT(0)
        }
        WM_IME_SETCONTEXT => {
            // 组合文字已由合成器绘制，保留系统候选窗。
            let flags = lparam.0 & !(ISC_SHOWUICOMPOSITIONWINDOW as isize);
            DefWindowProcW(hwnd, msg, wparam, LPARAM(flags))
        }
        WM_IME_STARTCOMPOSITION => {
            position_composition_window(hwnd);
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_IME_COMPOSITION => {
            let flags = lparam.0 as u32;
            let himc = ImmGetContext(hwnd);
            if himc.0.is_null() {
                return DefWindowProcW(hwnd, msg, wparam, lparam);
            }
            let result = (flags & GCS_RESULTSTR.0 != 0)
                .then(|| read_ime_string(himc, GCS_RESULTSTR))
                .flatten();
            let preedit = if flags == 0 {
                Some(String::new())
            } else if flags & GCS_COMPSTR.0 != 0 {
                Some(read_ime_string(himc, GCS_COMPSTR).unwrap_or_default())
            } else {
                None
            };
            let _ = ImmReleaseContext(hwnd, himc);
            // 部分输入法一次消息同时提交旧词并开始下一段组合。
            if let Some(text) = result {
                send_text_input(hwnd, InputEvent::Text(text));
                position_composition_window(hwnd);
            } else if flags & GCS_RESULTSTR.0 != 0 {
                // 读不到结果时保留系统 WM_IME_CHAR → WM_CHAR 回退路径。
                return DefWindowProcW(hwnd, msg, wparam, lparam);
            }
            if let Some(text) = preedit {
                send_text_input(hwnd, InputEvent::Composition(text));
            }
            LRESULT(0)
        }
        WM_IME_ENDCOMPOSITION => {
            send_text_input(hwnd, InputEvent::Composition(String::new()));
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_DESTROY => {
            ACTIVE_SHELL_HWND.store(0, Ordering::SeqCst);
            PostQuitMessage(0);
            LRESULT(0)
        }
        WM_CLOSE => {
            log::debug!("capture overlay close requested");
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_SNAP_RESULT => {
            STATE.with(|slot| {
                let mut guard = slot.borrow_mut();
                let Some(state) = guard.as_mut() else {
                    return;
                };
                apply_snap_wake(state, hwnd);
            });
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

// IMM 调用可能同步重入 wnd_proc，必须先释放 STATE 的借用。
unsafe fn sync_text_input(hwnd: HWND) {
    let Some((enabled, changed)) = STATE.with(|slot| {
        let mut guard = slot.borrow_mut();
        let state = guard.as_mut()?;
        let enabled = state.canvas.engine.accepts_text_input();
        let changed = state.ime_enabled != enabled;
        state.ime_enabled = enabled;
        state.high_surrogate = None;
        Some((enabled, changed))
    }) else {
        return;
    };
    if changed {
        let flags = if enabled { IACE_DEFAULT } else { 0 };
        let _ = ImmAssociateContextEx(hwnd, HIMC::default(), flags);
    }
    if enabled {
        position_composition_window(hwnd);
    }
}

fn send_text_input(hwnd: HWND, event: InputEvent) {
    STATE.with(|slot| {
        if let Some(state) = slot.borrow_mut().as_mut() {
            if !state.canvas.engine.accepts_text_input() {
                return;
            }
            if let InputEvent::Composition(text) = &event {
                if state.canvas.engine.preedit_text() == Some(text.as_str()) {
                    return;
                }
            }
            feed_event(state, event, hwnd);
        }
    });
}

unsafe fn cancel_preedit(hwnd: HWND) -> bool {
    let composing = STATE.with(|slot| {
        let guard = slot.borrow();
        guard
            .as_ref()
            .and_then(|s| s.canvas.engine.preedit_text())
            .is_some_and(|preedit| !preedit.is_empty())
    });
    if composing {
        let himc = ImmGetContext(hwnd);
        if !himc.0.is_null() {
            let _ = ImmNotifyIME(himc, NI_COMPOSITIONSTR, CPS_CANCEL, 0);
            let _ = ImmReleaseContext(hwnd, himc);
        }
        send_text_input(hwnd, InputEvent::Composition(String::new()));
    }
    composing
}

// Unicode 窗口的 WM_CHAR 每次只携带一个 UTF-16 码元。
fn decode_char(high: &mut Option<u16>, unit: u16) -> Option<char> {
    let prev = high.take();
    match unit {
        0xd800..=0xdbff => {
            *high = Some(unit);
            None
        }
        0xdc00..=0xdfff => char::decode_utf16([prev?, unit]).next()?.ok(),
        _ => char::from_u32(u32::from(unit)),
    }
}

/// 读取 IME 组合串/结果串(UTF-16 → String);空串返回 None。
unsafe fn read_ime_string(himc: HIMC, kind: IME_COMPOSITION_STRING) -> Option<String> {
    let bytes = ImmGetCompositionStringW(himc, kind, None, 0);
    if bytes <= 0 {
        return None;
    }
    let mut buffer = vec![0u16; (bytes as usize).div_ceil(2)];
    let written =
        ImmGetCompositionStringW(himc, kind, Some(buffer.as_mut_ptr().cast()), bytes as u32);
    if written <= 0 {
        return None;
    }
    buffer.truncate(written as usize / 2);
    String::from_utf16(&buffer)
        .ok()
        .filter(|text| !text.is_empty())
}

/// 把 IME 候选窗定位到文本光标处(客户区坐标);无编辑会话时为 no-op。
unsafe fn position_composition_window(hwnd: HWND) {
    let target = STATE.with(|slot| {
        let guard = slot.borrow();
        let state = guard.as_ref()?;
        let caret = state.canvas.engine.text_caret()?;
        let height = state.canvas.engine.active_text_line_height().ceil() as i32;
        Some((caret, height, state.canvas.width, state.canvas.height))
    });
    let Some(((x, y), height, engine_w, engine_h)) = target else {
        return;
    };
    let mut client = RECT::default();
    let _ = GetClientRect(hwnd, &mut client);
    let (cx, cy) = map_engine_to_client(x, y, client, engine_w, engine_h);
    let himc = ImmGetContext(hwnd);
    if himc.0.is_null() {
        return;
    }
    let (_, bottom) = map_engine_to_client(x, y + height, client, engine_w, engine_h);
    let area = RECT {
        left: cx,
        top: cy,
        right: cx + 1,
        bottom: bottom.max(cy + 1),
    };
    let form = COMPOSITIONFORM {
        dwStyle: CFS_POINT,
        ptCurrentPos: POINT {
            x: cx,
            y: area.bottom,
        },
        rcArea: area,
    };
    let candidate = CANDIDATEFORM {
        dwIndex: 0,
        dwStyle: CFS_EXCLUDE,
        ptCurrentPos: POINT { x: cx, y: cy },
        rcArea: area,
    };
    let _ = ImmSetCompositionWindow(himc, &form);
    let _ = ImmSetCandidateWindow(himc, &candidate);
    let _ = ImmReleaseContext(hwnd, himc);
}

/// 引擎物理像素 → 客户区坐标(DPI 拉伸下与 `map_client_to_engine` 互逆)。
fn map_engine_to_client(x: i32, y: i32, client: RECT, engine_w: i32, engine_h: i32) -> (i32, i32) {
    let cw = (client.right - client.left).max(1) as i64;
    let ch = (client.bottom - client.top).max(1) as i64;
    let ew = engine_w.max(1) as i64;
    let eh = engine_h.max(1) as i64;
    if cw == ew && ch == eh {
        return (x, y);
    }
    (
        (i64::from(x) * cw / ew) as i32,
        (i64::from(y) * ch / eh) as i32,
    )
}

unsafe fn pump() {
    let mut msg = MSG::default();
    loop {
        // GetMessageW 出错返回 -1(BOOL 非零),.as_bool() 会误判为真而死循环;
        // 只有严格大于 0 才是普通消息,0(WM_QUIT)与负数都退出。
        let result = GetMessageW(&mut msg, None, 0, 0);
        if result.0 <= 0 {
            break;
        }
        coalesce_mouse_move(&mut msg);
        let _ = TranslateMessage(&msg);
        DispatchMessageW(&msg);
    }
}

/// 合并队列里连续的 WM_MOUSEMOVE,只处理最后一次坐标,避免拖选时每条移动
/// 都同步全屏合成。遇到其它消息立即停,不越过按下/抬起。
unsafe fn coalesce_mouse_move(msg: &mut MSG) {
    if msg.message != WM_MOUSEMOVE {
        return;
    }
    let hwnd = msg.hwnd;
    let mut next = MSG::default();
    loop {
        if !PeekMessageW(&mut next, None, 0, 0, PM_NOREMOVE).as_bool() {
            break;
        }
        if next.message != WM_MOUSEMOVE || next.hwnd != hwnd {
            break;
        }
        if !PeekMessageW(&mut next, None, 0, 0, PM_REMOVE).as_bool() {
            break;
        }
        *msg = next;
    }
}

/// 阻塞线程池会复用线程。Esc 时 feed_event 和 WM_DESTROY 各 PostQuitMessage
/// 一次,第二次 WM_QUIT 留在队列里,下一次 pick_region 的 pump 会立刻退出,
/// 选区窗闪一下就没了。抽干残留 WM_QUIT。
unsafe fn drain_thread_quit() {
    let mut msg = MSG::default();
    while PeekMessageW(&mut msg, None, WM_QUIT, WM_QUIT, PM_REMOVE).as_bool() {}
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Condvar;
    use std::thread::ThreadId;

    use crate::capture::buffer::{accept_buffer, RawBuffer};
    use crate::capture::selection::AnnotationTool;
    use windows::Win32::UI::WindowsAndMessaging::{HWND_MESSAGE, IDC_CROSS};

    /// 合成壳状态:真实引擎+合成器,空 hwnd(blit 守卫跳过真实呈现)。
    /// wnd_proc 只做消息→InputEvent 映射,集成测试直接驱动 feed_event 即
    /// 等价覆盖「消息序列 → 终态/退出」链路。
    /// 默认关闭即时标注,避免工具条覆盖既有选区交互探针;
    /// 标注链路使用 [`test_state_with_flags`]。
    fn test_state(width: u32, height: u32) -> ShellState {
        test_state_with_flags(
            width,
            height,
            FeatureFlags {
                inline_annotation: false,
                ..FeatureFlags::default()
            },
        )
    }

    fn activate_action(state: &mut ShellState, hwnd: HWND, action: SelectionAction) -> bool {
        let toolbar = state.canvas.engine.unified_toolbar().expect("toolbar");
        let on_bar = toolbar
            .buttons
            .iter()
            .find(|(candidate, _)| *candidate == action)
            .map(|(_, rect)| *rect);
        let menu_open = state.canvas.engine.scene().menu_open;
        let in_menu = toolbar.menu.contains(&action);
        if menu_open && on_bar.is_some() && !in_menu {
            assert!(!feed_event(
                state,
                InputEvent::LeftDown { x: 1, y: 1 },
                hwnd
            ));
            let _ = feed_event(state, InputEvent::LeftUp { x: 1, y: 1 }, hwnd);
        }
        let rect = if state.canvas.engine.scene().menu_open && in_menu {
            let items = state.canvas.engine.unified_toolbar().unwrap().menu;
            let metrics = state.canvas.engine.metrics();
            let panel = composer::menu_panel(
                metrics,
                state.canvas.engine.menu_anchor(),
                state.canvas.engine.size(),
                &items,
            );
            composer::menu_item_rects(metrics, panel, &items)
                .into_iter()
                .find(|(candidate, _)| *candidate == action)
                .unwrap_or_else(|| panic!("{action:?} missing from menu"))
                .1
        } else {
            state
                .canvas
                .engine
                .unified_toolbar()
                .unwrap()
                .buttons
                .into_iter()
                .find(|(candidate, _)| *candidate == action)
                .unwrap_or_else(|| panic!("{action:?} missing from toolbar"))
                .1
        };
        let (cx, cy) = rect.center();
        assert!(!feed_event(
            state,
            InputEvent::LeftDown { x: cx, y: cy },
            hwnd
        ));
        feed_event(state, InputEvent::LeftUp { x: cx, y: cy }, hwnd)
    }

    fn test_state_with_flags(width: u32, height: u32, flags: FeatureFlags) -> ShellState {
        fn noop_copy_color(_text: &str, _hex: &str) {}
        fn noop_notice(_message: &str) {}
        fn noop_load_windows() -> Vec<crate::capture::selection::WorkspaceWindow> {
            Vec::new()
        }
        fn noop_set_window_shadow(_enabled: bool) {}
        fn noop_read_clipboard() -> Option<String> {
            None
        }
        let frame = accept_buffer(RawBuffer::ready(
            width,
            height,
            vec![60u8; (width * height * 4) as usize],
        ))
        .unwrap();
        let bytes = frame.rgba.len();
        ShellState {
            hooks: ShellHooks {
                copy_color: noop_copy_color,
                notify: noop_notice,
                load_windows: noop_load_windows,
                set_window_shadow: noop_set_window_shadow,
                read_clipboard_text: noop_read_clipboard,
            },
            canvas: Canvas {
                engine: SelectionEngine::new(width, height, flags)
                    .with_scale(frame.scale)
                    .with_annotation_options(AnnotationOptions {
                        text_input: true,
                        ..AnnotationOptions::default()
                    }),
                composer: Composer::new(&frame).unwrap(),
                scratch: vec![0; bytes],
                present_buf: vec![0; bytes],
                width: width as i32,
                height: height as i32,
                last_scene: None,
            },
            shift_down: false,
            ctrl_down: false,
            alt_down: false,
            ime_enabled: false,
            high_surrogate: None,
            outcome: None,
            window_outcome: None,
            timing: false,
            scale: frame.scale,
            had_focus: true,
            created_at: Instant::now() - Duration::from_secs(1),
            snap: None,
        }
    }

    fn key(key: LogicalKey) -> InputEvent {
        InputEvent::Key { key, shift: false }
    }

    #[test]
    fn zero_drag_then_escape_still_terminates() {
        let mut state = test_state(320, 200);
        let hwnd = HWND::default();
        // down→up 零位移:微选区被丢弃,会话继续(不终态)。
        assert!(!feed_event(
            &mut state,
            InputEvent::LeftDown { x: 50, y: 50 },
            hwnd
        ));
        assert!(!feed_event(
            &mut state,
            InputEvent::LeftUp { x: 50, y: 50 },
            hwnd
        ));
        assert!(state.outcome.is_none());
        // Esc 兜底退出。
        assert!(feed_event(&mut state, key(LogicalKey::Escape), hwnd));
        assert_eq!(state.outcome, Some(RegionOutcome::Cancelled));
    }

    #[test]
    fn drag_then_enter_confirms_and_terminates() {
        let mut state = test_state(320, 200);
        let hwnd = HWND::default();
        assert!(!feed_event(
            &mut state,
            InputEvent::LeftDown { x: 40, y: 30 },
            hwnd
        ));
        assert!(!feed_event(
            &mut state,
            InputEvent::PointerMove { x: 200, y: 120 },
            hwnd
        ));
        assert!(!feed_event(
            &mut state,
            InputEvent::LeftUp { x: 200, y: 120 },
            hwnd
        ));
        assert!(feed_event(&mut state, key(LogicalKey::Enter), hwnd));
        assert_eq!(
            state.outcome,
            Some(RegionOutcome::Preview(
                PhysicalRect {
                    x: 40,
                    y: 30,
                    width: 161,
                    height: 91
                },
                Vec::new()
            ))
        );
    }

    #[test]
    fn menu_open_escape_and_item_click_both_terminate() {
        let hwnd = HWND::default();
        // 菜单 open + 第一次 Esc → 关闭菜单并保留选区；第二次 Esc → Cancelled。
        let mut state = test_state(320, 200);
        for event in [
            InputEvent::LeftDown { x: 40, y: 30 },
            InputEvent::PointerMove { x: 200, y: 120 },
            InputEvent::LeftUp { x: 200, y: 120 },
            InputEvent::RightDown { x: 150, y: 100 },
        ] {
            assert!(!feed_event(&mut state, event, hwnd));
        }
        assert!(!feed_event(&mut state, key(LogicalKey::Escape), hwnd));
        assert!(state.outcome.is_none());
        assert!(state.canvas.engine.selection().is_some());
        assert!(feed_event(&mut state, key(LogicalKey::Escape), hwnd));
        assert_eq!(state.outcome, Some(RegionOutcome::Cancelled));
        // 菜单 open + 点击「复制」→ Quiet(Copy)。
        let mut state = test_state(320, 200);
        for event in [
            InputEvent::LeftDown { x: 40, y: 30 },
            InputEvent::PointerMove { x: 200, y: 120 },
            InputEvent::LeftUp { x: 200, y: 120 },
            InputEvent::RightDown { x: 150, y: 100 },
        ] {
            assert!(!feed_event(&mut state, event, hwnd));
        }
        assert!(activate_action(&mut state, hwnd, SelectionAction::Copy));
        assert_eq!(
            state.outcome,
            Some(RegionOutcome::Quiet(
                PhysicalRect {
                    x: 40,
                    y: 30,
                    width: 161,
                    height: 91
                },
                QuietAction::Copy,
                Vec::new()
            ))
        );
    }

    #[test]
    fn menu_annotate_requests_forced_preview_outcome() {
        let mut state = test_state(320, 200);
        let hwnd = HWND::default();
        for event in [
            InputEvent::LeftDown { x: 40, y: 30 },
            InputEvent::PointerMove { x: 200, y: 120 },
            InputEvent::LeftUp { x: 200, y: 120 },
            InputEvent::RightDown { x: 150, y: 100 },
        ] {
            assert!(!feed_event(&mut state, event, hwnd));
        }
        assert!(activate_action(&mut state, hwnd, SelectionAction::Annotate));
        // 「标注」必须与 Enter 确认区分:会话层据此强制打开预览编辑器。
        assert_eq!(
            state.outcome,
            Some(RegionOutcome::Annotate(
                PhysicalRect {
                    x: 40,
                    y: 30,
                    width: 161,
                    height: 91
                },
                Vec::new()
            ))
        );
    }

    #[test]
    fn annotate_outcome_needs_a_selection_and_keeps_rect() {
        let mut state = test_state(320, 200);
        assert_eq!(annotate_outcome(&state.canvas.engine), None);
        let hwnd = HWND::default();
        for event in [
            InputEvent::LeftDown { x: 5, y: 6 },
            InputEvent::PointerMove { x: 35, y: 46 },
            InputEvent::LeftUp { x: 35, y: 46 },
        ] {
            assert!(!feed_event(&mut state, event, hwnd));
        }
        let rect = state.canvas.engine.selection().unwrap();
        assert_eq!(
            annotate_outcome(&state.canvas.engine),
            Some(RegionOutcome::Annotate(rect, Vec::new()))
        );
    }

    #[test]
    fn ocr_outcome_needs_a_selection_and_keeps_rect() {
        let mut state = test_state(320, 200);
        assert_eq!(ocr_outcome(&state.canvas.engine), None);
        let hwnd = HWND::default();
        for event in [
            InputEvent::LeftDown { x: 5, y: 6 },
            InputEvent::PointerMove { x: 35, y: 46 },
            InputEvent::LeftUp { x: 35, y: 46 },
        ] {
            assert!(!feed_event(&mut state, event, hwnd));
        }
        let rect = state.canvas.engine.selection().unwrap();
        assert_eq!(
            ocr_outcome(&state.canvas.engine),
            Some(RegionOutcome::Ocr(rect, Vec::new()))
        );
    }

    #[test]
    fn edge_drag_release_outside_then_enter_terminates() {
        let mut state = test_state(320, 200);
        let hwnd = HWND::default();
        for event in [
            InputEvent::LeftDown { x: 40, y: 30 },
            InputEvent::PointerMove { x: 200, y: 120 },
            InputEvent::LeftUp { x: 200, y: 120 },
        ] {
            assert!(!feed_event(&mut state, event, hwnd));
        }
        // 边缘拖拽,up 落在画布外坐标(钳制):回 Selected,不终态。
        assert!(!feed_event(
            &mut state,
            InputEvent::LeftDown { x: 203, y: 100 },
            hwnd
        ));
        assert!(!feed_event(
            &mut state,
            InputEvent::PointerMove { x: 999, y: 100 },
            hwnd
        ));
        assert!(!feed_event(
            &mut state,
            InputEvent::LeftUp { x: 999, y: 100 },
            hwnd
        ));
        // EdgeResize 中 Esc 也能直接终态(另起会话验证 Enter 路径前先看钳制)。
        assert!(feed_event(&mut state, key(LogicalKey::Enter), hwnd));
        assert!(matches!(state.outcome, Some(RegionOutcome::Preview(..))));
        if let Some(RegionOutcome::Preview(rect, _)) = state.outcome {
            assert_eq!((rect.width, rect.height), (280, 91)); // 右边钳到 319
        }
        // EdgeResize 中 Esc → Cancelled。
        let mut state = test_state(320, 200);
        for event in [
            InputEvent::LeftDown { x: 40, y: 30 },
            InputEvent::PointerMove { x: 200, y: 120 },
            InputEvent::LeftUp { x: 200, y: 120 },
            InputEvent::LeftDown { x: 203, y: 100 },
        ] {
            assert!(!feed_event(&mut state, event, hwnd));
        }
        assert!(feed_event(&mut state, key(LogicalKey::Escape), hwnd));
        assert_eq!(state.outcome, Some(RegionOutcome::Cancelled));
    }

    #[test]
    fn focus_loss_cancels_instead_of_hanging() {
        let mut state = test_state(320, 200);
        let hwnd = HWND::default();
        // 拖到一半失焦(Alt+Tab/Win+D/点击另一屏):必须退出而非永挂。
        assert!(!feed_event(
            &mut state,
            InputEvent::LeftDown { x: 40, y: 30 },
            hwnd
        ));
        assert!(!feed_event(
            &mut state,
            InputEvent::PointerMove { x: 120, y: 90 },
            hwnd
        ));
        assert!(cancel_on_focus_loss(&mut state));
        assert_eq!(state.outcome, Some(RegionOutcome::Cancelled));
        // 已有终态时不再覆盖。
        assert!(!cancel_on_focus_loss(&mut state));
    }

    #[test]
    fn cursor_hints_map_to_win32_cursor_resources() {
        assert_eq!(cursor_resource(CursorHint::Pointer), Some(IDC_HAND));
        assert_eq!(cursor_resource(CursorHint::Arrow), Some(IDC_ARROW));
        assert_eq!(cursor_resource(CursorHint::Crosshair), None);
        assert_eq!(cursor_resource(CursorHint::Move), Some(IDC_SIZEALL));
        assert_eq!(cursor_resource(CursorHint::ResizeNS), Some(IDC_SIZENS));
        assert_eq!(cursor_resource(CursorHint::ResizeEW), Some(IDC_SIZEWE));
        assert_eq!(cursor_resource(CursorHint::ResizeNWSE), Some(IDC_SIZENWSE));
        assert_eq!(cursor_resource(CursorHint::ResizeNESW), Some(IDC_SIZENESW));
        let custom = cursor_handle(CursorHint::Crosshair, 1.0).expect("双色十字光标");
        let system = unsafe { LoadCursorW(None, IDC_CROSS) }.expect("系统十字");
        assert_ne!(custom.0, system.0);
        assert!(!custom.is_invalid());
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
        let tip = cx + sprite.arm;
        assert_eq!(sprite.pixel(tip, cy + half), CrosshairPixel::Core);
        assert_eq!(sprite.pixel(tip, cy + half + 1), CrosshairPixel::Outline);
        assert_eq!(
            sprite.pixel(cx, cy.saturating_sub(sprite.arm + 1)),
            CrosshairPixel::Outline
        );
        assert_eq!(
            sprite.pixel(
                cx,
                cy.saturating_sub(sprite.arm + 1 + CrosshairSprite::OUTLINE_PX)
            ),
            CrosshairPixel::Halo
        );
        assert_eq!(sprite.pixel(0, 0), CrosshairPixel::Empty);
        let rgba = sprite.rgba();
        let core = (cy * sprite.size + cx + 1) * 4;
        assert_eq!(&rgba[core..core + 4], &[0xf7, 0xf7, 0xf7, 0xff]);
        let outline_y = cy + half + 1;
        let outline = (outline_y * sprite.size + cx + sprite.arm) * 4;
        assert_eq!(&rgba[outline..outline + 4], &[0x00, 0x00, 0x00, 0xff]);
        let halo_y = cy.saturating_sub(sprite.arm + 1 + CrosshairSprite::OUTLINE_PX);
        let halo = (halo_y * sprite.size + cx) * 4;
        assert_eq!(&rgba[halo..halo + 4], &[0xff, 0xff, 0xff, 0xff]);
    }

    #[test]
    fn dual_color_crosshair_has_light_core_and_dark_outline() {
        assert_dual_color_crosshair(CrosshairSprite::for_scale(1.0));
        assert_dual_color_crosshair(CrosshairSprite::fallback());
        let fallback = unsafe { create_color_cursor(CrosshairSprite::fallback()) }
            .or_else(|| unsafe { create_mono_cursor(CrosshairSprite::fallback()) });
        assert!(fallback.is_some_and(|cursor| !cursor.is_invalid()));
    }

    #[test]
    fn crosshair_sprite_scales_arm_with_frame_scale() {
        let base = CrosshairSprite::for_scale(1.0);
        assert_eq!(base.arm, CrosshairSprite::BASE_ARM);
        assert_eq!(base.thickness, 3);
        // 200% 时臂长翻倍;线芯 3*2=6,抬到奇数 7。
        let scaled = CrosshairSprite::for_scale(2.0);
        assert_eq!(scaled.arm, base.arm * 2);
        assert_eq!(scaled.thickness, 7);
        assert_eq!(scaled.size % 2, 1);
        assert_dual_color_crosshair(scaled);
    }

    #[test]
    fn map_client_to_engine_is_identity_when_sizes_match() {
        let client = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
        };
        assert_eq!(
            map_client_to_engine(100, 200, client, 1920, 1080),
            (100, 200)
        );
    }

    #[test]
    fn map_client_to_engine_scales_when_client_is_logical() {
        // 150% DPI: 客户区 1920×1080,冻结帧 2880×1620。
        let client = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
        };
        assert_eq!(
            map_client_to_engine(640, 360, client, 2880, 1620),
            (960, 540)
        );
        assert_eq!(
            map_client_to_engine(1920, 1080, client, 2880, 1620),
            (2880, 1620)
        );
    }

    #[test]
    fn map_screen_to_frame_uses_physical_origin_and_rejects_outside() {
        // 主屏 100%:原点 (0,0),帧内原样,右/下开边界不钳进帧。
        assert_eq!(
            map_screen_to_frame(100, 40, 0, 0, 1920, 1080),
            Some((100, 40))
        );
        assert_eq!(
            map_screen_to_frame(1919, 1079, 0, 0, 1920, 1080),
            Some((1919, 1079))
        );
        assert_eq!(map_screen_to_frame(1920, 40, 0, 0, 1920, 1080), None);
        assert_eq!(map_screen_to_frame(10, 1080, 0, 0, 1920, 1080), None);
        assert_eq!(map_screen_to_frame(-1, 10, 0, 0, 1920, 1080), None);

        // 负坐标副屏:减去物理原点,不把全局坐标当帧坐标。
        assert_eq!(
            map_screen_to_frame(-100, 40, -1920, 0, 1920, 1080),
            Some((1820, 40))
        );
        assert_eq!(map_screen_to_frame(10, 40, -1920, 0, 1920, 1080), None);

        // 200% 副屏:GetCursorPos 与 physical_* 都是物理像素,不再乘 scale。
        // 逻辑原点 (1920,0)、scale 2 → 物理原点 (3840,0)、帧 3840×2160。
        assert_eq!(
            map_screen_to_frame(3840 + 200, 80, 3840, 0, 3840, 2160),
            Some((200, 80))
        );
        // 虚拟化客户区 1920×1080 的按下点与上面的物理 seed 落到同一引擎像素。
        let client = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
        };
        assert_eq!(map_client_to_engine(100, 40, client, 3840, 2160), (200, 80));

        // 150%:物理帧 2880×1620,客户区一半。指针 (960,540) 即客户区 (640,360)。
        assert_eq!(
            map_screen_to_frame(960, 540, 0, 0, 2880, 1620),
            Some((960, 540))
        );
        let client = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
        };
        assert_eq!(
            map_client_to_engine(640, 360, client, 2880, 1620),
            (960, 540)
        );

        // 显示器上但超出较小冻结帧:不 seed。
        assert_eq!(map_screen_to_frame(400, 10, 0, 0, 320, 200), None);
        // 原点下溢不得回绕成帧内坐标。
        assert_eq!(
            map_screen_to_frame(0, 0, i32::MIN, i32::MIN, 320, 200),
            None
        );
    }

    #[test]
    fn seed_frame_cursor_skips_failure_and_outside_points() {
        let mut state = test_state(320, 200);
        assert!(!seed_frame_cursor(
            &mut state.canvas.engine,
            None,
            (0, 0),
            (320, 200)
        ));
        assert!(!state.canvas.engine.cursor_valid());
        assert_eq!(state.canvas.engine.cursor(), (0, 0));

        assert!(!seed_frame_cursor(
            &mut state.canvas.engine,
            Some((400, 10)),
            (0, 0),
            (320, 200)
        ));
        assert!(!state.canvas.engine.cursor_valid());
        assert!(!state.canvas.engine.scene().cursor_valid);

        // 负原点副屏上的帧内点映射到帧坐标,不把全局坐标直接写入引擎。
        assert!(seed_frame_cursor(
            &mut state.canvas.engine,
            Some((-1880, 15)),
            (-1920, -40),
            (320, 200)
        ));
        assert!(state.canvas.engine.cursor_valid());
        assert_eq!(state.canvas.engine.cursor(), (40, 55));
        assert_eq!(state.canvas.engine.scene().cursor, (40, 55));

        let mut edge = test_state(320, 200);
        assert!(seed_frame_cursor(
            &mut edge.canvas.engine,
            Some((319, 199)),
            (0, 0),
            (320, 200)
        ));
        assert_eq!(edge.canvas.engine.cursor(), (319, 199));
        let mut outside = test_state(320, 200);
        assert!(!seed_frame_cursor(
            &mut outside.canvas.engine,
            Some((320, 199)),
            (0, 0),
            (320, 200)
        ));
        assert!(!outside.canvas.engine.cursor_valid());
        assert_eq!(outside.canvas.engine.cursor(), (0, 0));
    }

    #[test]
    fn click_without_move_uses_press_point_not_seed() {
        let mut state = test_state(320, 200);
        let hwnd = HWND::default();
        assert!(seed_frame_cursor(
            &mut state.canvas.engine,
            Some((240, 150)),
            (0, 0),
            (320, 200)
        ));
        assert_eq!(state.canvas.engine.cursor(), (240, 150));
        // 零位移单击走按下坐标;无吸附目标时不产生选区,锚点不是 (0,0)。
        assert!(!feed_event(
            &mut state,
            InputEvent::LeftDown { x: 240, y: 150 },
            hwnd
        ));
        assert!(!feed_event(
            &mut state,
            InputEvent::LeftUp { x: 240, y: 150 },
            hwnd
        ));
        assert_eq!(state.canvas.engine.cursor(), (240, 150));
        assert!(state.canvas.engine.selection().is_none());
        assert!(state.outcome.is_none());

        // seed 与按下点不同时,按下消息覆盖 seed,不用左上角。
        let mut state = test_state(320, 200);
        state.canvas.engine.seed_cursor(12, 8);
        assert!(!feed_event(
            &mut state,
            InputEvent::LeftDown { x: 80, y: 90 },
            hwnd
        ));
        assert_eq!(state.canvas.engine.cursor(), (80, 90));
        assert!(!feed_event(
            &mut state,
            InputEvent::LeftUp { x: 80, y: 90 },
            hwnd
        ));
        assert!(state.canvas.engine.selection().is_none());
    }

    #[test]
    fn virtual_keys_map_to_engine_logical_keys() {
        assert_eq!(map_virtual_key(VK_RETURN), Some(LogicalKey::Enter));
        assert_eq!(map_virtual_key(VK_ESCAPE), Some(LogicalKey::Escape));
        assert_eq!(map_virtual_key(VK_LEFT), Some(LogicalKey::ArrowLeft));
        assert_eq!(map_virtual_key(VK_UP), Some(LogicalKey::ArrowUp));
        assert_eq!(map_virtual_key(VK_RIGHT), Some(LogicalKey::ArrowRight));
        assert_eq!(map_virtual_key(VK_DOWN), Some(LogicalKey::ArrowDown));
        assert_eq!(map_virtual_key(VK_C), Some(LogicalKey::CopyColor));
        assert_eq!(map_virtual_key(VK_BACK), Some(LogicalKey::Delete));
        assert_eq!(map_virtual_key(VK_DELETE), Some(LogicalKey::Delete));
        assert_eq!(map_virtual_key(VK_SHIFT), None);
        assert_eq!(map_virtual_key(VK_CONTROL), None);
        assert_eq!(map_virtual_key(VK_Z), None);
        assert_eq!(
            map_virtual_key(VK_A),
            Some(LogicalKey::Tool(AnnotationTool::Arrow))
        );
        assert_eq!(
            map_virtual_key(VK_R),
            Some(LogicalKey::Tool(AnnotationTool::Rect))
        );
        assert_eq!(
            map_virtual_key(VK_E),
            Some(LogicalKey::Tool(AnnotationTool::Ellipse))
        );
        assert_eq!(
            map_virtual_key(VK_H),
            Some(LogicalKey::Tool(AnnotationTool::Highlighter))
        );
        assert_eq!(
            map_virtual_key(VK_M),
            Some(LogicalKey::Tool(AnnotationTool::Mosaic))
        );
        assert_eq!(
            map_virtual_key(VK_T),
            Some(LogicalKey::Tool(AnnotationTool::Text))
        );
        assert_eq!(
            map_virtual_key(VK_N),
            Some(LogicalKey::Tool(AnnotationTool::Number))
        );
        assert_eq!(
            map_virtual_key(VK_S),
            Some(LogicalKey::Tool(AnnotationTool::Spotlight))
        );
        assert_eq!(
            map_virtual_key(VK_G),
            Some(LogicalKey::Tool(AnnotationTool::Magnifier))
        );
        assert_eq!(
            map_virtual_key(VK_K),
            Some(LogicalKey::Tool(AnnotationTool::Sticker))
        );
        assert_eq!(
            map_virtual_key(VK_X),
            Some(LogicalKey::Tool(AnnotationTool::Erase))
        );
        assert_eq!(
            map_virtual_key(VK_L),
            Some(LogicalKey::Mode(ToolMode::Line))
        );
        assert_eq!(map_virtual_key(VK_P), Some(LogicalKey::Mode(ToolMode::Pen)));
        assert_eq!(
            map_virtual_key(VK_B),
            Some(LogicalKey::Mode(ToolMode::Blur))
        );
        assert_eq!(map_virtual_key(0x51), None);
    }

    /// R21 呈现诊断:客户区与冻结帧一致必须走 1:1 直拷路径(无插值)。
    #[test]
    fn blit_plan_prefers_exact_copy_when_sizes_match() {
        assert_eq!(blit_plan((1920, 1080), (1920, 1080)), BlitPlan::Exact);
        // DPI 虚拟化/分辨率不一致时才允许按比例拉伸。
        assert_eq!(blit_plan((1920, 1080), (2880, 1620)), BlitPlan::Scaled);
        assert_eq!(blit_plan((2880, 1620), (1920, 1080)), BlitPlan::Scaled);
    }

    #[test]
    fn inline_annotation_flows_to_preview_and_quiet_outcomes() {
        // Enter 确认:Preview 结果携带图元。
        let mut state = test_state_with_flags(800, 600, FeatureFlags::default());
        let hwnd = HWND::default();
        for event in [
            InputEvent::LeftDown { x: 40, y: 30 },
            InputEvent::PointerMove { x: 760, y: 560 },
            InputEvent::LeftUp { x: 760, y: 560 },
        ] {
            assert!(!feed_event(&mut state, event, hwnd));
        }
        click_engine_tool(&mut state, hwnd, AnnotationTool::Rect);
        for event in [
            InputEvent::LeftDown { x: 200, y: 300 },
            InputEvent::PointerMove { x: 400, y: 420 },
            InputEvent::LeftUp { x: 400, y: 420 },
        ] {
            assert!(!feed_event(&mut state, event, hwnd));
        }
        assert_eq!(state.canvas.engine.annotations().len(), 1);
        assert!(feed_event(&mut state, key(LogicalKey::Enter), hwnd));
        match &state.outcome {
            Some(RegionOutcome::Preview(rect, annotations)) => {
                assert_eq!(rect.width, 721);
                assert_eq!(annotations.len(), 1);
                assert!(matches!(annotations[0], Annotation::Rect { .. }));
            }
            other => panic!("expected preview outcome, got {other:?}"),
        }

        // 右键菜单「复制」:Quiet 结果同样携带图元(输出合并后再执行动作)。
        // 统一横条在选中工具后仍可见,复制/保存也可经右键菜单完成。
        let mut state = test_state_with_flags(800, 600, FeatureFlags::default());
        for event in [
            InputEvent::LeftDown { x: 40, y: 30 },
            InputEvent::PointerMove { x: 760, y: 560 },
            InputEvent::LeftUp { x: 760, y: 560 },
        ] {
            assert!(!feed_event(&mut state, event, hwnd));
        }
        click_engine_tool(&mut state, hwnd, AnnotationTool::Ellipse);
        for event in [
            InputEvent::LeftDown { x: 220, y: 320 },
            InputEvent::PointerMove { x: 420, y: 440 },
            InputEvent::LeftUp { x: 420, y: 440 },
        ] {
            assert!(!feed_event(&mut state, event, hwnd));
        }
        assert!(state.canvas.engine.scene().toolbar_visible);
        assert!(!feed_event(
            &mut state,
            InputEvent::RightDown { x: 600, y: 300 },
            hwnd
        ));
        assert!(activate_action(&mut state, hwnd, SelectionAction::Copy));
        match &state.outcome {
            Some(RegionOutcome::Quiet(rect, QuietAction::Copy, annotations)) => {
                assert_eq!(rect.width, 721);
                assert_eq!(annotations.len(), 1);
                assert!(matches!(annotations[0], Annotation::Ellipse { .. }));
            }
            other => panic!("expected quiet copy outcome, got {other:?}"),
        }
    }

    #[test]
    fn native_text_input_is_scoped_to_the_edit_and_decodes_utf16() {
        use windows::Win32::UI::WindowsAndMessaging::SendMessageW;

        let hwnd = unsafe { create_test_message_window() };
        let _window = MessageWindow(hwnd);
        let mut state = test_state_with_flags(800, 600, FeatureFlags::default());
        for event in [
            InputEvent::LeftDown { x: 40, y: 30 },
            InputEvent::LeftUp { x: 760, y: 560 },
            key(LogicalKey::Tool(AnnotationTool::Text)),
            InputEvent::LeftDown { x: 200, y: 300 },
            InputEvent::LeftUp { x: 200, y: 300 },
        ] {
            assert!(!feed_event(&mut state, event, HWND::default()));
        }
        STATE.with(|slot| *slot.borrow_mut() = Some(state));
        unsafe {
            sync_text_input(hwnd);
            assert!(STATE.with(|slot| slot.borrow().as_ref().unwrap().ime_enabled));
            for unit in "汉𠮷".encode_utf16() {
                SendMessageW(hwnd, WM_CHAR, Some(WPARAM(unit as usize)), None);
            }
            SendMessageW(hwnd, WM_KEYDOWN, Some(WPARAM(VK_RETURN as usize)), None);
            SendMessageW(hwnd, WM_CHAR, Some(WPARAM('字' as usize)), None);
        }
        let state = STATE.with(|slot| slot.borrow_mut().take().unwrap());
        assert!(!state.ime_enabled);
        assert!(state.outcome.is_none());
        assert!(matches!(
            state.canvas.engine.annotations(),
            [Annotation::Text { text, .. }] if text == "汉𠮷"
        ));
    }

    #[test]
    fn inline_text_tool_commits_from_shell_text_events() {
        let mut state = test_state_with_flags(800, 600, FeatureFlags::default());
        let hwnd = HWND::default();
        for event in [
            InputEvent::LeftDown { x: 40, y: 30 },
            InputEvent::PointerMove { x: 760, y: 560 },
            InputEvent::LeftUp { x: 760, y: 560 },
        ] {
            assert!(!feed_event(&mut state, event, hwnd));
        }
        click_engine_tool(&mut state, hwnd, AnnotationTool::Text);
        assert!(!feed_event(
            &mut state,
            InputEvent::LeftDown { x: 200, y: 300 },
            hwnd
        ));
        assert!(!feed_event(
            &mut state,
            InputEvent::LeftUp { x: 200, y: 300 },
            hwnd
        ));
        assert!(state.canvas.engine.text_edit().is_some());
        // IME 组合串 + 提交结果(壳按 WM_IME_* 转发)。
        assert!(!feed_event(
            &mut state,
            InputEvent::Composition("zhong".into()),
            hwnd
        ));
        assert!(!feed_event(&mut state, InputEvent::Text("中".into()), hwnd));
        // 第一次 Enter 提交文本(不结束会话),第二次 Enter 确认选区。
        assert!(!feed_event(&mut state, key(LogicalKey::Enter), hwnd));
        assert!(state.canvas.engine.text_edit().is_none());
        assert!(feed_event(&mut state, key(LogicalKey::Enter), hwnd));
        match &state.outcome {
            Some(RegionOutcome::Preview(_, annotations)) => match &annotations[0] {
                Annotation::Text { text, .. } => assert_eq!(text, "中"),
                other => panic!("expected text, got {other:?}"),
            },
            other => panic!("expected preview outcome, got {other:?}"),
        }
    }

    /// 点击统一横条主行上指定动作的按钮中心(引擎内部消费该动作)。
    fn click_engine_action(state: &mut ShellState, hwnd: HWND, action: SelectionAction) {
        let toolbar = state.canvas.engine.unified_toolbar().expect("toolbar");
        let (_, rect) = toolbar
            .buttons
            .into_iter()
            .find(|(candidate, _)| *candidate == action)
            .expect("button present");
        let (cx, cy) = rect.center();
        assert!(!feed_event(
            state,
            InputEvent::LeftDown { x: cx, y: cy },
            hwnd
        ));
        assert!(!feed_event(
            state,
            InputEvent::LeftUp { x: cx, y: cy },
            hwnd
        ));
    }

    /// 展开「更多」面板。
    fn open_engine_more(state: &mut ShellState, hwnd: HWND) {
        if state.canvas.engine.more_open() {
            return;
        }
        click_engine_action(state, hwnd, SelectionAction::More);
        assert!(state.canvas.engine.more_open(), "「更多」应展开");
    }

    /// 点击统一横条/「更多」面板上指定工具的按钮中心(引擎内部消费该动作)。
    fn click_engine_tool(state: &mut ShellState, hwnd: HWND, tool: AnnotationTool) {
        let target = SelectionAction::Tool(tool);
        let on_bar = state
            .canvas
            .engine
            .unified_toolbar()
            .map(|toolbar| {
                toolbar
                    .buttons
                    .iter()
                    .any(|(candidate, _)| *candidate == target)
            })
            .unwrap_or(false);
        if on_bar {
            click_engine_action(state, hwnd, target);
        } else {
            open_engine_more(state, hwnd);
            let (_, items) = state.canvas.engine.more_panel().expect("more panel");
            let (_, rect) = items
                .into_iter()
                .find(|(candidate, _)| *candidate == target)
                .expect("more item present");
            let (cx, cy) = rect.center();
            assert!(!feed_event(
                state,
                InputEvent::LeftDown { x: cx, y: cy },
                hwnd
            ));
            assert!(!feed_event(
                state,
                InputEvent::LeftUp { x: cx, y: cy },
                hwnd
            ));
        }
        assert_eq!(state.canvas.engine.tool(), Some(tool));
    }

    #[test]
    fn unified_toolbar_stays_visible_and_more_toggles_panel() {
        let mut state = test_state_with_flags(800, 600, FeatureFlags::default());
        let hwnd = HWND::default();
        for event in [
            InputEvent::LeftDown { x: 40, y: 30 },
            InputEvent::PointerMove { x: 760, y: 480 },
            InputEvent::LeftUp { x: 760, y: 480 },
        ] {
            assert!(!feed_event(&mut state, event, hwnd));
        }
        // 有效选区固定后单条横条可见。
        assert!(state.canvas.engine.scene().toolbar_visible);
        assert!(state.canvas.engine.unified_toolbar().is_some());
        // 选中工具后横条仍可见(单一 chrome,无双条切换)。
        click_engine_tool(&mut state, hwnd, AnnotationTool::Rect);
        assert!(state.canvas.engine.scene().toolbar_visible);
        assert!(state.outcome.is_none(), "选工具不得产出会话层动作");
        // 「更多」展开/收起动作面板。
        assert!(!state.canvas.engine.more_open());
        click_engine_action(&mut state, hwnd, SelectionAction::More);
        assert!(state.canvas.engine.more_open());
        assert!(state.canvas.engine.more_panel().is_some());
        click_engine_action(&mut state, hwnd, SelectionAction::More);
        assert!(!state.canvas.engine.more_open());
        // Esc 分层:先取消工具选中,再取消会话。
        assert!(!feed_event(&mut state, key(LogicalKey::Escape), hwnd));
        assert_eq!(state.canvas.engine.tool(), None);
        assert!(feed_event(&mut state, key(LogicalKey::Escape), hwnd));
        assert_eq!(state.outcome, Some(RegionOutcome::Cancelled));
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
        assert_eq!(quiet_action_for(SelectionAction::More), None);
    }

    #[test]
    fn menu_ocr_requests_workspace_overlay_outcome() {
        let mut state = test_state(320, 200);
        let hwnd = HWND::default();
        for event in [
            InputEvent::LeftDown { x: 40, y: 30 },
            InputEvent::PointerMove { x: 200, y: 120 },
            InputEvent::LeftUp { x: 200, y: 120 },
            InputEvent::RightDown { x: 150, y: 100 },
        ] {
            assert!(!feed_event(&mut state, event, hwnd));
        }
        assert!(activate_action(&mut state, hwnd, SelectionAction::Ocr));
        // 取字与「标注」一样提交区域,但会话层据此置 pending_ocr 自动进入取字。
        assert_eq!(
            state.outcome,
            Some(RegionOutcome::Ocr(
                PhysicalRect {
                    x: 40,
                    y: 30,
                    width: 161,
                    height: 91
                },
                Vec::new()
            ))
        );
    }

    #[test]
    fn menu_qr_requests_workspace_overlay_outcome() {
        let mut state = test_state(320, 200);
        let hwnd = HWND::default();
        for event in [
            InputEvent::LeftDown { x: 40, y: 30 },
            InputEvent::PointerMove { x: 200, y: 120 },
            InputEvent::LeftUp { x: 200, y: 120 },
            InputEvent::RightDown { x: 150, y: 100 },
        ] {
            assert!(!feed_event(&mut state, event, hwnd));
        }
        assert!(activate_action(&mut state, hwnd, SelectionAction::Qr));
        // 二维码动作提交当前区域,由会话层置 pending_qr 打开识别面板。
        assert_eq!(
            state.outcome,
            Some(RegionOutcome::Qr(
                PhysicalRect {
                    x: 40,
                    y: 30,
                    width: 161,
                    height: 91
                },
                Vec::new()
            ))
        );
    }

    #[test]
    fn menu_recording_starts_the_recording_outcome() {
        let flags = FeatureFlags {
            inline_annotation: false,
            recording: true,
            ..FeatureFlags::default()
        };
        let mut state = test_state_with_flags(320, 200, flags);
        let hwnd = HWND::default();
        for event in [
            InputEvent::LeftDown { x: 40, y: 30 },
            InputEvent::PointerMove { x: 200, y: 120 },
            InputEvent::LeftUp { x: 200, y: 120 },
            InputEvent::RightDown { x: 150, y: 100 },
        ] {
            assert!(!feed_event(&mut state, event, hwnd));
        }
        assert!(activate_action(
            &mut state,
            hwnd,
            SelectionAction::Recording
        ));
        // 录屏动作把当前选区交给会话层启动录制会话。
        assert_eq!(
            state.outcome,
            Some(RegionOutcome::Recording(
                PhysicalRect {
                    x: 40,
                    y: 30,
                    width: 161,
                    height: 91
                },
                Vec::new()
            ))
        );
    }

    #[test]
    fn oversized_recording_confirm_keeps_the_shell_open() {
        thread_local! {
            static NOTICES: std::cell::RefCell<Vec<String>> =
                const { std::cell::RefCell::new(Vec::new()) };
        }
        fn record_notice(message: &str) {
            NOTICES.with(|slot| slot.borrow_mut().push(message.to_string()));
        }
        NOTICES.with(|slot| slot.borrow_mut().clear());
        let flags = FeatureFlags {
            inline_annotation: false,
            recording: true,
            recording_entry: true,
            record_format: Some(crate::record::RecordFormat::Mp4),
            ..FeatureFlags::default()
        };
        let mut state = test_state_with_flags(4000, 80, flags);
        state.hooks.notify = record_notice;
        let hwnd = HWND::default();
        for event in [
            InputEvent::LeftDown { x: 0, y: 10 },
            InputEvent::PointerMove { x: 3999, y: 70 },
            InputEvent::LeftUp { x: 3999, y: 70 },
        ] {
            assert!(!feed_event(&mut state, event, hwnd));
        }
        assert!(
            !feed_event(
                &mut state,
                InputEvent::Key {
                    key: LogicalKey::Enter,
                    shift: false,
                },
                hwnd
            ),
            "放不下的区域不能结束壳"
        );
        assert!(state.outcome.is_none());
        let stayed = state.canvas.engine.selection().expect("留在调整后的选区");
        assert_eq!(stayed.width % 2, 0);
        assert_eq!(stayed.height % 2, 0);
        assert!(stayed.width > 3840);
        let notices = NOTICES.with(|slot| slot.borrow().clone());
        assert_eq!(notices.len(), 1);
        assert!(!notices[0].is_empty());
    }

    #[test]
    fn swizzle_swaps_rgb_channels_only() {
        let src = [1, 2, 3, 4, 5, 6, 7, 8];
        let mut dst = vec![0u8; 8];
        swizzle_rgba_to_bgra(&src, &mut dst);
        assert_eq!(dst, vec![3, 2, 1, 255, 7, 6, 5, 255]);
        // 长度不齐时,剩余尾部不参与交换。
        let src = [1, 2, 3, 4, 9];
        let mut dst = vec![0u8; 5];
        swizzle_rgba_to_bgra(&src, &mut dst);
        assert_eq!(dst, vec![3, 2, 1, 255, 0]);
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
    #[ignore = "需要 Windows 交互桌面,会短暂显示选区窗口"]
    fn native_first_paint_displays_frame_and_escape_cancels() {
        use windows::Win32::Graphics::Gdi::GetPixel;

        STATE.with(|slot| *slot.borrow_mut() = Some(test_state(320, 200)));
        unsafe {
            let hwnd = create_overlay_window(0, 0, 320, 200, 1.0).unwrap();
            // 建窗中的 UpdateWindow 已触发首帧,尚未派发任何鼠标消息。
            let dc = GetDC(Some(hwnd));
            let pixel = GetPixel(dc, 300, 180);
            let _ = ReleaseDC(Some(hwnd), dc);
            wnd_proc(hwnd, WM_KEYDOWN, WPARAM(VK_ESCAPE as usize), LPARAM(0));
            let _ = DestroyWindow(hwnd);
            drain_thread_quit();
            let state = STATE.with(|slot| slot.borrow_mut().take().unwrap());
            assert_eq!(pixel.0, 0x001f1f1f, "首帧应显示冻结背景而非黑屏");
            assert_eq!(state.outcome, Some(RegionOutcome::Cancelled));
        }
    }

    #[test]
    fn first_paint_composes_frozen_frame_without_input() {
        let state = test_state(320, 200);
        STATE.with(|slot| *slot.borrow_mut() = Some(state));
        unsafe {
            wnd_proc(HWND::default(), WM_PAINT, WPARAM(0), LPARAM(0));
        }
        let state = STATE.with(|slot| slot.borrow_mut().take().unwrap());
        assert!(
            state.canvas.last_scene.is_some(),
            "首帧必须在鼠标输入前合成"
        );
        assert!(!state.canvas.engine.cursor_valid());
        assert!(!state.canvas.engine.scene().cursor_valid);
        // 远离左上角放大镜的冻结帧背景:60 * 52% = 31,且 alpha 不透明。
        let pixel = ((180 * 320 + 300) * 4) as usize;
        assert_eq!(
            &state.canvas.present_buf[pixel..pixel + 4],
            &[31, 31, 31, 255]
        );
        // (0,0) 放大镜面板中心也必须仍是压暗背景,不能画出 chrome。
        let panel = composer::magnifier_rect((0, 0), (320, 200), 1.0);
        let (cx, cy) = panel.center();
        let origin = ((cy * 320 + cx) * 4) as usize;
        assert_eq!(
            &state.canvas.present_buf[origin..origin + 4],
            &[31, 31, 31, 255]
        );
    }

    #[test]
    fn first_paint_draws_magnifier_at_seed_not_origin() {
        let mut state = test_state(800, 600);
        assert!(seed_frame_cursor(
            &mut state.canvas.engine,
            Some((700, 500)),
            (0, 0),
            (800, 600)
        ));
        STATE.with(|slot| *slot.borrow_mut() = Some(state));
        unsafe {
            wnd_proc(HWND::default(), WM_PAINT, WPARAM(0), LPARAM(0));
        }
        let state = STATE.with(|slot| slot.borrow_mut().take().unwrap());
        assert!(state.canvas.engine.cursor_valid());
        assert_eq!(state.canvas.engine.cursor(), (700, 500));
        assert_eq!(state.canvas.engine.scene().cursor, (700, 500));
        let origin = composer::magnifier_rect((0, 0), (800, 600), 1.0);
        let (ox, oy) = origin.center();
        let origin_px = ((oy * 800 + ox) * 4) as usize;
        assert_eq!(
            &state.canvas.present_buf[origin_px..origin_px + 4],
            &[31, 31, 31, 255],
            "左上角不得再画放大镜"
        );
        let seeded = composer::magnifier_rect((700, 500), (800, 600), 1.0);
        let (sx, sy) = seeded.center();
        let seeded_px = ((sy * 800 + sx) * 4) as usize;
        assert_ne!(
            &state.canvas.present_buf[seeded_px..seeded_px + 4],
            &[31, 31, 31, 255],
            "首帧放大镜应落在 seed 位置"
        );
    }

    #[test]
    fn repaint_preserves_composed_frame_without_input() {
        let mut state = test_state(320, 200);
        compose_canvas(&mut state.canvas).unwrap();
        // 缓存标记:后续 WM_PAINT 应原样呈现,不能重复合成。
        state.canvas.present_buf[0..4].copy_from_slice(&[1, 2, 3, 255]);
        let expected = state.canvas.present_buf.clone();
        STATE.with(|slot| *slot.borrow_mut() = Some(state));
        unsafe {
            wnd_proc(HWND::default(), WM_PAINT, WPARAM(0), LPARAM(0));
        }
        let state = STATE.with(|slot| slot.borrow_mut().take().unwrap());
        assert_eq!(state.canvas.present_buf, expected);
    }

    #[test]
    fn compose_skips_on_mismatched_buffer_lengths() {
        let frame = accept_buffer(RawBuffer::ready(4, 4, vec![9u8; 64])).unwrap();
        let composer = Composer::new(&frame).unwrap();
        let mut canvas = Canvas {
            engine: SelectionEngine::new(4, 4, FeatureFlags::default()),
            composer,
            scratch: vec![0; 64],
            present_buf: vec![0; 8], // 故意错误长度:防御路径返回 None 且不 panic。
            width: 4,
            height: 4,
            last_scene: None,
        };
        assert!(compose_canvas(&mut canvas).is_none());
    }

    /// ADR-007 预算护栏:4K 冻结帧下选区+操作条+放大镜场景的单次
    /// compose+swizzle(以及可选的真实窗口 blit)耗时基线。
    /// 手动运行:`cargo test --release shell::windows -- --ignored --nocapture`
    /// (会创建真实窗口,日常套件与 CI 不执行)。
    #[test]
    #[ignore = "需要真实窗口,手动 --release --nocapture 运行"]
    fn four_k_compose_present_budget() {
        let (w, h) = (3840u32, 2160u32);
        let bytes = vec![80u8; (w * h * 4) as usize];
        let frame = accept_buffer(RawBuffer::ready(w, h, bytes)).unwrap();
        let mut canvas = Canvas {
            engine: SelectionEngine::new(w, h, FeatureFlags::default()),
            composer: Composer::new(&frame).unwrap(),
            scratch: vec![0u8; frame.rgba.len()],
            present_buf: vec![0u8; frame.rgba.len()],
            width: w as i32,
            height: h as i32,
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
        canvas
            .engine
            .handle_event(InputEvent::PointerMove { x: 2610, y: 1810 });
        let scene = canvas.engine.scene();
        assert!(scene.selection.is_some() && scene.toolbar_visible);
        // 预热一次再取平均/最大,降低首次分配噪声。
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
            "4K compose+swizzle: rounds={rounds}, avg={:?}, worst={:?}",
            total / rounds,
            worst
        );
        // 可选的真实窗口 blit:创建失败(无交互桌面)时跳过并说明。
        unsafe {
            match create_overlay_window(0, 0, w as i32, h as i32, 1.0) {
                Ok(hwnd) => {
                    let mut worst = Duration::ZERO;
                    let mut total = Duration::ZERO;
                    for _ in 0..30 {
                        let started = Instant::now();
                        assert!(compose_canvas(&mut canvas).is_some());
                        blit(hwnd, canvas.width, canvas.height, &canvas.present_buf);
                        let elapsed = started.elapsed();
                        worst = worst.max(elapsed);
                        total += elapsed;
                    }
                    eprintln!(
                        "4K full present (compose+swizzle+blit): rounds=30, avg={:?}, worst={:?}",
                        total / 30,
                        worst
                    );
                    let _ = DestroyWindow(hwnd);
                    PostQuitMessage(0);
                    let mut msg = MSG::default();
                    loop {
                        let result = GetMessageW(&mut msg, None, 0, 0);
                        if result.0 <= 0 {
                            break;
                        }
                        let _ = TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                }
                Err(_) => eprintln!("window unavailable; blit not measured"),
            }
        }
    }

    fn enable_snap(state: &mut ShellState, provider: &'static dyn snap::SnapProvider) {
        let context = snap::SnapContext::new((0, 0), (0, 0), state.scale);
        let (width, height) = state.canvas.engine.size();
        let flags = state.canvas.engine.flags();
        state.canvas.engine = SelectionEngine::new(width, height, flags)
            .with_scale(state.scale)
            .with_annotation_options(AnnotationOptions {
                text_input: true,
                ..AnnotationOptions::default()
            })
            .with_snap(provider, context);
        state.snap = Some(SnapSession::start(provider, context, (width, height)));
    }

    #[derive(Debug)]
    struct HitGate {
        threads: Mutex<Vec<ThreadId>>,
        entered: Condvar,
        ready: Mutex<bool>,
        ready_cv: Condvar,
    }

    impl HitGate {
        fn new() -> Self {
            Self {
                threads: Mutex::new(Vec::new()),
                entered: Condvar::new(),
                ready: Mutex::new(false),
                ready_cv: Condvar::new(),
            }
        }

        fn enter(&self, thread: ThreadId) {
            self.threads
                .lock()
                .unwrap_or_else(|err| err.into_inner())
                .push(thread);
            self.entered.notify_all();
        }

        fn wait_hits(&self, count: usize) {
            let mut threads = self.threads.lock().unwrap_or_else(|err| err.into_inner());
            let started = Instant::now();
            while threads.len() < count {
                let remaining = Duration::from_secs(2)
                    .checked_sub(started.elapsed())
                    .expect("timed out waiting for snap hit");
                let (guard, status) = self
                    .entered
                    .wait_timeout(threads, remaining)
                    .unwrap_or_else(|err| err.into_inner());
                threads = guard;
                if status.timed_out() {
                    panic!(
                        "timed out waiting for {count} snap hits, saw {}",
                        threads.len()
                    );
                }
            }
        }

        fn wait(&self) {
            let mut ready = self.ready.lock().unwrap_or_else(|err| err.into_inner());
            while !*ready {
                ready = self
                    .ready_cv
                    .wait(ready)
                    .unwrap_or_else(|err| err.into_inner());
            }
        }

        fn release(&self) {
            *self.ready.lock().unwrap_or_else(|err| err.into_inner()) = true;
            self.ready_cv.notify_all();
        }

        fn threads(&self) -> Vec<ThreadId> {
            self.threads
                .lock()
                .unwrap_or_else(|err| err.into_inner())
                .clone()
        }
    }

    struct ReleaseOnDrop(&'static HitGate);

    impl Drop for ReleaseOnDrop {
        fn drop(&mut self) {
            self.0.release();
        }
    }

    #[derive(Debug)]
    struct HungSnap {
        gate: &'static HitGate,
        rect: snap::SnapRect,
    }

    impl snap::SnapProvider for HungSnap {
        fn capability(&self) -> snap::SnapCapability {
            snap::SnapCapability::Full
        }

        fn hit(&self, _context: snap::SnapContext, _x: i32, _y: i32) -> snap::SnapStack {
            self.gate.enter(std::thread::current().id());
            self.gate.wait();
            snap::SnapStack::new(vec![snap::SnapHit {
                kind: snap::SnapKind::Control,
                rect: self.rect,
                label: Some("ok-button".into()),
            }])
        }
    }

    #[derive(Debug)]
    struct CursorSnap;

    impl snap::SnapProvider for CursorSnap {
        fn capability(&self) -> snap::SnapCapability {
            snap::SnapCapability::Full
        }

        fn hit(&self, _context: snap::SnapContext, x: i32, y: i32) -> snap::SnapStack {
            snap::SnapStack::new(vec![snap::SnapHit {
                kind: snap::SnapKind::Control,
                rect: snap::SnapRect::new(x, y, 12, 12),
                label: Some("field".into()),
            }])
        }
    }

    fn control_rect(x: u32, y: u32) -> PhysicalRect {
        PhysicalRect {
            x,
            y,
            width: 12,
            height: 12,
        }
    }

    fn wait_for_highlight(state: &mut ShellState, hwnd: HWND, expected: PhysicalRect) {
        let started = Instant::now();
        while state.canvas.engine.snap_highlight() != Some(expected) {
            apply_snap_wake(state, hwnd);
            if started.elapsed() > Duration::from_secs(2) {
                panic!(
                    "snap highlight {:?}, want {expected:?}",
                    state.canvas.engine.snap_highlight()
                );
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn pointer_move_does_not_wait_and_escape_drag_still_work_while_hit_is_hung() {
        let gate: &'static HitGate = Box::leak(Box::new(HitGate::new()));
        let _release = ReleaseOnDrop(gate);
        let provider: &'static HungSnap = Box::leak(Box::new(HungSnap {
            gate,
            rect: snap::SnapRect::new(20, 16, 40, 30),
        }));
        let mut state = test_state(320, 200);
        enable_snap(&mut state, provider);
        let hwnd = HWND::default();
        let started = Instant::now();
        assert!(!feed_event(
            &mut state,
            InputEvent::PointerMove { x: 48, y: 36 },
            hwnd
        ));
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "pointer move waited on snap: {:?}",
            started.elapsed()
        );
        gate.wait_hits(1);
        assert_ne!(gate.threads()[0], std::thread::current().id());
        assert!(state.canvas.engine.snap_highlight().is_none());
        let started = Instant::now();
        apply_snap_wake(&mut state, hwnd);
        assert!(started.elapsed() < Duration::from_millis(200));
        assert!(state.canvas.engine.snap_highlight().is_none());

        let started = Instant::now();
        assert!(!feed_event(
            &mut state,
            InputEvent::LeftDown { x: 40, y: 30 },
            hwnd
        ));
        assert!(!feed_event(
            &mut state,
            InputEvent::PointerMove { x: 120, y: 90 },
            hwnd
        ));
        assert!(!feed_event(
            &mut state,
            InputEvent::LeftUp { x: 120, y: 90 },
            hwnd
        ));
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "free drag waited on snap: {:?}",
            started.elapsed()
        );
        assert_eq!(
            state.canvas.engine.selection(),
            Some(PhysicalRect {
                x: 40,
                y: 30,
                width: 81,
                height: 61,
            })
        );
        let started = Instant::now();
        assert!(feed_event(&mut state, key(LogicalKey::Escape), hwnd));
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "escape waited on snap: {:?}",
            started.elapsed()
        );
        assert_eq!(state.outcome, Some(RegionOutcome::Cancelled));
    }

    #[test]
    fn snap_wake_applies_highlight_and_click_adopts_it() {
        let provider: &'static CursorSnap = Box::leak(Box::new(CursorSnap));
        let mut state = test_state(320, 200);
        enable_snap(&mut state, provider);
        let hwnd = HWND::default();
        assert!(!feed_event(
            &mut state,
            InputEvent::PointerMove { x: 50, y: 40 },
            hwnd
        ));
        assert!(state.canvas.engine.snap_highlight().is_none());
        let expected = control_rect(50, 40);
        wait_for_highlight(&mut state, hwnd, expected);
        assert_eq!(
            state
                .canvas
                .last_scene
                .as_ref()
                .map(|scene| scene.snap_highlight),
            Some(Some(expected))
        );
        assert!(!feed_event(
            &mut state,
            InputEvent::LeftDown { x: 50, y: 40 },
            hwnd
        ));
        assert!(!feed_event(
            &mut state,
            InputEvent::LeftUp { x: 50, y: 40 },
            hwnd
        ));
        assert_eq!(state.canvas.engine.selection(), Some(expected));
        assert!(state.outcome.is_none());
    }

    #[test]
    fn later_cursor_replaces_an_older_snap_highlight() {
        let provider: &'static CursorSnap = Box::leak(Box::new(CursorSnap));
        let mut state = test_state(320, 200);
        enable_snap(&mut state, provider);
        let hwnd = HWND::default();
        assert!(!feed_event(
            &mut state,
            InputEvent::PointerMove { x: 30, y: 24 },
            hwnd
        ));
        assert!(!feed_event(
            &mut state,
            InputEvent::PointerMove { x: 80, y: 70 },
            hwnd
        ));
        let expected = control_rect(80, 70);
        wait_for_highlight(&mut state, hwnd, expected);
        std::thread::sleep(Duration::from_millis(30));
        apply_snap_wake(&mut state, hwnd);
        assert_eq!(state.canvas.engine.snap_highlight(), Some(expected));
    }

    #[test]
    fn seeded_snap_request_is_queued_only_after_bind() {
        let src = include_str!("windows.rs");
        let start = src.find("fn run_shell(").expect("run_shell");
        let end = src
            .find("fn publish_notice(")
            .expect("end of run_shell");
        let body = &src[start..end];
        let seed = body.find("seed_frame_cursor(").expect("seed");
        let window = body.find("create_overlay_window(").expect("window");
        let bind = body.find("snap.bind(hwnd)").expect("bind");
        let submit = body.find("submit_seeded_snap(").expect("submit");
        assert!(
            seed < window && window < bind && bind < submit,
            "valid seed is queued only after the worker can post WM_SNAP_RESULT"
        );
    }

    #[test]
    fn seeded_cursor_submits_snap_after_bind_without_waiting() {
        let gate: &'static HitGate = Box::leak(Box::new(HitGate::new()));
        let _release = ReleaseOnDrop(gate);
        let provider: &'static HungSnap = Box::leak(Box::new(HungSnap {
            gate,
            rect: snap::SnapRect::new(20, 16, 40, 30),
        }));
        let mut state = test_state(320, 200);
        enable_snap(&mut state, provider);

        assert!(!seed_frame_cursor(
            &mut state.canvas.engine,
            None,
            (0, 0),
            (320, 200)
        ));
        assert!(!seed_frame_cursor(
            &mut state.canvas.engine,
            Some((-4, 8)),
            (0, 0),
            (320, 200)
        ));
        let started = Instant::now();
        submit_seeded_snap(&mut state);
        assert!(started.elapsed() < Duration::from_millis(200));
        assert!(!state.canvas.engine.cursor_valid());
        assert!(state.canvas.engine.take_snap_request().is_none());
        assert!(gate.threads().is_empty());

        assert!(seed_frame_cursor(
            &mut state.canvas.engine,
            Some((40, 30)),
            (0, 0),
            (320, 200)
        ));
        assert!(state.canvas.engine.cursor_valid());
        assert_eq!(state.canvas.engine.cursor(), (40, 30));
        // 种子只写放大镜坐标,请求要等壳在 bind 之后入队。
        assert!(state.canvas.engine.take_snap_request().is_none());

        state.snap.as_ref().unwrap().bind(HWND::default());
        let started = Instant::now();
        submit_seeded_snap(&mut state);
        present(false, HWND::default(), &mut state.canvas);
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "first frame waited on snap: {:?}",
            started.elapsed()
        );
        assert!(state.canvas.engine.snap_highlight().is_none());
        assert_eq!(
            state
                .canvas
                .last_scene
                .as_ref()
                .map(|scene| scene.snap_highlight),
            Some(None)
        );
        assert!(state.canvas.engine.take_snap_request().is_none());
        gate.wait_hits(1);
        assert_ne!(gate.threads()[0], std::thread::current().id());

        let started = Instant::now();
        apply_snap_wake(&mut state, HWND::default());
        assert!(started.elapsed() < Duration::from_millis(200));
        assert!(state.canvas.engine.snap_highlight().is_none());

        gate.release();
        let expected = PhysicalRect {
            x: 20,
            y: 16,
            width: 40,
            height: 30,
        };
        wait_for_highlight(&mut state, HWND::default(), expected);
        assert_eq!(state.canvas.engine.cursor(), (40, 30));
    }

    #[test]
    fn seeded_highlight_is_adopted_without_another_move() {
        let provider: &'static CursorSnap = Box::leak(Box::new(CursorSnap));
        let mut state = test_state(320, 200);
        enable_snap(&mut state, provider);
        assert!(seed_frame_cursor(
            &mut state.canvas.engine,
            Some((50, 40)),
            (0, 0),
            (320, 200)
        ));
        state.snap.as_ref().unwrap().bind(HWND::default());
        submit_seeded_snap(&mut state);
        assert!(state.canvas.engine.snap_highlight().is_none());
        let expected = control_rect(50, 40);
        wait_for_highlight(&mut state, HWND::default(), expected);
        assert!(!feed_event(
            &mut state,
            InputEvent::LeftDown { x: 50, y: 40 },
            HWND::default()
        ));
        assert!(!feed_event(
            &mut state,
            InputEvent::LeftUp { x: 50, y: 40 },
            HWND::default()
        ));
        assert_eq!(state.canvas.engine.selection(), Some(expected));
        assert!(state.outcome.is_none());
    }

    struct MessageWindow(HWND);

    impl Drop for MessageWindow {
        fn drop(&mut self) {
            STATE.with(|slot| {
                slot.borrow_mut().take();
            });
            unsafe {
                let _ = DestroyWindow(self.0);
                drain_thread_quit();
            }
        }
    }

    unsafe fn create_test_message_window() -> HWND {
        let instance = GetModuleHandleW(None).unwrap();
        let serial = CLASS_SERIAL.fetch_add(1, Ordering::Relaxed);
        let class_name: Vec<u16> = format!("CropmarkSnapWake{serial}\0")
            .encode_utf16()
            .collect();
        let class = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wnd_proc),
            hInstance: instance.into(),
            lpszClassName: PCWSTR(class_name.as_ptr()),
            ..Default::default()
        };
        assert_ne!(RegisterClassExW(&class), 0, "register snap wake window");
        CreateWindowExW(
            Default::default(),
            PCWSTR(class_name.as_ptr()),
            PCWSTR::null(),
            Default::default(),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            Some(instance.into()),
            None,
        )
        .expect("create snap wake window")
    }

    #[test]
    fn posted_snap_result_message_presents_the_highlight() {
        let gate: &'static HitGate = Box::leak(Box::new(HitGate::new()));
        let _release = ReleaseOnDrop(gate);
        let provider: &'static HungSnap = Box::leak(Box::new(HungSnap {
            gate,
            rect: snap::SnapRect::new(20, 16, 40, 30),
        }));
        let mut state = test_state(320, 200);
        enable_snap(&mut state, provider);
        let hwnd = unsafe { create_test_message_window() };
        let _window = MessageWindow(hwnd);
        state.snap.as_ref().unwrap().bind(hwnd);
        let started = Instant::now();
        assert!(!feed_event(
            &mut state,
            InputEvent::PointerMove { x: 48, y: 36 },
            HWND::default()
        ));
        assert!(started.elapsed() < Duration::from_secs(1));
        gate.wait_hits(1);
        assert!(state.canvas.engine.snap_highlight().is_none());
        STATE.with(|slot| *slot.borrow_mut() = Some(state));
        let started = Instant::now();
        unsafe {
            wnd_proc(hwnd, WM_SNAP_RESULT, WPARAM(0), LPARAM(0));
        }
        assert!(started.elapsed() < Duration::from_millis(200));
        assert!(STATE.with(|slot| {
            slot.borrow()
                .as_ref()
                .and_then(|state| state.canvas.engine.snap_highlight())
                .is_none()
        }));
        gate.release();
        assert!(STATE.with(|slot| {
            slot.borrow()
                .as_ref()
                .and_then(|state| state.canvas.engine.snap_highlight())
                .is_none()
        }));
        let deadline = Instant::now() + Duration::from_secs(2);
        let applied = unsafe {
            loop {
                let ready = STATE.with(|slot| {
                    slot.borrow()
                        .as_ref()
                        .and_then(|state| state.canvas.engine.snap_highlight())
                        .is_some()
                });
                if ready || Instant::now() >= deadline {
                    break ready;
                }
                let mut msg = MSG::default();
                if PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                } else {
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
        };
        assert!(applied, "WM_SNAP_RESULT did not apply the snap highlight");
        let state = STATE.with(|slot| slot.borrow_mut().take().unwrap());
        let expected = PhysicalRect {
            x: 20,
            y: 16,
            width: 40,
            height: 30,
        };
        assert_eq!(state.canvas.engine.snap_highlight(), Some(expected));
        assert_eq!(
            state
                .canvas
                .last_scene
                .as_ref()
                .map(|scene| scene.snap_highlight),
            Some(Some(expected))
        );
    }

    #[test]
    fn window_shortcuts_and_ctrl_combos_map_consistently() {
        assert_eq!(map_virtual_key(VK_TAB), Some(LogicalKey::Tab));
        assert_eq!(map_virtual_key(VK_SPACE), Some(LogicalKey::Space));
        assert_eq!(map_ctrl_shortcut(VK_K, false), Some(LogicalKey::WindowPicker));
        assert_eq!(map_ctrl_shortcut(VK_C, false), Some(LogicalKey::CopyAction));
        assert_eq!(map_ctrl_shortcut(VK_S, false), Some(LogicalKey::SaveAction));
        assert_eq!(map_ctrl_shortcut(VK_Z, false), Some(LogicalKey::Undo));
        assert_eq!(map_ctrl_shortcut(VK_Z, true), Some(LogicalKey::Redo));
        assert_eq!(map_ctrl_shortcut(VK_Y, false), Some(LogicalKey::Redo));
        assert_eq!(map_ctrl_shortcut(VK_A, false), None);
    }

    #[test]
    fn window_hooks_shadow_lazy_load_picker_ime_and_request_work_end_to_end() {
        use std::sync::atomic::AtomicBool;
        use crate::capture::selection::{WindowExit, WorkspaceMode, WorkspaceWindow};

        static LOAD_COUNT: AtomicU32 = AtomicU32::new(0);
        static LAST_SHADOW: AtomicBool = AtomicBool::new(true);

        fn mock_load_windows() -> Vec<WorkspaceWindow> {
            LOAD_COUNT.fetch_add(1, Ordering::SeqCst);
            vec![WorkspaceWindow {
                id: "hwnd:42".into(),
                app_name: "Code".into(),
                title: "main.rs".into(),
                monitor_id: "m1".into(),
                monitor_label: "Display 1".into(),
                raw_width: 200,
                raw_height: 120,
                rect: Some(PhysicalRect {
                    x: 40,
                    y: 30,
                    width: 200,
                    height: 120,
                }),
            }]
        }
        fn mock_set_shadow(enabled: bool) {
            LAST_SHADOW.store(enabled, Ordering::SeqCst);
        }

        LOAD_COUNT.store(0, Ordering::SeqCst);
        LAST_SHADOW.store(true, Ordering::SeqCst);

        let mut state = test_state(640, 480);
        state.hooks.load_windows = mock_load_windows;
        state.hooks.set_window_shadow = mock_set_shadow;
        let hwnd = HWND::default();

        // 区域空闲态按 Space 切入窗口模式并触发懒加载。
        assert!(!feed_event(&mut state, key(LogicalKey::Space), hwnd));
        assert_eq!(state.canvas.engine.workspace_mode(), WorkspaceMode::Window);
        assert_eq!(LOAD_COUNT.load(Ordering::SeqCst), 1);
        assert_eq!(state.canvas.engine.workspace_windows().len(), 1);

        // 窗口模式下 S 键切换阴影并实时回调持久化 hook。
        assert!(!feed_event(
            &mut state,
            key(LogicalKey::Tool(AnnotationTool::Spotlight)),
            hwnd
        ));
        assert!(!state.canvas.engine.window_shadow());
        assert!(!LAST_SHADOW.load(Ordering::SeqCst));

        // Ctrl+K 打开速搜抽屉：accepts_text_input() 为真，可接收中文组合与提交。
        assert!(!feed_event(&mut state, key(LogicalKey::WindowPicker), hwnd));
        assert!(state.canvas.engine.accepts_text_input());
        assert!(state.canvas.engine.text_caret().is_some());
        assert!(!feed_event(
            &mut state,
            InputEvent::Composition("code".into()),
            hwnd
        ));
        assert_eq!(state.canvas.engine.preedit_text(), Some("code"));
        assert!(!feed_event(&mut state, InputEvent::Text("Code".into()), hwnd));
        assert_eq!(state.canvas.engine.committed_text(), Some("Code"));

        // Ctrl+C 在速搜抽屉中直接以 Copy 出口与当前阴影状态结束会话。
        assert!(feed_event(&mut state, key(LogicalKey::CopyAction), hwnd));
        assert_eq!(
            state.window_outcome,
            Some(WindowCaptureRequest {
                window_id: "hwnd:42".into(),
                exit: WindowExit::Copy,
                include_shadow: false,
            })
        );
    }

    #[test]
    fn paste_shortcut_reads_clipboard_text_into_inline_editor_and_ignores_empty() {
        fn mock_paste() -> Option<String> {
            Some("粘贴\r\n第二行".to_string())
        }
        let mut state = test_state_with_flags(320, 200, FeatureFlags::default());
        state.hooks.read_clipboard_text = mock_paste;
        let hwnd = HWND::default();
        for ev in [
            InputEvent::LeftDown { x: 20, y: 20 },
            InputEvent::PointerMove { x: 260, y: 160 },
            InputEvent::LeftUp { x: 260, y: 160 },
            key(LogicalKey::Tool(AnnotationTool::Text)),
            InputEvent::LeftDown { x: 40, y: 40 },
            InputEvent::LeftUp { x: 40, y: 40 },
        ] {
            assert!(!feed_event(&mut state, ev, hwnd));
        }
        assert!(!feed_event(&mut state, InputEvent::Text("AB".into()), hwnd));
        assert!(!feed_event(&mut state, key(LogicalKey::ArrowLeft), hwnd));
        assert!(!feed_event(&mut state, key(LogicalKey::PasteAction), hwnd));
        assert_eq!(
            state.canvas.engine.text_edit().map(|e| e.text.as_str()),
            Some("A粘贴\n第二行B")
        );

        // 剪贴板无文本时静默忽略不报错。
        fn empty_paste() -> Option<String> {
            None
        }
        state.hooks.read_clipboard_text = empty_paste;
        assert!(!feed_event(&mut state, key(LogicalKey::PasteAction), hwnd));
        assert_eq!(
            state.canvas.engine.text_edit().map(|e| e.text.as_str()),
            Some("A粘贴\n第二行B")
        );
    }

    #[test]
    fn copy_color_uses_active_color_format_and_recording_confirm_is_non_blocking() {
        static COPIED: OnceLock<Mutex<Vec<String>>> = OnceLock::new();
        fn capture_copy(text: &str, _hex: &str) {
            COPIED
                .get_or_init(|| Mutex::new(Vec::new()))
                .lock()
                .unwrap()
                .push(text.to_string());
        }
        COPIED.get_or_init(|| Mutex::new(Vec::new())).lock().unwrap().clear();

        let mut state = test_state_with_flags(
            320,
            200,
            FeatureFlags {
                recording: true,
                confirm_delay_ms: 3000,
                ..FeatureFlags::default()
            },
        );
        state.hooks.copy_color = capture_copy;
        let hwnd = HWND::default();
        assert!(!feed_event(
            &mut state,
            InputEvent::PointerMove { x: 50, y: 50 },
            hwnd
        ));
        assert!(!feed_event(&mut state, key(LogicalKey::CopyColor), hwnd));
        assert!(!feed_event(&mut state, key(LogicalKey::CycleColorFormat), hwnd));
        assert!(!feed_event(&mut state, key(LogicalKey::CopyColor), hwnd));
        assert!(!feed_event(&mut state, key(LogicalKey::CycleColorFormat), hwnd));
        assert!(!feed_event(&mut state, key(LogicalKey::CopyColor), hwnd));
        let copied = COPIED.get().unwrap().lock().unwrap().clone();
        assert_eq!(
            copied,
            vec![
                "#3C3C3C".to_string(),
                "rgb(60, 60, 60)".to_string(),
                "hsl(0, 0%, 24%)".to_string(),
            ]
        );

        // 即使 confirm_delay_ms = 3000ms，确认也不再同步 sleep 阻塞事件循环。
        for ev in [
            InputEvent::LeftDown { x: 20, y: 20 },
            InputEvent::PointerMove { x: 180, y: 120 },
            InputEvent::LeftUp { x: 180, y: 120 },
        ] {
            assert!(!feed_event(&mut state, ev, hwnd));
        }
        let started = Instant::now();
        assert!(feed_event(&mut state, key(LogicalKey::Enter), hwnd));
        assert!(
            started.elapsed() < Duration::from_millis(200),
            "recording confirm must not block with thread::sleep"
        );
    }

    #[test]
    fn modifier_sync_tracks_preheld_shift_and_prevents_sticky_ctrl_alt() {
        let mut state = test_state(320, 200);
        let hwnd = HWND::default();

        // 1. 建窗前/热键连按已按住 Shift：同步修饰键后直接拖选应锁定 1:1 正方形。
        assert!(!apply_modifiers(
            &mut state,
            ModifierKeys {
                shift: true,
                ctrl: false,
                alt: false,
            },
            hwnd
        ));
        assert!(state.shift_down);
        assert!(!feed_event(&mut state, InputEvent::LeftDown { x: 20, y: 20 }, hwnd));
        assert!(!feed_event(
            &mut state,
            InputEvent::PointerMove { x: 140, y: 70 },
            hwnd
        ));
        let square = state.canvas.engine.selection().expect("square drag");
        assert_eq!(square.width, square.height);
        assert_eq!(square.width, 121);
        assert!(!feed_event(&mut state, InputEvent::LeftUp { x: 140, y: 70 }, hwnd));

        // 2. 相同修饰键再次同步应为无副作用快速路径（不改变缓存）。
        assert!(!apply_modifiers(
            &mut state,
            ModifierKeys {
                shift: true,
                ctrl: false,
                alt: false,
            },
            hwnd
        ));

        // 3. 切至 Ctrl+方向键步进调边，再模拟跨本进程窗口释放 Ctrl 后重同步恢复平移（不粘连）。
        assert!(!apply_modifiers(
            &mut state,
            ModifierKeys {
                shift: false,
                ctrl: true,
                alt: false,
            },
            hwnd
        ));
        assert!(!feed_event(&mut state, key(LogicalKey::ArrowRight), hwnd));
        let resized = state.canvas.engine.selection().unwrap();
        assert_eq!(resized.x, square.x);
        assert_eq!(resized.width, square.width + 1);

        assert!(!apply_modifiers(&mut state, ModifierKeys::default(), hwnd));
        assert!(!state.ctrl_down && !state.shift_down && !state.alt_down);
        assert!(!feed_event(&mut state, key(LogicalKey::ArrowRight), hwnd));
        let nudged = state.canvas.engine.selection().unwrap();
        assert_eq!(nudged.x, resized.x + 1);
        assert_eq!(nudged.width, resized.width);

        // 4. 修饰键事件合成：按下时置位对应位，抬起时信任真实读数（支持双侧 Shift 仅放一侧）。
        let still_held = modifiers_for_key_event(
            ModifierKeys {
                shift: true,
                ctrl: false,
                alt: false,
            },
            VK_SHIFT,
            false,
        );
        assert!(still_held.shift);
        let alt_pressed = modifiers_for_key_event(ModifierKeys::default(), VK_MENU, true);
        assert!(alt_pressed.alt);
    }
}
