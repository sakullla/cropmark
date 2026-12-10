//! UI 宿主抽象与迁移期 Tauri 适配器。
//!
//! 核心模块只声明“要打开什么/提示什么”；迁移期由 [`TauriUi`] 调用现有
//! WebView 窗口，native 入口实现自己的宿主。方法必须可在后台线程调用，
//! 具体宿主负责切回 UI 线程。
//!
//! capture 模块不再持有 `tauri::AppHandle`。它通过本模块的 `capture_*`
//! 适配函数完成窗口、托盘、贴图与录制 HUD 操作：旧壳走已安装的
//! `AppHandle`，native 走 `UiDispatcher` 与 `ui::delay`/`ui::error` 请求队列。

use std::collections::HashSet;
use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use tauri::{
    AppHandle, Emitter, LogicalPosition, LogicalSize, Manager, PhysicalPosition, PhysicalSize,
    Position, Size, WebviewUrl, WebviewWindow, WebviewWindowBuilder,
};

use crate::capture::buffer::Frame;
use crate::capture::error::CaptureError;
use crate::capture::geometry::MonitorGeom;
use crate::capture::ui::{self, DelayPayload, ToastPayload, WorkspaceSaveDialogWindows};
use crate::hotkeys::CaptureMode;
use crate::record::RecordRegion;
use crate::settings::LastRegion;
use crate::ui::dispatch::{UiCommand, UiDispatcher};
use crate::ui::window::WindowKey;

/// 迁移期旧壳句柄。安装一次后，capture 适配器无需再接收 `AppHandle`。
static LEGACY_APP: OnceLock<AppHandle> = OnceLock::new();
/// native 主线程派发器；由 [`crate::ui::dispatch::NativeUi::new`] 安装。
static NATIVE_DISPATCH: OnceLock<Arc<dyn UiDispatcher>> = OnceLock::new();
/// native 窗口可见性镜像；由 winit 窗口生命周期更新，供后台抓取线程查询。
static NATIVE_VISIBLE: Mutex<Option<HashSet<WindowKey>>> = Mutex::new(None);

/// Toast 代际：只有最新一次提示的定时器可以隐藏窗口，旧定时器到点后变成
/// no-op。与旧壳移除前的 `TOAST_GENERATION` 语义一致。
#[derive(Debug, Default)]
struct ToastEpoch {
    current: AtomicU64,
}

impl ToastEpoch {
    fn next(&self) -> u64 {
        self.current.fetch_add(1, Ordering::SeqCst) + 1
    }

    fn is_current(&self, generation: u64) -> bool {
        self.current.load(Ordering::SeqCst) == generation
    }
}

static TOAST_EPOCH: ToastEpoch = ToastEpoch {
    current: AtomicU64::new(0),
};

pub fn set_native_window_visible(key: WindowKey, visible: bool) {
    let mut guard = NATIVE_VISIBLE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let set = guard.get_or_insert_with(HashSet::new);
    if visible {
        set.insert(key);
    } else {
        set.remove(&key);
    }
}

fn legacy_app() -> Option<&'static AppHandle> {
    LEGACY_APP.get()
}

/// 当前进程是否仍由旧 Tauri 壳承载。native 入口没有 legacy AppHandle，
/// 工作区动作直接进入预览而不是 Web 覆盖层。
pub fn is_legacy() -> bool {
    legacy_app().is_some()
}

pub fn install_legacy_app(app: AppHandle) {
    let _ = LEGACY_APP.set(app);
}

pub fn install_native_dispatch(dispatch: Arc<dyn UiDispatcher>) {
    let _ = NATIVE_DISPATCH.set(dispatch);
}

pub fn native_dispatch() -> Option<&'static Arc<dyn UiDispatcher>> {
    NATIVE_DISPATCH.get()
}

fn dispatch_ui(command: UiCommand) {
    if let Some(dispatch) = NATIVE_DISPATCH.get() {
        let _ = dispatch.dispatch(command);
    }
}

/// 唤醒 native 事件循环并顺手泵一次延时/失败请求队列。
fn wake_native_ui() {
    dispatch_ui(UiCommand::Task(Box::new(|| {})));
}

// ---------------------------------------------------------------------------
// 宿主令牌与旧壳调用边界
// ---------------------------------------------------------------------------

impl crate::capture::HostArg for tauri::AppHandle {
    fn capture_host(&self) -> crate::capture::CaptureHost {
        crate::capture::CaptureHost
    }
}

// ---------------------------------------------------------------------------
// 异步调度：capture 不再直接引用 `tauri::async_runtime`
// ---------------------------------------------------------------------------

pub fn spawn<F>(future: F)
where
    F: Future<Output = ()> + Send + 'static,
{
    tauri::async_runtime::spawn(future);
}

pub async fn spawn_blocking<F, R>(task: F) -> Result<R, ()>
where
    F: FnOnce() -> R + Send + 'static,
    R: Send + 'static,
{
    tauri::async_runtime::spawn_blocking(task)
        .await
        .map_err(|_| ())
}

