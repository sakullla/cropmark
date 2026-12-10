//! UI 宿主抽象与后台线程桥接。
//!
//! 核心模块只声明「要打开什么/提示什么」；native 主线程通过
//! [`UiDispatcher`] 处理。方法必须可在后台线程调用，具体宿主负责切回 UI
//! 线程。抓取、贴图、历史与录屏不再持有任何 WebView 句柄。

use std::collections::HashSet;
use std::future::Future;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::capture::buffer::Frame;
use crate::capture::error::CaptureError;
use crate::capture::geometry::MonitorGeom;
use crate::hotkeys::CaptureMode;
use crate::record::RecordRegion;
use crate::settings::LastRegion;
use crate::ui::dispatch::{UiCommand, UiDispatcher};
use crate::ui::window::WindowKey;

/// native 主线程派发器；由 [`crate::ui::dispatch::NativeUi::new`] 安装。
static NATIVE_DISPATCH: OnceLock<Arc<dyn UiDispatcher>> = OnceLock::new();
/// native 窗口可见性镜像；由 winit 窗口生命周期更新，供后台抓取线程查询。
static NATIVE_VISIBLE: Mutex<Option<HashSet<WindowKey>>> = Mutex::new(None);
/// 后台 async 任务运行时。首次使用时创建，进程内复用。
static ASYNC_RUNTIME: OnceLock<tokio::runtime::Runtime> = OnceLock::new();

fn async_runtime() -> &'static tokio::runtime::Runtime {
    ASYNC_RUNTIME.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .thread_name("cropmark-async")
            .build()
            .expect("cropmark async runtime")
    })
}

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
// 异步调度
// ---------------------------------------------------------------------------

pub fn spawn<F>(future: F)
where
    F: Future<Output = ()> + Send + 'static,
{
    async_runtime().spawn(future);
}

pub async fn spawn_blocking<F, R>(task: F) -> Result<R, ()>
where
    F: FnOnce() -> R + Send + 'static,
    R: Send + 'static,
{
    tokio::task::spawn_blocking(task).await.map_err(|_| ())
}

// ---------------------------------------------------------------------------
// 通用捕获窗口/提示
// ---------------------------------------------------------------------------

pub fn emit_capture_event(name: &str, payload: serde_json::Value) {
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

pub fn notify_capture_cancelled() {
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
    if let Some(command) = capture_window_command(CaptureWindowOp::Hide, label) {
        dispatch_ui(command);
    }
}

pub fn show_capture_window(label: &str) {
    if let Some(command) = capture_window_command(CaptureWindowOp::Show, label) {
        dispatch_ui(command);
    }
}

pub fn close_capture_window(label: &str) {
    if let Some(command) = capture_window_command(CaptureWindowOp::Close, label) {
        dispatch_ui(command);
    }
}

/// 窗口可见性镜像；未知窗口按不可见处理，避免把未打开的产品窗误判为已隐藏。
pub fn capture_window_visible(label: &str) -> bool {
    let Some(key) = window_key(label) else {
        return false;
    };
    NATIVE_VISIBLE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .as_ref()
        .is_some_and(|set| set.contains(&key))
}

pub fn open_capture_overlay(_monitor: &MonitorGeom) -> Result<(), CaptureError> {
    // 覆盖层由 `capture::native_overlay` 的原生选区壳承担，不存在 WebView 窗。
    Ok(())
}

pub fn open_preview_window(_frame: &Frame) -> Result<(), CaptureError> {
    dispatch_ui(UiCommand::Open(WindowKey::Preview));
    Ok(())
}

pub fn open_capture_delay(delay_ms: u64, mode: CaptureMode) -> Result<(), CaptureError> {
    crate::ui::delay::request(delay_ms);
    let _ = mode;
    wake_native_ui();
    Ok(())
}

pub fn open_capture_error(error: &CaptureError) -> Result<(), CaptureError> {
    crate::ui::error::request(error.clone());
    wake_native_ui();
    Ok(())
}

pub fn show_capture_toast(message: &str) {
    let message = message.trim();
    if message.is_empty() {
        return;
    }
    if let Some(ui) = crate::context::ui() {
        ui.show_toast(message);
    }
}

// ---------------------------------------------------------------------------
// 显示器与工作区
// ---------------------------------------------------------------------------

pub fn monitors() -> Vec<MonitorGeom> {
    native_monitors()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
}

pub fn pointer_monitor() -> Option<MonitorGeom> {
    // 平台探测失败时退回枚举到的显示器：layer-shell 选区入口只有这份几何。
    // Wayland/portal 的全屏 Pointer 刻意不经过本函数
    // (`capture_portal_fullscreen` 直接报 error.linux.wayland_pointer)，
    // 避免多屏下用 monitors[0] 冒充指针屏、抓错屏还显示成功。
    let geoms = monitors();
    crate::capture::platform::pointer_monitor()
        .ok()
        .or_else(|| geoms.into_iter().next())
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
    // native 贴图再标注由 UI 线程在预览关闭时收尾；后台抓取入口不直接改窗口。
}

pub fn lower_pins() {
    // native 贴图窗口层级由 `ui::pin` 维护。
}

pub fn restore_pins() {
    // native 贴图窗口层级由 `ui::pin` 维护。
}

pub fn pin_retained() {
    // native：抓取保留帧在主线程读取并建窗，后台线程只投递动作。
    dispatch_ui(UiCommand::PinRetained);
}

fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or_default()
}

