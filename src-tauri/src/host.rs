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

#[cfg(test)]
std::thread_local! {
    static TEST_DISPATCH_OBSERVER: std::cell::RefCell<Option<Vec<String>>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
pub(crate) fn record_dispatched_commands_on_current_thread<R>(
    f: impl FnOnce() -> R,
) -> (R, Vec<String>) {
    TEST_DISPATCH_OBSERVER.with(|slot| *slot.borrow_mut() = Some(Vec::new()));
    let result = f();
    let commands =
        TEST_DISPATCH_OBSERVER.with(|slot| slot.borrow_mut().take().unwrap_or_default());
    (result, commands)
}

fn dispatch_ui(command: UiCommand) {
    #[cfg(test)]
    TEST_DISPATCH_OBSERVER.with(|slot| {
        if let Some(log) = slot.borrow_mut().as_mut() {
            log.push(format!("{command:?}"));
        }
    });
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
        // 供调用方在不重建窗口的情况下使用。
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

/// 当前是否存在任意可见贴图窗口（供截前隐藏等待完成判定）。
pub fn any_pin_visible() -> bool {
    NATIVE_VISIBLE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .as_ref()
        .is_some_and(|set| set.iter().any(|key| matches!(key, WindowKey::Pin(_))))
}

pub fn open_capture_overlay(_monitor: &MonitorGeom) -> Result<(), CaptureError> {
    // 覆盖层由 `capture::native_overlay` 的原生选区壳承担，不存在 WebView 窗。
    Ok(())
}

pub fn open_preview_window(_frame: &Frame) -> Result<(), CaptureError> {
    dispatch_ui(UiCommand::Open(WindowKey::Preview));
    Ok(())
}

/// 打开预览窗口并优先在目标窗口所在显示器居中锚定（跨屏窗口截图 R5）。
pub fn open_preview_window_on(
    _frame: &Frame,
    monitor: Option<MonitorGeom>,
) -> Result<(), CaptureError> {
    dispatch_ui(UiCommand::OpenPreviewOn(monitor));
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
    show_capture_toast_payload(crate::ui::toast::ToastPayload::from_message(message));
}

pub fn show_capture_toast_payload(mut payload: crate::ui::toast::ToastPayload) {
    let trimmed = payload.message.trim();
    if trimmed.is_empty() {
        return;
    }
    if trimmed.len() != payload.message.len() {
        payload.message = trimmed.to_owned();
    }
    if let Some(ui) = crate::context::ui() {
        ui.show_toast_payload(payload);
    } else {
        dispatch_ui(UiCommand::ShowToast(payload));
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
    // 新会话会覆盖回写目标，投递前先取出来源贴图。
    if let Some(key @ WindowKey::Pin(_)) =
        crate::capture::session::writeback_target(&crate::capture::CaptureHost)
            .and_then(|label| WindowKey::from_label(&label))
    {
        dispatch_ui(UiCommand::PinLevel {
            key: Some(key),
            on_top: true,
        });
    }
}

pub fn lower_pins() {
    dispatch_ui(UiCommand::PinCaptureHide(true));
}

pub fn restore_pins() {
    dispatch_ui(UiCommand::PinCaptureHide(false));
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
        crate::capture::session::QuietAction::Save => save_quiet_frame().await,
        crate::capture::session::QuietAction::QuickSave => quick_save_quiet_frame().await,
    }
}

/// 若用户开启了「截后角落快捷浮窗」，推送当前成品到角落浮窗队列（不抢焦点）。
pub fn push_quick_access(
    frame: Frame,
    mode: Option<CaptureMode>,
    saved_path: Option<std::path::PathBuf>,
) {
    let enabled = crate::context::get()
        .map(|context| context.settings().quick_access.enabled)
        .unwrap_or(false);
    if !enabled {
        return;
    }
    dispatch_ui(UiCommand::PushQuickAccess(
        crate::ui::quick_access::QuickAccessItem {
            frame,
            mode,
            saved_path,
        },
    ));
}

/// 截后自动保存（当 `export.auto_save` 开启时在后台静默按模板落盘）。
pub fn auto_save_capture(frame: Frame, mode: Option<CaptureMode>) {
    let Some(context) = crate::context::get() else {
        return;
    };
    let export = context.settings().export;
    if !export.auto_save {
        return;
    }
    spawn(async move {
        let result =
            spawn_blocking(move || crate::export::quick_save_frame(frame, &export, mode, true))
                .await;
        match result {
            Ok(Ok(outcome)) => {
                log::info!("auto_save wrote path={}", outcome.path.display());
            }
            Ok(Err(message)) => {
                log::warn!("auto_save failed: {message}");
                crate::capture::ui::show_toast_with_tone(
                    &crate::capture::CaptureHost,
                    &message,
                    crate::ui::toast::ToastTone::Danger,
                );
            }
            Err(()) => {
                log::warn!("auto_save failed kind=thread");
            }
        }
    });
}

/// 一键快存静默保留帧：按默认目录/格式/模板自动避重名静默落盘，弹出带「打开目录」动作的 Toast。
async fn quick_save_quiet_frame() {
    let app = &crate::capture::CaptureHost;
    let frame = match crate::capture::session::current_preview_frame(app) {
        Ok(frame) => frame,
        Err(_) => {
            crate::capture::ui::show_toast_key(app, "toast.capture_expired");
            return;
        }
    };
    let mode = crate::capture::session::current_capture_mode(app);
    let export = crate::context::get()
        .map(|context| context.settings().export)
        .unwrap_or_default();
    let qa_frame = frame.clone();
    let result =
        spawn_blocking(move || crate::export::quick_save_frame(frame, &export, mode, true)).await;
    match result {
        Ok(Ok(outcome)) => {
            crate::capture::session::mark_preview_file_written(app);
            crate::capture::ui::show_saved_toast(app, &outcome.name, outcome.path.clone());
            push_quick_access(qa_frame, mode, Some(outcome.path));
        }
        Ok(Err(message)) => crate::capture::ui::show_toast_with_tone(
            app,
            &message,
            crate::ui::toast::ToastTone::Danger,
        ),
        Err(()) => crate::capture::ui::show_toast_key(app, "error.capture.export"),
    }
}

/// 静默「保存」：使用抓取保留帧打开原生保存对话框，按扩展名写 PNG/JPEG/WebP。
/// 取消保留 TTL 帧；成功写入导出目录/格式记忆并 toast 文件名。
async fn save_quiet_frame() {
    let app = &crate::capture::CaptureHost;
    let frame = match crate::capture::session::current_preview_frame(app) {
        Ok(frame) => frame,
        Err(_) => {
            crate::capture::ui::show_toast_key(app, "toast.capture_expired");
            return;
        }
    };
    let export = crate::context::get()
        .map(|context| context.settings().export)
        .unwrap_or_default();
    let fallback = export.last_format;
    let mut dialog = rfd::AsyncFileDialog::new()
        .add_filter(
            crate::i18n::t("dialog.images_filter"),
            &["png", "jpg", "jpeg", "webp"],
        )
        .set_file_name(crate::export::suggested_file_name(
            &export,
            crate::capture::session::current_capture_mode(app),
            crate::export::FileNaming::Quiet,
            fallback.extension(),
        ))
        .set_title(crate::i18n::t("dialog.save_capture_title"));
    if let Some(directory) = export.existing_directory() {
        dialog = dialog.set_directory(directory);
    }
    let Some(file) = dialog.save_file().await else {
        return;
    };
    let target = file.path().to_path_buf();
    let quality = export.quality;
    let mode = crate::capture::session::current_capture_mode(app);
    let qa_frame = frame.clone();
    let result = spawn_blocking(move || save_quiet_frame_to_path(frame, &export, target)).await;
    match result {
        Ok(Ok((path, format))) => {
            crate::capture::session::mark_preview_file_written(app);
            remember_quiet_export(format, quality, path.parent());
            let name = path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| crate::export::default_capture_file_name(format.extension()));
            crate::capture::ui::show_saved_toast(app, &name, path.clone());
            push_quick_access(qa_frame, mode, Some(path));
        }
        Ok(Err(message)) => crate::capture::ui::show_toast_with_tone(
            app,
            &message,
            crate::ui::toast::ToastTone::Danger,
        ),
        Err(()) => crate::capture::ui::show_toast_key(app, "error.capture.export"),
    }
}

/// 保存动作的可测试核心：美化/编码/解析格式/原子写盘。
/// 系统「另存为」对话框返回的路径已由用户明确确认，尊重同名覆盖语义不再强制改名。
pub(crate) fn save_quiet_frame_to_path(
    frame: crate::capture::buffer::Frame,
    export: &crate::settings::ExportSettings,
    target: std::path::PathBuf,
) -> Result<(std::path::PathBuf, crate::settings::ExportFormat), String> {
    let output = crate::export::compose_output(frame, export)?;
    let (path, format) = crate::export::resolve_target(target, export.last_format);
    crate::export::write_export(&path, &output, format, export.quality.value())?;
    Ok((path, format))
}

/// 静默保存成功后与预览保存一致地记住格式/目录，让下一次对话框从同一位置打开。
fn remember_quiet_export(
    format: crate::settings::ExportFormat,
    quality: crate::settings::ExportQuality,
    directory: Option<&std::path::Path>,
) {
    let Some(context) = crate::context::get() else {
        return;
    };
    let mut settings = context.settings();
    settings.export.last_format = format;
    settings.export.quality = quality;
    settings.export.last_dir = directory.map(|dir| dir.to_string_lossy().into_owned());
    context.replace_settings(settings.clone());
    let _ = crate::settings::save_to_path(&context.paths.settings_file(), &settings);
    context
        .events
        .emit(crate::events::AppEvent::SettingsChanged);
}

// ---------------------------------------------------------------------------
// 长截图控制窗
// ---------------------------------------------------------------------------

pub fn open_scroll_control(placement: &ScrollControlPlacement) -> Result<(), CaptureError> {
    crate::ui::scroll::set_placement(crate::ui::scroll::ScrollPlacement {
        physical_x: placement.physical_x,
        physical_y: placement.physical_y,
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
    // R6: 事件驱动唤醒 Scroll 控制窗，彻底消除静态态 100ms 轮询空转。
    dispatch_ui(UiCommand::ScrollStatusChanged);
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScrollControlPlacement {
    pub physical_x: f64,
    pub physical_y: f64,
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
    fn show_toast_payload(&self, payload: crate::ui::toast::ToastPayload) {
        self.show_toast(&payload.message);
    }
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

    fn solid_frame(width: u32, height: u32) -> crate::capture::buffer::Frame {
        use crate::capture::buffer::{accept_buffer, RawBuffer};
        let bytes = [11u8, 92, 173, 255]
            .iter()
            .copied()
            .cycle()
            .take((width * height * 4) as usize)
            .collect();
        accept_buffer(RawBuffer::ready(width, height, bytes)).unwrap()
    }

    fn temp_dir(name: &str) -> std::path::PathBuf {
        let dir =
            std::env::temp_dir().join(format!("cropmark-quiet-save-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn quiet_save_writes_the_chosen_path_and_derives_format_from_extension() {
        use crate::capture::buffer::decode_png;
        use crate::settings::{ExportFormat, ExportSettings};

        let dir = temp_dir("path");
        let export = ExportSettings::default();
        let (png, png_format) =
            save_quiet_frame_to_path(solid_frame(12, 8), &export, dir.join("chosen.png")).unwrap();
        assert_eq!(png, dir.join("chosen.png"));
        assert_eq!(png_format, ExportFormat::Png);
        let bytes = std::fs::read(&png).unwrap();
        assert!(bytes.starts_with(&[137, 80, 78, 71]));
        assert_eq!(decode_png(&bytes).unwrap().rgba.len(), 12 * 8 * 4);

        // 保存动作沿用预览保存的扩展名契约：jpg 即 JPEG，未知/缺失回退上次格式。
        let (jpg, jpg_format) =
            save_quiet_frame_to_path(solid_frame(4, 4), &export, dir.join("chosen.jpg")).unwrap();
        assert_eq!(jpg_format, ExportFormat::Jpeg);
        assert!(std::fs::read(&jpg).unwrap().starts_with(&[0xFF, 0xD8]));

        let (no_ext, no_ext_format) =
            save_quiet_frame_to_path(solid_frame(4, 4), &export, dir.join("chosen")).unwrap();
        assert_eq!(no_ext_format, ExportFormat::Png);
        assert_eq!(no_ext, dir.join("chosen.png"));
        assert!(no_ext.exists());
        assert!(
            !dir.join("chosen (1).png").exists(),
            "save-as overwrite must update the chosen file instead of appending (1)"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn quiet_save_reports_write_failure_without_leaving_a_file() {
        use crate::settings::ExportSettings;

        let dir = temp_dir("failure");
        let target = dir.join("missing-subdir").join("shot.png");
        let error = save_quiet_frame_to_path(solid_frame(4, 4), &ExportSettings::default(), target)
            .unwrap_err();
        assert!(error.contains("无法保存到"), "got {error}");
        assert!(!dir.join("missing-subdir").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