// ---------------------------------------------------------------------------
// 通用捕获窗口/提示
// ---------------------------------------------------------------------------

pub fn emit_capture_event(name: &str, payload: serde_json::Value) {
    if let Some(app) = legacy_app() {
        let _ = app.emit(name, payload);
        return;
    }
    match name {
        "capture-cancelled" => notify_capture_cancelled(),
        // capture-delay/capture-error 有专用入口；这里保留事件语义，
        // 供尚未迁移的调用方在不重建窗口的情况下使用。
        "capture-delay" => {
            if let Some(delay_ms) = payload.get("delayMs").and_then(|value| value.as_u64()) {
                let mode = payload
                    .get("mode")
                    .and_then(|value| serde_json::from_value(value.clone()).ok())
                    .unwrap_or(CaptureMode::Region);
                let _ = open_capture_delay(delay_ms, mode);
            }
        }
        "preview-reload" => dispatch_ui(UiCommand::Open(WindowKey::Preview)),
        _ => {}
    }
}

pub fn notify_capture_requested(mode: CaptureMode) {
    if let Some(app) = legacy_app() {
        let _ = app.emit("capture-requested", mode);
    }
}

pub fn notify_capture_cancelled() {
    if let Some(app) = legacy_app() {
        let _ = app.emit("capture-cancelled", ());
        return;
    }
    dispatch_ui(UiCommand::Close(WindowKey::CaptureDelay));
    dispatch_ui(UiCommand::Close(WindowKey::CaptureError));
}