pub fn record_capture(frame: Frame, mode: Option<CaptureMode>, png: Option<Vec<u8>>) {
    let Some(context) = crate::context::get() else {
        return;
    };
    let history = context.settings().history;
    if !history.enabled {
        log::debug!("history skipped kind=disabled");
        return;
    }
    let mode = mode
        .map(crate::export::capture_mode_token)
        .map(str::to_string);
    let dir = context.paths.history_dir();
    let created_at = now_millis();
    spawn(async move {
        let result = spawn_blocking(move || {
            crate::history::record_frame(
                &dir,
                &frame,
                history.limit,
                created_at,
                mode.as_deref(),
                png.as_deref(),
            )
        })
        .await;
        match result {
            Ok(Ok(_)) => {}
            Ok(Err(error)) => {
                log::warn!("history write failed kind=io");
                eprintln!("Cropmark: 无法写入截图历史：{error}");
                crate::capture::ui::show_toast_key(&crate::capture::CaptureHost, "toast.history_write_failed");
            }
            Err(()) => {
                log::warn!("history write failed kind=thread");
            }
        }
    });
}

pub fn open_recording_hud(region: RecordRegion, monitor: MonitorGeom) {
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

pub fn present_recording_preview(output: crate::record::RecordingOutput) {
    // 停止线程不碰窗口：暂存临时成片，UI 线程唤起控制条后按需解码播放。
    crate::ui::record::park_preview(output);
    dispatch_ui(UiCommand::Open(WindowKey::RecordControl));
}

pub fn reset_recording_hud() {
    crate::ui::record::clear_hud_context();
    dispatch_ui(UiCommand::Close(WindowKey::RecordOverlay));
}

pub fn refresh_tray() {
    // native 托盘菜单由 runtime 在设置快照变化时刷新。
}

pub fn demote_if_idle() {
    // native runtime 在窗口关闭时同步激活策略（`front::native_demote`）。
}

pub async fn run_quiet_action(action: crate::capture::session::QuietAction) {
    match action {
        crate::capture::session::QuietAction::Copy => {
            crate::capture::ui::show_toast_key(&crate::capture::CaptureHost, "toast.copied");
        }
        crate::capture::session::QuietAction::Pin => pin_retained(),
        crate::capture::session::QuietAction::Save => {
            // 静默保存需要用户选择路径；native 的选区壳未提供该入口，
            // 保持 no-op 而不是在主线程弹同步对话框。
            log::warn!("quiet save skipped kind=native");
        }
    }
}

// ---------------------------------------------------------------------------
// 长截图控制窗
// ---------------------------------------------------------------------------

pub fn open_scroll_control(placement: &ScrollControlPlacement) -> Result<(), CaptureError> {
    crate::ui::scroll::set_placement(crate::ui::scroll::ScrollPlacement {
        logical_x: placement.logical_x,
        logical_y: placement.logical_y,
        width: placement.width,
        height: placement.height,
    });
    dispatch_ui(UiCommand::Open(WindowKey::Scroll));
    Ok(())
}

pub fn dismiss_scroll_control() {
    dispatch_ui(UiCommand::Close(WindowKey::Scroll));
}

pub fn emit_scroll_status(_status: &crate::capture::scroll::ScrollStatus) {
    // native 控制窗直接轮询 `scroll::get_scroll_status`。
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
// UiHost
// ---------------------------------------------------------------------------

pub trait UiHost: Send + Sync {
    fn open_settings(&self) -> Result<(), String>;
    fn open_history(&self) -> Result<(), String>;
    fn open_guide(&self) -> Result<(), String>;
    fn show_toast(&self, message: &str);
    fn run_on_ui(&self, task: Box<dyn FnOnce() + Send>);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capture::ui;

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
}