fn window_key(label: &str) -> Option<WindowKey> {
    WindowKey::from_label(label)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CaptureWindowOp {
    /// 抓取前隐藏产品窗/会话窗：只隐藏，不销毁，也不触发引导完成。
    Hide,
    /// 取消/结束抓取后唤回：优先复用已隐藏的窗口。
    Show,
    /// 明确关闭并销毁生命周期已结束的会话窗。
    Close,
}

fn capture_window_command(op: CaptureWindowOp, label: &str) -> Option<UiCommand> {
    let key = window_key(label)?;
    Some(match op {
        CaptureWindowOp::Hide => UiCommand::Hide(key),
        CaptureWindowOp::Show => UiCommand::Open(key),
        CaptureWindowOp::Close => UiCommand::Close(key),
    })
}

pub fn hide_capture_window(label: &str) {
    if let Some(app) = legacy_app() {
        legacy_hide_window(app, label);
        return;
    }
    if let Some(command) = capture_window_command(CaptureWindowOp::Hide, label) {
        dispatch_ui(command);
    }
}

pub fn show_capture_window(label: &str) {
    if let Some(app) = legacy_app() {
        legacy_show_window(app, label);
        return;
    }
    if let Some(command) = capture_window_command(CaptureWindowOp::Show, label) {
        dispatch_ui(command);
    }
}

pub fn close_capture_window(label: &str) {
    if let Some(app) = legacy_app() {
        if let Some(window) = app.get_webview_window(label) {
            let _ = window.close();
        }
        return;
    }
    if let Some(command) = capture_window_command(CaptureWindowOp::Close, label) {
        dispatch_ui(command);
    }
}

/// native 宿主没有同步的窗口可见性查询；返回 false 让会话按“无需恢复”
/// 处理，避免把未打开的产品窗误判为已隐藏。
pub fn capture_window_visible(label: &str) -> bool {
    if let Some(app) = legacy_app() {
        return app
            .get_webview_window(label)
            .and_then(|window| window.is_visible().ok())
            .unwrap_or(false);
    }
    let Some(key) = window_key(label) else {
        return false;
    };
    NATIVE_VISIBLE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .as_ref()
        .is_some_and(|set| set.contains(&key))
}

pub fn precreate_capture_windows() {
    let Some(app) = legacy_app() else {
        return;
    };
    let _ = legacy_ensure_window(app, ui::OVERLAY, "overlay", 320.0, 240.0, false, true);
    dismiss_session_overlay(app);
    let _ = legacy_ensure_window(app, ui::PREVIEW, "preview", 520.0, 360.0, false, false);
    if let Some(window) = app.get_webview_window(ui::PREVIEW) {
        let _ = window.set_always_on_top(false);
        let _ = window.set_ignore_cursor_events(false);
    }
    let _ = legacy_ensure_window(
        app,
        ui::TOAST,
        "toast",
        ui::TOAST_WIDTH,
        ui::TOAST_HEIGHT,
        false,
        true,
    );
    let _ = legacy_ensure_window(app, ui::ERROR, "error", 420.0, 268.0, true, true);
}

pub fn open_capture_overlay(monitor: &MonitorGeom) -> Result<(), CaptureError> {
    let Some(app) = legacy_app() else {
        // native 覆盖层由 `capture::native_overlay` 承担，不存在 WebView 窗。
        return Ok(());
    };
    legacy_open_overlay(app, monitor).map(|_| ())
}

pub fn open_preview_window(frame: &Frame) -> Result<(), CaptureError> {
    if let Some(app) = legacy_app() {
        legacy_open_preview(app, frame).map(|_| ())
    } else {
        dispatch_ui(UiCommand::Open(WindowKey::Preview));
        Ok(())
    }
}

pub fn open_capture_delay(delay_ms: u64, mode: CaptureMode) -> Result<(), CaptureError> {
    if let Some(app) = legacy_app() {
        legacy_open_delay(app)?;
        let _ = app.emit("capture-delay", DelayPayload { delay_ms, mode });
        return Ok(());
    }
    crate::ui::delay::request(delay_ms);
    wake_native_ui();
    Ok(())
}

pub fn open_capture_error(error: &CaptureError) -> Result<(), CaptureError> {
    if let Some(app) = legacy_app() {
        legacy_open_error(app, error)?;
        return Ok(());
    }
    crate::ui::error::request(error.clone());
    wake_native_ui();
    Ok(())
}

pub fn show_capture_toast(message: &str) {
    let message = message.trim();
    if message.is_empty() {
        return;
    }
    // 每次显示都推进代际：只有最新提示的定时器能隐藏 shared toast 窗。
    let generation = TOAST_EPOCH.next();
    if let Some(app) = legacy_app() {
        legacy_show_toast(app, message, generation);
        return;
    }
    if let Some(ui) = crate::context::ui() {
        ui.show_toast(message);
    }
}

pub fn yield_overlay_for_save_dialog() {
    if let Some(app) = legacy_app() {
        legacy_apply_save_dialog_windows(app, ui::workspace_save_dialog_yield());
    }
}

pub fn restore_overlay_after_save_dialog() {
    if let Some(app) = legacy_app() {
        legacy_apply_save_dialog_windows(app, ui::workspace_save_dialog_restore());
    }
}

// ---------------------------------------------------------------------------
// 显示器与工作区
// ---------------------------------------------------------------------------

pub fn monitors() -> Vec<MonitorGeom> {
    if let Some(app) = legacy_app() {
        return legacy_monitors(app);
    }
    native_monitors()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
}

pub fn pointer_monitor() -> Option<MonitorGeom> {
    if let Some(app) = legacy_app() {
        return legacy_pointer_monitor(app);
    }
    // 平台探测失败时退回枚举到的显示器：旧壳与 layer-shell 选区入口只有
    // 这份几何。Wayland/portal 的全屏 Pointer 刻意不经过本函数
    // (`capture_portal_fullscreen` 直接报 error.linux.wayland_pointer)，
    // 避免多屏下用 monitors[0] 冒充指针屏、抓错屏还显示成功。
    let geoms = monitors();
    crate::capture::platform::pointer_monitor()
        .ok()
        .or_else(|| geoms.into_iter().next())
}

pub fn cursor_position() -> Option<(f64, f64)> {
    legacy_app()
        .and_then(|app| app.cursor_position().ok())
        .map(|position| (position.x, position.y))
}

pub fn target_work_area() -> Option<(f64, f64, f64, f64)> {
    if let Some(app) = legacy_app() {
        return legacy_target_work_area(app);
    }
    let monitors = monitors();
    let monitor = monitors.first()?;
    Some((
        f64::from(monitor.logical_x),
        f64::from(monitor.logical_y),
        f64::from(monitor.logical_width),
        f64::from(monitor.logical_height),
    ))
}

static NATIVE_MONITORS: Mutex<Vec<MonitorGeom>> = Mutex::new(Vec::new());

fn native_monitors() -> &'static Mutex<Vec<MonitorGeom>> {
    &NATIVE_MONITORS
}

/// native 事件循环在显示器变化时更新。没有事件循环（测试/热键早期）
/// 时退回平台指针屏探测。
pub fn set_native_monitors(monitors: Vec<MonitorGeom>) {
    *native_monitors()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = monitors;
}

// ---------------------------------------------------------------------------
// 设置/贴图/历史/录屏/托盘副作用
// ---------------------------------------------------------------------------

pub fn remember_last_region(region: LastRegion) {
    if let Some(app) = legacy_app() {
        crate::settings::remember_last_region(app, region);
        return;
    }
    let Some(context) = crate::context::get() else {
        return;
    };
    let mut settings = context.settings();
    settings.last_region = region.sanitized();
    context.replace_settings(settings.clone());
    let _ = crate::settings::save_to_path(&context.paths.settings_file(), &settings);
    context
        .events
        .emit(crate::events::AppEvent::SettingsChanged);
}

pub fn forget_last_region() {
    if let Some(app) = legacy_app() {
        crate::settings::forget_last_region(app);
        return;
    }
    let Some(context) = crate::context::get() else {
        return;
    };
    let mut settings = context.settings();
    settings.last_region = None;
    context.replace_settings(settings.clone());
    let _ = crate::settings::save_to_path(&context.paths.settings_file(), &settings);
    context
        .events
        .emit(crate::events::AppEvent::SettingsChanged);
}

pub fn finish_pin_edit() {
    if let Some(app) = legacy_app() {
        crate::pin::finish_pin_edit(app);
    }
}

pub fn lower_pins() {
    if let Some(app) = legacy_app() {
        crate::pin::lower_for_capture(app);
    }
}

pub fn restore_pins() {
    if let Some(app) = legacy_app() {
        crate::pin::restore_after_capture(app);
    }
}

pub fn pin_retained() {
    if let Some(app) = legacy_app() {
        crate::pin::pin_retained(app);
    } else {
        // native：抓取保留帧在主线程读取并建窗，后台线程只投递动作。
        dispatch_ui(UiCommand::PinRetained);
    }
}

pub fn precreate_pins() {
    if let Some(app) = legacy_app() {
        crate::pin::precreate(app);
    }
}

pub fn record_capture(frame: Frame, mode: Option<CaptureMode>, png: Option<Vec<u8>>) {
    if let Some(app) = legacy_app() {
        crate::history::record_capture(app, frame, mode, png);
    } else {
        log::debug!("native history capture pending history task");
    }
}

pub fn open_recording_hud(region: RecordRegion, monitor: MonitorGeom) {
    if let Some(app) = legacy_app() {
        crate::record::hud::open(app, region, monitor);
    } else {
        // native：控制条与边框是独立 winit 窗口；区域/显示器先落到共享上下文，
        // 窗口创建后由 runtime 摆放边框并开始轮询会话状态。
        // 上一段未保存的预览不能丢：转入待保存列表，新录制仍可开始。
        if let Some(output) = crate::ui::record::take_parked_preview() {
            crate::record::keep_pending_recording(output);
        }
        crate::ui::record::set_hud_context(region, monitor);
        dispatch_ui(UiCommand::Open(WindowKey::RecordControl));
        dispatch_ui(UiCommand::Open(WindowKey::RecordOverlay));
    }
}

pub fn present_recording_preview(output: crate::record::RecordingOutput) {
    if let Some(app) = legacy_app() {
        crate::record::hud::present_preview(app, output);
    } else {
        // 停止线程不碰窗口：暂存临时成片，UI 线程唤起控制条后按需解码播放。
        crate::ui::record::park_preview(output);
        dispatch_ui(UiCommand::Open(WindowKey::RecordControl));
    }
}

pub fn reset_recording_hud() {
    if let Some(app) = legacy_app() {
        crate::record::hud::reset_after_session_end(app);
    } else {
        crate::ui::record::clear_hud_context();
        dispatch_ui(UiCommand::Close(WindowKey::RecordOverlay));
    }
}

pub fn refresh_tray() {
    if let Some(app) = legacy_app() {
        crate::tray::refresh_menu(app);
    }
}

pub fn demote_if_idle() {
    if let Some(app) = legacy_app() {
        crate::front::demote_if_idle(app);
    }
}

pub fn ocr_last_document() -> Option<crate::ocr::OcrDocument> {
    legacy_app().and_then(crate::ocr::last_document)
}

pub fn ocr_set_last_document(document: Option<crate::ocr::OcrDocument>) {
    if let Some(app) = legacy_app() {
        crate::ocr::set_last_document(app, document);
    }
}

pub async fn run_quiet_action(action: crate::capture::session::QuietAction) {
    match action {
        crate::capture::session::QuietAction::Copy => {
            crate::capture::ui::show_toast_key(&crate::capture::CaptureHost, "toast.copied");
        }
        crate::capture::session::QuietAction::Pin => pin_retained(),
        crate::capture::session::QuietAction::Save => save_quiet_frame().await,
    }
}

async fn save_quiet_frame() {
    let Some(app) = legacy_app() else {
        return;
    };
    let frame = match crate::capture::session::current_preview_frame(app) {
        Ok(frame) => frame,
        Err(_) => {
            crate::capture::ui::show_toast_key(app, "toast.capture_expired");
            return;
        }
    };
    let export = crate::settings::current_export(app);
    match crate::export::save_frame_with_dialog(
        app,
        frame,
        export,
        None,
        crate::export::FileNaming::Quiet,
    )
    .await
    {
        Ok(result) if result.saved => {
            let name = result.file_name().unwrap_or(result.format.label());
            crate::capture::ui::show_toast_key_params(app, "toast.saved", &[("name", name)]);
        }
        Ok(_) => {}
        Err(message) => crate::capture::ui::show_toast(app, &message),
    }
}

// ---------------------------------------------------------------------------
// 长截图控制窗
// ---------------------------------------------------------------------------

pub fn open_scroll_control(placement: &ScrollControlPlacement) -> Result<(), CaptureError> {
    if let Some(app) = legacy_app() {
        legacy_open_scroll_control(app, placement).map(|_| ())
    } else {
        crate::ui::scroll::set_placement(crate::ui::scroll::ScrollPlacement {
            logical_x: placement.logical_x,
            logical_y: placement.logical_y,
            width: placement.width,
            height: placement.height,
        });
        dispatch_ui(UiCommand::Open(WindowKey::Scroll));
        Ok(())
    }
}

pub fn dismiss_scroll_control() {
    if let Some(app) = legacy_app() {
        if let Some(window) = app.get_webview_window(crate::capture::scroll::WINDOW) {
            let _ = window.set_content_protected(false);
            let _ = window.set_always_on_top(false);
            let _ = window.hide();
        }
        crate::front::demote_if_idle(app);
        return;
    }
    dispatch_ui(UiCommand::Close(WindowKey::Scroll));
}

pub fn scroll_control_visible() -> bool {
    legacy_app()
        .and_then(|app| app.get_webview_window(crate::capture::scroll::WINDOW))
        .and_then(|window| window.is_visible().ok())
        .unwrap_or(false)
}

pub fn emit_scroll_status(status: &crate::capture::scroll::ScrollStatus) {
    if let Some(app) = legacy_app() {
        let _ = app.emit_to(
            crate::capture::scroll::WINDOW,
            "scroll-status",
            status.clone(),
        );
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScrollControlPlacement {
    pub physical_x: f64,
    pub physical_y: f64,
    pub logical_x: f64,
    pub logical_y: f64,
    pub width: f64,
    pub height: f64,
}

pub fn scroll_focus_back() {
    #[cfg(all(target_os = "macos", not(test)))]
    crate::capture::native_overlay::restore_scroll_focus();
}

// ---------------------------------------------------------------------------
// Tauri 旧壳窗口实现（capture 模块不再直接包含）
// ---------------------------------------------------------------------------

fn legacy_hide_window(app: &AppHandle, label: &str) {
    if let Some(window) = app.get_webview_window(label) {
        if label == ui::OVERLAY {
            dismiss_session_overlay_window(&window);
        } else {
            let _ = window.set_always_on_top(false);
            let _ = window.hide();
        }
    }
    crate::front::demote_if_idle(app);
}

fn legacy_show_window(app: &AppHandle, label: &str) {
    if let Some(window) = app.get_webview_window(label) {
        if label == ui::PREVIEW {
            present_preview_window(&window, app);
        } else if label == ui::SETTINGS
            || label == ui::HISTORY
            || label == ui::ERROR
            || label == ui::GUIDE
        {
            crate::front::reveal(app, &window);
        } else {
            let _ = window.set_ignore_cursor_events(false);
            let _ = window.show();
            let _ = window.set_focus();
        }
    }
}

fn legacy_open_overlay(
    app: &AppHandle,
    monitor: &MonitorGeom,
) -> Result<WebviewWindow, CaptureError> {
    let window = legacy_ensure_window(app, ui::OVERLAY, "overlay", 320.0, 240.0, false, true)?;
    let _ = window.set_shadow(false);
    place_overlay_on_monitor(&window, monitor);
    let _ = window.set_ignore_cursor_events(false);
    let _ = window.set_always_on_top(true);
    let _ = window.show();
    let _ = window.set_focus();
    #[cfg(windows)]
    {
        suppress_borderless_cover_jitter(&window);
        place_overlay_on_monitor(&window, monitor);
    }
    let _ = window.emit("overlay-reload", ());
    Ok(window)
}

fn place_overlay_on_monitor(window: &WebviewWindow, monitor: &MonitorGeom) {
    let _ = window.set_position(Position::Physical(PhysicalPosition {
        x: monitor.physical_x,
        y: monitor.physical_y,
    }));
    let _ = window.set_size(Size::Physical(PhysicalSize {
        width: monitor.physical_width.max(1),
        height: monitor.physical_height.max(1),
    }));
}

fn legacy_open_preview(app: &AppHandle, frame: &Frame) -> Result<WebviewWindow, CaptureError> {
    let area = legacy_target_work_area(app);
    let (work_w, work_h) = area.map(|(.., w, h)| (w, h)).unwrap_or((1920.0, 1080.0));
    let (width, height) = ui::preview_size(frame, work_w, work_h);
    let window = legacy_ensure_window(app, ui::PREVIEW, "preview", width, height, false, false)?;
    let _ = window.set_size(Size::Logical(LogicalSize { width, height }));
    if let Some((x, y, ..)) = area {
        let _ = window.set_position(Position::Logical(LogicalPosition {
            x: ui::centered_offset(x, work_w, width),
            y: ui::centered_offset(y, work_h, height),
        }));
    } else {
        let _ = window.center();
    }
    let _ = window.set_skip_taskbar(false);
    present_preview_window(&window, app);
    let _ = window.emit("preview-reload", ());
    Ok(window)
}

fn legacy_open_delay(app: &AppHandle) -> Result<WebviewWindow, CaptureError> {
    if let Some(window) = app.get_webview_window(ui::DELAY) {
        let _ = window.close();
    }
    legacy_builder(app, ui::DELAY, "delay", true, true)?
        .inner_size(280.0, 88.0)
        .always_on_top(true)
        .focused(false)
        .visible(true)
        .center()
        .build()
        .map_err(|error| CaptureError::api_detail("error.capture.window_build", &error.to_string()))
}

fn legacy_open_error(app: &AppHandle, error: &CaptureError) -> Result<(), CaptureError> {
    let window = legacy_ensure_window(app, ui::ERROR, "error", 420.0, 268.0, true, true)?;
    let _ = window.center();
    crate::front::reveal(app, &window);
    let _ = window.emit("capture-error", error.clone());
    Ok(())
}

fn legacy_show_toast(app: &AppHandle, message: &str, generation: u64) {
    let message = message.trim().to_string();
    if message.is_empty() {
        return;
    }
    let window = legacy_ensure_window(
        app,
        ui::TOAST,
        "toast",
        ui::TOAST_WIDTH,
        ui::TOAST_HEIGHT,
        false,
        true,
    );
    if let Ok(window) = window {
        let (x, y) = ui::toast_origin(
            legacy_target_work_area(app),
            ui::TOAST_WIDTH,
            ui::TOAST_HEIGHT,
        );
        let _ = window.set_position(Position::Logical(LogicalPosition { x, y }));
        let _ = window.show();
        let _ = window.emit("capture-toast", ToastPayload { message });
    }
    let handle = app.clone();
    spawn(async move {
        let _ = spawn_blocking(move || std::thread::sleep(ui::TOAST_DURATION)).await;
        // 新提示已出现时旧定时器不得隐藏它；只允许最新代际收尾。
        if TOAST_EPOCH.is_current(generation) {
            legacy_hide_window(&handle, ui::TOAST);
        }
    });
}

fn legacy_apply_save_dialog_windows(app: &AppHandle, plan: WorkspaceSaveDialogWindows) {
    let overlay = app.get_webview_window(ui::OVERLAY);
    let preview = app.get_webview_window(ui::PREVIEW);
    if let Some(window) = overlay.as_ref() {
        let _ = window.set_always_on_top(plan.overlay_always_on_top);
        let _ = window.set_ignore_cursor_events(false);
        if plan.overlay_visible {
            let _ = window.show();
        } else {
            let _ = window.hide();
        }
    }
    if let Some(window) = preview.as_ref() {
        if plan.preview_visible {
            let _ = window.set_always_on_top(false);
            let _ = window.show();
        } else {
            let _ = window.set_always_on_top(false);
            let _ = window.hide();
        }
    }
    match plan.focus {
        "preview" => {
            if let Some(window) = preview.as_ref() {
                let _ = window.set_focus();
                #[cfg(windows)]
                force_foreground(window);
            }
        }
        "overlay" => {
            if let Some(window) = overlay.as_ref() {
                let _ = window.set_focus();
                #[cfg(windows)]
                force_foreground(window);
            }
        }
        _ => {}
    }
}

fn present_preview_window(window: &WebviewWindow, app: &AppHandle) {
    let _ = window.set_ignore_cursor_events(false);
    let _ = window.set_always_on_top(true);
    crate::front::reveal(app, window);
    dismiss_session_overlay(app);
    crate::front::reveal(app, window);
    let _ = window.set_always_on_top(false);
}

fn dismiss_session_overlay(app: &AppHandle) {
    if let Some(window) = app.get_webview_window(ui::OVERLAY) {
        dismiss_session_overlay_window(&window);
    }
}

fn dismiss_session_overlay_window(window: &WebviewWindow) {
    #[cfg(not(target_os = "linux"))]
    let _ = window.set_ignore_cursor_events(true);
    let _ = window.set_always_on_top(false);
    let _ = window.hide();
    let ((x, y), (width, height)) = ui::overlay_park_placement();
    let _ = window.set_size(Size::Logical(LogicalSize { width, height }));
    let _ = window.set_position(Position::Logical(LogicalPosition { x, y }));
}

fn legacy_ensure_window(
    app: &AppHandle,
    label: &str,
    view: &str,
    width: f64,
    height: f64,
    transparent: bool,
    skip_taskbar: bool,
) -> Result<WebviewWindow, CaptureError> {
    if let Some(window) = app.get_webview_window(label) {
        return Ok(window);
    }
    let mut builder = legacy_builder(app, label, view, transparent, skip_taskbar)?
        .inner_size(width, height)
        .visible(false)
        .always_on_top(true)
        .visible_on_all_workspaces(label == ui::OVERLAY);
    if label == ui::PREVIEW {
        builder = builder.min_inner_size(ui::PREVIEW_MIN_WIDTH, ui::PREVIEW_MIN_HEIGHT);
    }
    builder
        .build()
        .map_err(|error| CaptureError::api_detail("error.capture.window_build", &error.to_string()))
}

fn legacy_builder<'a>(
    app: &'a AppHandle,
    label: &str,
    view: &str,
    transparent: bool,
    skip_taskbar: bool,
) -> Result<WebviewWindowBuilder<'a, tauri::Wry, AppHandle>, CaptureError> {
    Ok(WebviewWindowBuilder::new(
        app,
        label,
        WebviewUrl::App(format!("index.html?view={view}").into()),
    )
    .title("Cropmark")
    .decorations(false)
    .transparent(transparent)
    .shadow(ui::window_uses_shadow(label, transparent))
    .skip_taskbar(skip_taskbar)
    .resizable(label == ui::PREVIEW)
    .maximizable(false)
    .minimizable(false)
    .closable(true))
}

fn legacy_target_work_area(app: &AppHandle) -> Option<(f64, f64, f64, f64)> {
    let monitor = app
        .cursor_position()
        .ok()
        .and_then(|position| {
            app.monitor_from_point(position.x, position.y)
                .ok()
                .flatten()
        })
        .or_else(|| app.primary_monitor().ok().flatten())?;
    let area = monitor.work_area();
    let scale = monitor.scale_factor().max(f64::EPSILON);
    Some((
        area.position.x as f64 / scale,
        area.position.y as f64 / scale,
        area.size.width as f64 / scale,
        area.size.height as f64 / scale,
    ))
}

fn legacy_monitors(app: &AppHandle) -> Vec<MonitorGeom> {
    let Ok(monitors) = app.available_monitors() else {
        return Vec::new();
    };
    monitors
        .iter()
        .enumerate()
        .map(|(index, monitor)| {
            let size = monitor.size();
            let origin = monitor.position();
            MonitorGeom::from_physical(
                monitor
                    .name()
                    .cloned()
                    .unwrap_or_else(|| format!("monitor-{index}")),
                origin.x,
                origin.y,
                size.width,
                size.height,
                monitor.scale_factor(),
            )
        })
        .collect()
}

fn legacy_pointer_monitor(app: &AppHandle) -> Option<MonitorGeom> {
    let position = app.cursor_position().ok()?;
    let geoms = legacy_monitors(app);
    crate::capture::geometry::monitor_at_physical(&geoms, position.x as i32, position.y as i32)
        .cloned()
        .or_else(|| geoms.into_iter().next())
}

fn legacy_open_scroll_control(
    app: &AppHandle,
    placement: &ScrollControlPlacement,
) -> Result<WebviewWindow, CaptureError> {
    let physical = Position::Physical(PhysicalPosition::new(
        placement.physical_x.round() as i32,
        placement.physical_y.round() as i32,
    ));
    if let Some(window) = app.get_webview_window(crate::capture::scroll::WINDOW) {
        let _ = window.set_content_protected(true);
        let _ = window.set_size(LogicalSize::new(placement.width, placement.height));
        let _ = window.set_position(physical);
        let _ = window.set_always_on_top(true);
        let _ = window.set_ignore_cursor_events(false);
        reveal_scroll_control(&window);
        let _ = window.emit("scroll-reload", ());
        return Ok(window);
    }
    let window = WebviewWindowBuilder::new(
        app,
        crate::capture::scroll::WINDOW,
        WebviewUrl::App("index.html?view=scroll".into()),
    )
    .title("Cropmark")
    .decorations(false)
    .transparent(true)
    .shadow(false)
    .skip_taskbar(true)
    .resizable(false)
    .maximizable(false)
    .minimizable(false)
    .closable(true)
    .always_on_top(true)
    .focused(false)
    .content_protected(true)
    .inner_size(placement.width, placement.height)
    .position(placement.logical_x, placement.logical_y)
    .build()
    .map_err(|error| CaptureError::api_detail("error.capture.window_build", &error.to_string()))?;
    let _ = window.set_position(physical);
    let _ = window.set_ignore_cursor_events(false);
    reveal_scroll_control(&window);
    Ok(window)
}

fn reveal_scroll_control(window: &WebviewWindow) {
    let _ = window.show();
    #[cfg(windows)]
    if let Ok(hwnd) = window.hwnd() {
        crate::capture::native_overlay::show_scroll_control_unfocused(hwnd);
    }
    #[cfg(target_os = "macos")]
    {
        let window = window.clone();
        let _ = window.clone().run_on_main_thread(move || {
            if let Ok(ptr) = window.ns_window() {
                crate::capture::native_overlay::show_scroll_control_unfocused(ptr);
            }
        });
    }
}

/// 关掉 Windows 11 对无边框窗的圆角裁剪。圆角和阴影内边距会在鼠标移动时
/// 被 DWM 重算,铺满显示器的冻结画面就整屏抖。
#[cfg(windows)]
fn suppress_borderless_cover_jitter(window: &WebviewWindow) {
    let Ok(hwnd) = window.hwnd() else {
        return;
    };
    unsafe { suppress_borderless_cover_jitter_hwnd(hwnd) };
}

/// # Safety
/// `hwnd` 必须是仍有效的覆盖层窗口。
#[cfg(windows)]
unsafe fn suppress_borderless_cover_jitter_hwnd(hwnd: windows::Win32::Foundation::HWND) {
    use windows::Win32::Graphics::Dwm::{
        DwmSetWindowAttribute, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND,
    };

    let corners = DWMWCP_DONOTROUND;
    let _ = DwmSetWindowAttribute(
        hwnd,
        DWMWA_WINDOW_CORNER_PREFERENCE,
        std::ptr::from_ref(&corners).cast(),
        std::mem::size_of_val(&corners) as u32,
    );
}

#[cfg(windows)]
fn force_foreground(window: &WebviewWindow) {
    let Ok(hwnd) = window.hwnd() else {
        return;
    };
    unsafe { force_foreground_hwnd(hwnd) };
}

/// # Safety
/// `hwnd` 必须是仍有效的预览窗句柄。
#[cfg(windows)]
unsafe fn force_foreground_hwnd(hwnd: windows::Win32::Foundation::HWND) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
    use windows::Win32::UI::WindowsAndMessaging::{
        BringWindowToTop, GetForegroundWindow, GetWindowThreadProcessId, SetForegroundWindow,
        ShowWindow, SW_RESTORE,
    };

    let _ = ShowWindow(hwnd, SW_RESTORE);
    if SetForegroundWindow(hwnd).as_bool() {
        return;
    }
    let fg = GetForegroundWindow();
    if fg == hwnd || fg == HWND::default() {
        let _ = BringWindowToTop(hwnd);
        let _ = SetForegroundWindow(hwnd);
        return;
    }
    let fg_thread = GetWindowThreadProcessId(fg, None);
    let this_thread = GetCurrentThreadId();
    if fg_thread != 0 && fg_thread != this_thread {
        let _ = AttachThreadInput(fg_thread, this_thread, true);
        let _ = BringWindowToTop(hwnd);
        let _ = SetForegroundWindow(hwnd);
        let _ = AttachThreadInput(fg_thread, this_thread, false);
    } else {
        let _ = BringWindowToTop(hwnd);
        let _ = SetForegroundWindow(hwnd);
    }
}

// ---------------------------------------------------------------------------
// UiHost
// ---------------------------------------------------------------------------

pub trait UiHost: Send + Sync {
    fn open_settings(&self) -> Result<(), String>;
    fn open_history(&self) -> Result<(), String>;
    fn open_guide(&self) -> Result<(), String>;
    fn show_toast(&self, message: &str);
    fn run_on_ui(&self, task: Box<dyn FnOnce() + Send>);
}

/// 迁移期适配器：继续使用现有 WebView 窗口与主线程派发。
#[derive(Clone)]
pub struct TauriUi {
    app: AppHandle,
}

impl TauriUi {
    pub fn new(app: AppHandle) -> Self {
        install_legacy_app(app.clone());
        Self { app }
    }
}

impl UiHost for TauriUi {
    fn open_settings(&self) -> Result<(), String> {
        crate::settings::open_settings(&self.app)
    }

    fn open_history(&self) -> Result<(), String> {
        crate::history::open_window(&self.app)
    }

    fn open_guide(&self) -> Result<(), String> {
        crate::settings::open_guide_window(&self.app)
    }

    fn show_toast(&self, message: &str) {
        show_capture_toast(message);
    }

    fn run_on_ui(&self, task: Box<dyn FnOnce() + Send>) {
        let _ = self.app.run_on_main_thread(task);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlay_and_preview_shadow_rules_are_unchanged() {
        assert!(!ui::window_uses_shadow(ui::OVERLAY, false));
        assert!(!ui::window_uses_shadow(ui::OVERLAY, true));
        assert!(ui::window_uses_shadow(ui::PREVIEW, false));
        assert!(!ui::window_uses_shadow(ui::PREVIEW, true));
    }

    #[test]
    fn capture_hide_uses_hide_and_restore_uses_open() {
        // 回归：抓取前隐藏产品窗必须是 Hide，不能用 Close 销毁窗口状态。
        assert_eq!(
            capture_window_command(CaptureWindowOp::Hide, ui::PREVIEW)
                .map(|command| format!("{command:?}")),
            Some("Hide(Preview)".to_string())
        );
        // 取消/结束抓取恢复时走 Open，native 宿主会唤出已隐藏的同一窗口。
        assert_eq!(
            capture_window_command(CaptureWindowOp::Show, ui::PREVIEW)
                .map(|command| format!("{command:?}")),
            Some("Open(Preview)".to_string())
        );
        // 只有明确关闭会话窗时才销毁。
        assert_eq!(
            capture_window_command(CaptureWindowOp::Close, ui::ERROR)
                .map(|command| format!("{command:?}")),
            Some("Close(CaptureError)".to_string())
        );
        assert!(capture_window_command(CaptureWindowOp::Hide, "unknown").is_none());
    }

    #[test]
    fn only_the_latest_toast_generation_may_hide() {
        let epoch = ToastEpoch::default();
        let first = epoch.next();
        assert!(epoch.is_current(first));
        let second = epoch.next();
        assert!(
            !epoch.is_current(first),
            "older toast timer must be a no-op"
        );
        assert!(epoch.is_current(second));
        let third = epoch.next();
        assert!(!epoch.is_current(second));
        assert!(epoch.is_current(third));
    }
}
