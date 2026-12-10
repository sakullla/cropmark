//! 迁移期 Tauri 适配器:录制控制条/标注层窗口、命令与后台保存入口。
//!
//! HUD 能力、降级策略、窗口几何规划与状态结构都在父模块完成;这里只负责
//! WebView 窗口、按窗口广播事件、主线程/阻塞线程与预览文件读取。
//! native 宿主实现自己的控制条/标注层后删除本文件。

use base64::{engine::general_purpose::STANDARD, Engine};
use std::path::Path;
use tauri::{
    AppHandle, Emitter, LogicalSize, Manager, PhysicalPosition, PhysicalSize, Position, Size,
    WebviewUrl, WebviewWindow, WebviewWindowBuilder,
};

use crate::annotate::Annotation;
use crate::capture::geometry::MonitorGeom;
use crate::capture::session;
use crate::capture::ui;
use crate::i18n;
use crate::settings;

use super::*;
use crate::record::save;
use crate::record::{
    MonitorSource, RecordConfig, RecordError, RecordRegion, RecordingPhase, RecordingSession,
    RecordingStatus, MAX_RECORDING_MS,
};

/// 打开 HUD:定位控制条、区域边框与标注层并开始广播状态。
pub fn open(app: &AppHandle, region: RecordRegion, monitor: MonitorGeom) {
    {
        let mut hud = hud_lock();
        hud.region = Some(region);
        hud.monitor = Some(monitor.clone());
        hud.interactive = false;
        hud.paused_for_draw = false;
        hud.preview = None;
    }
    apply_chrome(app, region, &monitor);
    broadcast_open(app);
    broadcast_state(app);
}

fn apply_chrome(app: &AppHandle, region: RecordRegion, monitor: &MonitorGeom) {
    let format = settings::current_recording(app).format;
    let spec = chrome_spec_for(monitor, format);
    let Some(plan) = plan_recording_chrome(region, monitor, spec) else {
        return;
    };
    let capabilities = capabilities();
    {
        let mut hud = hud_lock();
        hud.region = Some(region);
        hud.monitor = Some(monitor.clone());
        hud.capture = Some(plan.capture);
        hud.control_screen = Some(plan.control);
        hud.control_width = CONTROL_WIDTH;
        hud.control_height = CONTROL_HEIGHT;
        hud.confirmed_region = Some(region);
    }
    if let Ok(control) = ensure(
        app,
        CONTROL,
        "record-control",
        CONTROL_WIDTH,
        CONTROL_HEIGHT,
        true,
    ) {
        let _ = control.set_content_protected(capabilities.capture_protection);
        let _ = control.set_ignore_cursor_events(false);
        place_screen_rect(&control, plan.control);
        let _ = control.show();
    }
    sync_borders(app, &plan.borders);
    if let Ok(overlay) = ensure(
        app,
        OVERLAY,
        "record-overlay",
        320.0,
        240.0,
        capabilities.live_overlay,
    ) {
        let _ = overlay.set_content_protected(capabilities.capture_protection);
        let _ = overlay.set_size(Size::Physical(PhysicalSize {
            width: region.width.max(1),
            height: region.height.max(1),
        }));
        let _ = overlay.set_position(Position::Physical(PhysicalPosition {
            x: monitor.physical_x + region.x as i32,
            y: monitor.physical_y + region.y as i32,
        }));
        // R4/R5:区域框(确认矩形)内的拖动是移动录制框;标注模式由控制条
        // 进入,两套输入互斥。就绪态且未进入标注模式时接收鼠标,
        // 让前端可以拖框;录制中/标注时保持穿透,避免遮挡或抢输入。
        let draggable =
            matches!(state_phase(app), Some(RecordingPhase::Ready)) && !hud_lock().interactive;
        let _ = overlay.set_ignore_cursor_events(!draggable);
        if capabilities.live_overlay {
            let _ = overlay.show();
        } else {
            let _ = overlay.hide();
        }
    }
}

/// 当前会话的对外阶段:HUD 用它决定边框/overlay 是否可拖动。
fn state_phase(app: &AppHandle) -> Option<RecordingPhase> {
    session::with_recording(app, |recording| recording.status().phase)
}

/// R4/R5:重放区域拖动——按已经算好的 chrome plan 同步边框、overlay 与
/// 控制条位置;`plan`/`monitor` 与写入会话槽位的是同一次计算,保证
/// 边框跟实际 crop 矩形始终一致。
fn replay_chrome(app: &AppHandle, region: RecordRegion, monitor: &MonitorGeom, plan: &ChromePlan) {
    {
        let mut hud = hud_lock();
        // 确认矩形跟随拖框:状态里的 region 始终是最新显示框,前端拖框
        // 基准与 overlay 尺寸都取自它。
        hud.region = Some(region);
        hud.capture = Some(plan.capture);
        hud.control_screen = Some(plan.control);
        hud.confirmed_region = Some(region);
    }
    if let Some(control) = app.get_webview_window(CONTROL) {
        place_screen_rect(&control, plan.control);
    }
    sync_borders(app, &plan.borders);
    if let Some(overlay) = app.get_webview_window(OVERLAY) {
        let _ = overlay.set_size(Size::Physical(PhysicalSize {
            width: region.width.max(1),
            height: region.height.max(1),
        }));
        let _ = overlay.set_position(Position::Physical(PhysicalPosition {
            x: monitor.physical_x + region.x as i32,
            y: monitor.physical_y + region.y as i32,
        }));
    }
    broadcast_state(app);
}

fn place_screen_rect(window: &WebviewWindow, rect: ScreenRect) {
    let _ = window.set_size(Size::Physical(PhysicalSize {
        width: u32::try_from(rect.width).unwrap_or(1).max(1),
        height: u32::try_from(rect.height).unwrap_or(1).max(1),
    }));
    let _ = window.set_position(Position::Physical(PhysicalPosition {
        x: rect.x,
        y: rect.y,
    }));
}

fn sync_borders(app: &AppHandle, borders: &[Option<ScreenRect>; 4]) {
    let protection = capabilities().capture_protection;
    for (label, rect) in BORDER_LABELS.iter().zip(borders.iter()) {
        let Some(rect) = rect.filter(|rect| rect.width > 0 && rect.height > 0) else {
            if let Some(window) = app.get_webview_window(label) {
                let _ = window.hide();
            }
            continue;
        };
        let Ok(window) = ensure(app, label, "record-overlay&chrome=border", 8.0, 8.0, false) else {
            continue;
        };
        let _ = window.set_content_protected(protection);
        // R4/R5:边框窗可命中——把鼠标事件交给前端拖框逻辑(就绪态调整,
        // 录制中缩放句柄禁用,拖边=移动);前端只承担命中与提交,
        // 位置写回仍由 Rust 经 `update_recording_region` 完成。
        let _ = window.set_ignore_cursor_events(false);
        place_screen_rect(&window, rect);
        let _ = window.show();
    }
}

fn hide_borders(app: &AppHandle) {
    for label in BORDER_LABELS {
        if let Some(window) = app.get_webview_window(label) {
            let _ = window.hide();
        }
    }
}

/// 收起 HUD(保存成功/丢弃/没有活动会话且无待处理产物时)。
pub fn close(app: &AppHandle) {
    let preview = {
        let mut hud = hud_lock();
        hud.interactive = false;
        hud.paused_for_draw = false;
        hud.capture = None;
        hud.control_screen = None;
        hud.control_height = CONTROL_HEIGHT;
        hud.confirmed_region = None;
        hud.preview.take()
    };
    if let Some(output) = preview {
        // 关掉控制条却没保存:临时成片不能留在保存目录,也不继续占着临时文件。
        save::discard_recording(&output);
    }
    hide_borders(app);
    for label in [CONTROL, OVERLAY] {
        if let Some(window) = app.get_webview_window(label) {
            let _ = window.emit(EVENT_CLOSE, ());
            let _ = window.hide();
        }
    }
}

/// 退出标注模式但不触碰录制状态(隐藏绘制层、归还鼠标穿透)。
fn leave_draw_mode(app: &AppHandle) {
    {
        let mut hud = hud_lock();
        hud.interactive = false;
        hud.paused_for_draw = false;
    }
    if let Some(overlay) = app.get_webview_window(OVERLAY) {
        let _ = overlay.set_ignore_cursor_events(true);
        if !capabilities().live_overlay {
            let _ = overlay.hide();
        }
    }
}

/// 复位标注层:通知前端清空上一会话的绘制内容。实时平台覆盖层保持可见,
/// 但不再显示旧标注(新会话从引擎标注重新初始化)。
fn reset_overlay(app: &AppHandle) {
    if let Some(overlay) = app.get_webview_window(OVERLAY) {
        let _ = overlay.emit(EVENT_RESET, ());
    }
}

/// 录制会话被取出(任何停止路径)后复位绘制交互:会话已结束,标注层必须
/// 停止接收输入、归还鼠标穿透并清空上一会话的标注,避免挡住后续截图/取字,
/// 也避免残留标注只显示在覆盖层而不进入下一次录制。
pub fn reset_after_session_end(app: &AppHandle) {
    leave_draw_mode(app);
    reset_overlay(app);
}

/// 保存失败登记待处理产物后重新呼出控制条。托盘停止路径的保存对话框期间
/// 控制条可能已按「无会话」自动收起;这里确保重试保存/丢弃入口重新可见。
pub fn show_pending(app: &AppHandle) {
    let context = {
        let hud = hud_lock();
        hud.region.zip(hud.monitor.clone())
    };
    let Some((region, monitor)) = context else {
        return;
    };
    let capabilities = capabilities();
    if let Ok(control) = ensure(
        app,
        CONTROL,
        "record-control",
        CONTROL_WIDTH,
        CONTROL_HEIGHT,
        true,
    ) {
        let _ = control.set_content_protected(capabilities.capture_protection);
        let size = LogicalSize {
            width: CONTROL_WIDTH,
            height: CONTROL_HEIGHT,
        };
        place_control(&control, region, &monitor, size);
        let _ = control.show();
        let _ = control.emit(EVENT_OPEN, ());
    }
    broadcast_state(app);
}

/// 预创建两个 HUD 窗口(隐藏)。与 toast/error 同策略:避免运行期重建 webview
/// 的偶发导航失败,也让录制开始后控制条立即出现。
pub fn precreate(app: &AppHandle) {
    let capabilities = capabilities();
    if let Ok(window) = ensure(
        app,
        CONTROL,
        "record-control",
        CONTROL_WIDTH,
        CONTROL_HEIGHT,
        true,
    ) {
        let _ = window.set_content_protected(capabilities.capture_protection);
        let _ = window.hide();
    }
    if let Ok(window) = ensure(
        app,
        OVERLAY,
        "record-overlay",
        320.0,
        240.0,
        capabilities.live_overlay,
    ) {
        let _ = window.set_content_protected(capabilities.capture_protection);
        let _ = window.set_ignore_cursor_events(true);
        let _ = window.hide();
    }
}

/// 窗口被外部关闭(Alt+F4 等):录制继续由托盘接管,但绘制降级引入的暂停
/// 必须恢复,避免录制停在暂停态无法继续。
pub fn handle_window_destroyed(app: &AppHandle) {
    let resume = {
        let mut hud = hud_lock();
        let resume = hud.paused_for_draw;
        hud.interactive = false;
        hud.paused_for_draw = false;
        resume
    };
    if resume {
        session::with_recording(app, |recording| {
            let _ = recording.resume();
        });
    }
    if let Some(overlay) = app.get_webview_window(OVERLAY) {
        let _ = overlay.set_ignore_cursor_events(true);
        let _ = overlay.hide();
    }
}

fn ensure(
    app: &AppHandle,
    label: &str,
    view: &str,
    width: f64,
    height: f64,
    transparent: bool,
) -> Result<WebviewWindow, String> {
    if let Some(window) = app.get_webview_window(label) {
        return Ok(window);
    }
    let mut builder = WebviewWindowBuilder::new(
        app,
        label,
        WebviewUrl::App(format!("index.html?view={view}").into()),
    )
    .title("Cropmark")
    .decorations(false)
    .transparent(transparent)
    .shadow(!transparent)
    .skip_taskbar(true)
    .resizable(false)
    .maximizable(false)
    .minimizable(false)
    .closable(true)
    .inner_size(width, height)
    .visible(false)
    .always_on_top(true);
    if label == OVERLAY || label.starts_with("record-border") {
        builder = builder.visible_on_all_workspaces(true);
    }
    builder.build().map_err(|error| error.to_string())
}

fn place_control(
    control: &WebviewWindow,
    region: RecordRegion,
    monitor: &MonitorGeom,
    size: LogicalSize<f64>,
) {
    let capture = hud_lock().capture;
    let rect = if let Some(capture) = capture {
        control_rect_outside_capture(capture, monitor, size)
    } else {
        let (x, y) = control_origin(region, monitor, size, true);
        let scale = monitor.scale.max(f64::EPSILON);
        ScreenRect {
            x,
            y,
            width: physical_px(size.width, scale),
            height: physical_px(size.height, scale),
        }
    };
    {
        let mut hud = hud_lock();
        hud.control_width = size.width;
        hud.control_height = size.height;
        hud.control_screen = Some(rect);
    }
    place_screen_rect(control, rect);
}

fn broadcast_open(app: &AppHandle) {
    for label in [CONTROL, OVERLAY] {
        if let Some(window) = app.get_webview_window(label) {
            let _ = window.emit(EVENT_OPEN, ());
        }
    }
}

fn broadcast_state(app: &AppHandle) {
    let state = state_snapshot(app);
    for label in [CONTROL, OVERLAY] {
        if let Some(window) = app.get_webview_window(label) {
            let _ = window.emit(EVENT_STATE, state.clone());
        }
    }
}

pub fn state_snapshot(app: &AppHandle) -> RecordingHudState {
    let (interactive, context, control_size, control_screen, parked_preview) = {
        let hud = hud_lock();
        (
            hud.interactive,
            hud.region.zip(hud.monitor.clone()),
            LogicalSize {
                width: hud.control_width,
                height: hud.control_height,
            },
            hud.control_screen,
            hud.preview.clone(),
        )
    };
    let status = session::with_recording(app, |recording| recording.status());
    // R4/R5:overlay 的命中态跟阶段走——就绪/倒计时或标注模式下接收输入
    // (拖框/绘制),进入录制或结束后归还穿透,避免盖住区域内的鼠标操作。
    // 倒计时→录制由 worker 内部推进,这里借状态轮询收敛命中态。
    if let Some(overlay) = app.get_webview_window(OVERLAY) {
        let draggable = interactive
            || matches!(
                status.as_ref().map(|status| status.phase),
                Some(RecordingPhase::Ready) | Some(RecordingPhase::Countdown)
            );
        let _ = overlay.set_ignore_cursor_events(!draggable);
    }
    let live_preview = parked_preview.clone().or_else(|| {
        session::with_recording(app, |recording| recording.finished_output()).flatten()
    });
    let recording_settings = settings::current_recording(app);
    let fps = status
        .as_ref()
        .map(|status| status.fps)
        .or_else(|| live_preview.as_ref().map(|output| output.fps))
        .unwrap_or_else(|| {
            crate::record::resolve_recording_fps(recording_settings.format, recording_settings.fps)
        });
    RecordingHudState {
        status,
        pending: save::pending_recordings()
            .iter()
            .map(pending_info)
            .collect(),
        capabilities: capabilities(),
        interactive,
        has_context: context.is_some(),
        region: context.as_ref().map(|(region, monitor)| HudRegion {
            x: region.x,
            y: region.y,
            width: region.width,
            height: region.height,
            scale: monitor.scale,
        }),
        control_frame: context.as_ref().and_then(|(region, monitor)| {
            control_screen
                .map(|rect| control_frame_from_screen(*region, monitor, rect))
                .or_else(|| {
                    Some(control_frame_in_region(
                        *region,
                        monitor,
                        control_size,
                        true,
                    ))
                })
        }),
        limit_ms: MAX_RECORDING_MS,
        preview: live_preview.as_ref().map(preview_info),
        fps,
        format: recording_settings.format,
    }
}

/// 控制条轮询端点:会话状态 + 待处理产物 + 能力说明。
#[tauri::command]
pub fn get_recording_hud_state(app: AppHandle) -> RecordingHudState {
    state_snapshot(&app)
}

/// 暂停/继续/开始控制。开始在无活动会话时按上次区域启动;已有活动会话时:
/// 就绪态 → 倒计时(`begin`),其它阶段幂等返回当前状态(防止重复开始)。
#[tauri::command]
pub fn recording_control(app: AppHandle, action: String) -> Result<RecordingStatus, String> {
    let result = match action.as_str() {
        "pause" => session::with_recording(&app, |recording| recording.pause())
            .unwrap_or(Err(RecordError::NotRunning))
            .map_err(|error| error.user_message()),
        "resume" => {
            // 安全网:显式绘制期间不应恢复录制(降级平台的不透明层会入画);
            // 从控制条点继续时先退出标注模式。
            leave_draw_mode(&app);
            session::with_recording(&app, |recording| recording.resume())
                .unwrap_or(Err(RecordError::NotRunning))
                .map_err(|error| error.user_message())
        }
        "start" => {
            let existing = session::with_recording(&app, |recording| recording.begin());
            match existing {
                Some(Ok(status)) => Ok(status),
                Some(Err(error)) => Err(error.user_message()),
                // 无会话:退到「重新录制」路径。
                None => start_from_hud(&app),
            }
        }
        other => Err(i18n::tp(
            "error.record.unknown_action",
            &[("action", other)],
        )),
    };
    // 暂停/继续改变绘制按钮可用性与标注层状态:同步给两个视图。
    broadcast_state(&app);
    result
}

fn start_from_hud(app: &AppHandle) -> Result<RecordingStatus, String> {
    if session::recording_active(app) {
        return session::with_recording(app, |recording| recording.status())
            .ok_or_else(|| RecordError::NotRunning.user_message());
    }
    if !settings::current_recording(app).enabled {
        return Err(i18n::t("error.record.disabled"));
    }
    let context = {
        let hud = hud_lock();
        hud.region.zip(hud.monitor.clone())
    };
    let Some((region, monitor)) = context else {
        return Err(RecordError::NotRunning.user_message());
    };
    let config = RecordConfig::from_settings(app, settings::current_recording(app).format);
    // 与选区确认入口一致:重录也走就绪/倒计时,而不是立即开录。
    let recording =
        RecordingSession::start_ready(region, config, MonitorSource::new(monitor.clone()))
            .map_err(|error| error.user_message())?;
    if !session::install_recording(app, recording) {
        return Err(i18n::t("toast.recording_busy"));
    }
    {
        let mut hud = hud_lock();
        hud.interactive = false;
        hud.paused_for_draw = false;
        hud.preview = None;
    }
    apply_chrome(app, region, &monitor);
    // 重新开始:标注层复位后按新会话的标注(空)重新初始化,旧会话残留的
    // 绘制内容不会继续显示或被误并入新录制。
    reset_overlay(app);
    session::refresh_tray_menu(app);
    broadcast_state(app);
    session::with_recording(app, |recording| recording.status())
        .ok_or_else(|| RecordError::NotRunning.user_message())
}

/// 停止并先播放(控制条「停止」/托盘停止/自动停止后的收尾)。
/// 不打开保存对话框,保存目录里也不会出现成品。
/// 就绪/倒计时内调用按取消处理:直接收尾、无产物、不进入预览。
#[tauri::command]
pub async fn stop_recording_from_hud(app: AppHandle) -> RecordingStopOutcome {
    let Some(recording) = session::take_recording_session(&app) else {
        if hud_lock().preview.is_some() {
            return RecordingStopOutcome::Preview;
        }
        return RecordingStopOutcome::Empty;
    };
    let pre_phase = recording.status().phase;
    if matches!(pre_phase, RecordingPhase::Ready | RecordingPhase::Countdown) {
        // 就绪/倒计时取消:不产帧 → stop 必走 Empty;这里只负责干净收尾
        // (Drop 已删临时文件),收 HUD 并保持无 pending 残留。
        recording.cancel();
        let _ = tauri::async_runtime::spawn_blocking(move || drop(recording)).await;
        close(&app);
        session::refresh_tray_menu(&app);
        return RecordingStopOutcome::Discarded;
    }
    let stopped = tauri::async_runtime::spawn_blocking(move || recording.stop()).await;
    let output = match stopped {
        Ok(Ok(output)) => output,
        Ok(Err(error)) => {
            let message = error.user_message();
            ui::show_toast(&app, &message);
            session::refresh_tray_menu(&app);
            return RecordingStopOutcome::Failed {
                message,
                retryable: false,
            };
        }
        Err(_) => {
            let message = i18n::t("error.record.thread");
            ui::show_toast(&app, &message);
            session::refresh_tray_menu(&app);
            return RecordingStopOutcome::Failed {
                message,
                retryable: false,
            };
        }
    };
    present_preview(&app, output);
    RecordingStopOutcome::Preview
}

/// 把刚停下来的临时成片留在控制条里播放。保存前不写入保存目录。
pub fn present_preview(app: &AppHandle, output: crate::record::RecordingOutput) {
    if output.auto_stopped {
        ui::show_toast_key(app, "toast.recording_auto_stopped");
    }
    if let Some(interrupted) = output.interrupted.as_deref() {
        ui::show_toast(app, interrupted);
    }
    {
        let mut hud = hud_lock();
        hud.preview = Some(output);
        hud.capture = None;
        hud.confirmed_region = None;
        hud.interactive = false;
        hud.paused_for_draw = false;
    }
    hide_borders(app);
    if let Some(overlay) = app.get_webview_window(OVERLAY) {
        let _ = overlay.hide();
    }
    let context = {
        let hud = hud_lock();
        hud.region.zip(hud.monitor.clone())
    };
    let capabilities = capabilities();
    if let Some((region, monitor)) = context {
        if let Ok(control) = ensure(
            app,
            CONTROL,
            "record-control",
            CONTROL_WIDTH,
            CONTROL_HEIGHT,
            true,
        ) {
            let _ = control.set_content_protected(capabilities.capture_protection);
            place_control(
                &control,
                region,
                &monitor,
                LogicalSize {
                    width: CONTROL_WIDTH,
                    height: CONTROL_HEIGHT,
                },
            );
            let _ = control.show();
            let _ = control.emit(EVENT_OPEN, ());
        }
    }
    session::refresh_tray_menu(app);
    broadcast_state(app);
}

fn take_preview_output(app: &AppHandle) -> Option<crate::record::RecordingOutput> {
    if let Some(output) = hud_lock().preview.take() {
        return Some(output);
    }
    let recording = session::take_recording_session(app)?;
    recording
        .finished_output()
        .or_else(|| recording.stop().ok())
}

fn preview_path_allowed(app: &AppHandle, requested: &std::path::Path) -> bool {
    if hud_lock()
        .preview
        .as_ref()
        .is_some_and(|output| output.temp_path == requested)
    {
        return true;
    }
    if session::with_recording(app, |recording| {
        recording
            .finished_output()
            .is_some_and(|output| output.temp_path == requested)
    })
    .unwrap_or(false)
    {
        return true;
    }
    save::pending_recordings()
        .iter()
        .any(|output| output.temp_path == requested)
}

/// 保存已经停下来的预览。取消对话框不删除临时文件,保存目录仍没有成品。
#[tauri::command]
pub async fn save_recording_preview(app: AppHandle) -> RecordingStopOutcome {
    let Some(output) = take_preview_output(&app) else {
        return RecordingStopOutcome::Empty;
    };
    let parent = app.get_webview_window(CONTROL);
    let result = crate::record::save_recording_with_dialog(&app, parent.as_ref(), &output).await;
    match result {
        Ok(result) if result.saved => {
            let name = result
                .path
                .as_deref()
                .and_then(|path| std::path::Path::new(path).file_name())
                .and_then(|name| name.to_str())
                .unwrap_or("cropmark")
                .to_string();
            ui::show_toast_key_params(&app, "toast.saved", &[("name", &name)]);
            session::refresh_tray_menu(&app);
            if save::pending_recordings().is_empty() {
                close(&app);
            } else {
                broadcast_state(&app);
            }
            RecordingStopOutcome::Saved { name }
        }
        Ok(_) => {
            // 用户取消保存:成片仍只在临时文件里,可以继续播放或丢弃。
            present_preview(&app, output);
            RecordingStopOutcome::Cancelled
        }
        Err(message) => {
            save::keep_pending_recording(output);
            ui::show_toast(&app, &message);
            session::refresh_tray_menu(&app);
            broadcast_state(&app);
            RecordingStopOutcome::Failed {
                message,
                retryable: true,
            }
        }
    }
}

/// 丢弃这次预览:删除临时文件,保存目录里没有成品。
#[tauri::command]
pub fn discard_recording_preview(app: AppHandle) -> bool {
    let Some(output) = take_preview_output(&app) else {
        return false;
    };
    save::discard_recording(&output);
    ui::show_toast_key(&app, "toast.recording_discarded");
    session::refresh_tray_menu(&app);
    broadcast_state(&app);
    if save::pending_recordings().is_empty() {
        close(&app);
    }
    true
}

/// 按偏移读取预览临时文件的一块 base64。只能读当前预览或待处理录制。
#[tauri::command]
pub fn read_recording_preview_chunk(
    app: AppHandle,
    temp_path: String,
    offset: u64,
) -> Result<Option<String>, String> {
    let path = std::path::PathBuf::from(&temp_path);
    if !preview_path_allowed(&app, &path) {
        return Err(i18n::t("error.record.pending_missing"));
    }
    let mut file = std::fs::File::open(&path)
        .map_err(|error| i18n::tp("error.record.temp_io", &[("detail", &error.to_string())]))?;
    let length = file.metadata().map(|meta| meta.len()).unwrap_or(0);
    if offset >= length {
        return Ok(None);
    }
    let take = usize::try_from(length - offset)
        .unwrap_or(PREVIEW_CHUNK_BYTES)
        .min(PREVIEW_CHUNK_BYTES);
    use std::io::{Read, Seek, SeekFrom};
    file.seek(SeekFrom::Start(offset))
        .map_err(|error| RecordError::TempIo(error.to_string()).user_message())?;
    let mut buffer = vec![0u8; take];
    file.read_exact(&mut buffer)
        .map_err(|error| RecordError::TempIo(error.to_string()).user_message())?;
    Ok(Some(STANDARD.encode(buffer)))
}

/// 重试保存某个待处理产物:成功删除临时文件;取消/失败放回待处理列表。
#[tauri::command]
pub async fn retry_recording_save(
    app: AppHandle,
    temp_path: String,
) -> Result<RecordingStopOutcome, String> {
    let Some(output) = save::remove_pending_recording(Path::new(&temp_path)) else {
        return Err(i18n::t("error.record.pending_missing"));
    };
    if !output.temp_path.exists() {
        // 文件已不在(被手动移动/删除):登记项失效,明确说明而不是静默重开对话框。
        return Err(i18n::t("error.record.pending_missing"));
    }
    let parent = app.get_webview_window(CONTROL);
    let result = crate::record::save_recording_with_dialog(&app, parent.as_ref(), &output).await;
    match result {
        Ok(result) if result.saved => {
            let name = result
                .path
                .as_deref()
                .and_then(|path| Path::new(path).file_name())
                .and_then(|name| name.to_str())
                .unwrap_or("cropmark")
                .to_string();
            ui::show_toast_key_params(&app, "toast.saved", &[("name", &name)]);
            broadcast_state(&app);
            Ok(RecordingStopOutcome::Saved { name })
        }
        Ok(_) => {
            save::keep_pending_recording(output);
            broadcast_state(&app);
            Ok(RecordingStopOutcome::Cancelled)
        }
        Err(message) => {
            save::keep_pending_recording(output);
            ui::show_toast(&app, &message);
            broadcast_state(&app);
            Err(message)
        }
    }
}

/// 丢弃某个待处理产物:删除临时文件并从列表移除。
#[tauri::command]
pub fn discard_pending_recording(app: AppHandle, temp_path: String) -> bool {
    let Some(output) = save::remove_pending_recording(Path::new(&temp_path)) else {
        return false;
    };
    save::discard_recording(&output);
    ui::show_toast_key(&app, "toast.recording_discarded");
    broadcast_state(&app);
    true
}

/// 实时标注同步:下一帧起合并进录制画面。
#[tauri::command]
pub fn set_recording_annotations(app: AppHandle, annotations: Vec<Annotation>) -> bool {
    session::with_recording(&app, |recording| recording.set_annotations(annotations)).is_some()
}

/// 标注层初始化:当前实时标注(含选区壳上已确认的标注)。
#[tauri::command]
pub fn get_recording_annotations(app: AppHandle) -> Vec<Annotation> {
    session::with_recording(&app, |recording| recording.annotations()).unwrap_or_default()
}

/// 切换标注模式。降级平台进入时暂停录制并等待快照层显式显示;
/// 退出时恢复由绘制引起的暂停并隐藏绘制层。
#[tauri::command]
pub fn set_recording_hud_interactive(app: AppHandle, interactive: bool) -> RecordingHudState {
    let capabilities = capabilities();
    let phase = state_snapshot(&app).status.map(|status| status.phase);
    let plan = {
        let mut hud = hud_lock();
        let plan = draw_pause_plan(
            capabilities.live_overlay,
            interactive,
            phase,
            hud.paused_for_draw,
        );
        if plan.pause {
            hud.paused_for_draw = true;
        }
        if plan.resume {
            hud.paused_for_draw = false;
        }
        hud.interactive = interactive;
        plan
    };
    if plan.pause {
        session::with_recording(&app, |recording| {
            let _ = recording.pause();
        });
    }
    if plan.resume {
        session::with_recording(&app, |recording| {
            let _ = recording.resume();
        });
    }
    if let Some(overlay) = app.get_webview_window(OVERLAY) {
        // R4/R5:就绪态未标注时 overlay 保持可命中(拖框移动);标注模式
        // 本来就要接收输入,录制中退出标注后才回到穿透。
        let ready_move = matches!(state_phase(&app), Some(RecordingPhase::Ready));
        let _ = overlay.set_ignore_cursor_events(!interactive && !ready_move);
        if interactive {
            // 降级平台由快照就绪后的 `set_recording_hud_overlay_visible` 显示,
            // 避免不透明绘制层先盖住屏幕再加载底图。
            if capabilities.live_overlay {
                let _ = overlay.show();
            }
            let _ = overlay.set_focus();
        } else if !capabilities.live_overlay {
            // 实时平台退出标注模式后保留绘制层:已放置标注继续可见。
            let _ = overlay.hide();
        }
    }
    let state = state_snapshot(&app);
    broadcast_state(&app);
    state
}

/// 绘制层显式显示/隐藏(降级平台快照底图就绪后调用)。
#[tauri::command]
pub fn set_recording_hud_overlay_visible(app: AppHandle, visible: bool) {
    if let Some(overlay) = app.get_webview_window(OVERLAY) {
        if visible {
            let _ = overlay.show();
        } else {
            let _ = overlay.hide();
        }
    }
}

/// 控制条逻辑尺寸。宽度保持 [`CONTROL_WIDTH`];高度跟随内容测量值,
/// 不小于紧凑态,也不超过展开上限。非有限测量值回落到紧凑态。
pub(crate) fn control_window_size(content_height: f64) -> LogicalSize<f64> {
    LogicalSize {
        width: CONTROL_WIDTH,
        height: control_window_height(content_height),
    }
}

/// 控制条按内容增高(换行、说明或待保存列表)。`content_height` 为前端量到的
/// 逻辑像素高度;缺省时仍按展开标志在紧凑态与展开上限之间二选一。
#[tauri::command]
pub fn set_recording_hud_expanded(app: AppHandle, expanded: bool, content_height: Option<f64>) {
    let context = {
        let hud = hud_lock();
        hud.region.zip(hud.monitor.clone())
    };
    let Some((region, monitor)) = context else {
        return;
    };
    let Some(control) = app.get_webview_window(CONTROL) else {
        return;
    };
    let requested = content_height
        .filter(|height| height.is_finite())
        .unwrap_or(if expanded {
            CONTROL_HEIGHT_EXPANDED
        } else {
            CONTROL_HEIGHT
        });
    place_control(&control, region, &monitor, control_window_size(requested));
    // 增高后控制条可能从区域外回到内侧底边,标注层要按新矩形重新避让。
    broadcast_state(&app);
}

/// R4/R5 拖框入口:就绪态接受移动与缩放(宽高经钳制到合法范围),
/// 录制中只接受移动(宽高沿用现有框,缩放被忽略——编码器宽高建构期定死)。
/// 其它阶段拒绝。成功后写会话槽位并重放 chrome;输入带显示器内钳制,
/// 因此不会产生越界 crop。
#[tauri::command]
pub fn update_recording_region(app: AppHandle, x: i32, y: i32, width: i32, height: i32) -> bool {
    let Some(monitor) = hud_lock().monitor.clone() else {
        return false;
    };
    let Some((phase, display, format, locked)) = session::with_recording(&app, |recording| {
        let status = recording.status();
        (
            status.phase,
            recording.display_region(),
            status.format,
            recording.capture_region(),
        )
    }) else {
        return false;
    };
    let spec = chrome_spec_for(&monitor, format);
    // 录制/暂停:宽高沿用现有框——编码器建构期定死,前端缩放句柄
    // 按平移提交时直接丢弃宽高分量;就绪/倒计时可改宽高。
    let target = match phase {
        RecordingPhase::Ready | RecordingPhase::Countdown => RegionTarget {
            x,
            y,
            width,
            height,
        },
        RecordingPhase::Recording | RecordingPhase::Paused => RegionTarget {
            x,
            y,
            width: display.width as i32,
            height: display.height as i32,
        },
        _ => return false,
    };
    let Some(clamped) = clamp_region_target(target, &monitor, format) else {
        return false;
    };
    if clamped == display {
        return true;
    }
    // 就绪态缩放可能让确认矩形在 chrome 让位后过小(例如竖着拉高控制条
    // 让位宽度不足):压缩回上一个可规划成功的尺寸,而不是整块拒绝。
    let mut plan = plan_recording_chrome(clamped, &monitor, spec);
    let mut candidate = clamped;
    if plan.is_none() && clamped.width > display.width && clamped.height > display.height {
        // 同时放大两个方向失败:退回只沿拖动方向扩展(单边放大更容易成功)。
        let narrow = clamp_region_target(
            RegionTarget {
                x: target.x,
                y: target.y,
                width: target.width.min(display.width as i32),
                height: target.height.min(display.height as i32),
            },
            &monitor,
            format,
        );
        if let Some(fallback) = narrow {
            if let Some(trial) = plan_recording_chrome(fallback, &monitor, spec) {
                candidate = fallback;
                plan = Some(trial);
            }
        }
    }
    let Some(plan) = plan else {
        return false;
    };
    // 录制中槽位捕获矩形的宽高必须是编码器锁死的尺寸——重放出的 plan
    // 可能因边框让位差异给出新宽高,但 worker 在编码器打开后只取原点。
    // 显式保持编码器矩形宽高,避免 status 宽高与成片不一致。
    let slot_capture = if matches!(phase, RecordingPhase::Recording | RecordingPhase::Paused) {
        RecordRegion::new(plan.capture.x, plan.capture.y, locked.width, locked.height)
    } else {
        plan.capture
    };
    if session::with_recording(&app, |recording| {
        recording.update_region(candidate, slot_capture);
    })
    .is_none()
    {
        return false;
    }
    replay_chrome(&app, candidate, &monitor, &plan);
    true
}

/// 收起 HUD(控制条「关闭」)。
#[tauri::command]
pub fn close_recording_hud(app: AppHandle) {
    close(&app);
}

/// 定格快照:显式绘制模式的底图;透明实时平台用作马赛克/模糊的预览底图。
#[tauri::command]
pub async fn get_recording_hud_snapshot(_app: AppHandle) -> Result<HudSnapshot, String> {
    let context = {
        let hud = hud_lock();
        hud.region.zip(hud.monitor.clone())
    };
    let Some((region, monitor)) = context else {
        return Err(RecordError::NotRunning.user_message());
    };
    tauri::async_runtime::spawn_blocking(move || capture_snapshot(region, &monitor))
        .await
        .map_err(|_| i18n::t("error.record.thread"))?
}

/// 录制进行中控制条只能停在捕获矩形外面。外面不够时把窗口高度收到让出的带子里。
pub(crate) fn control_rect_outside_capture(
    capture: RecordRegion,
    monitor: &MonitorGeom,
    size: LogicalSize<f64>,
) -> ScreenRect {
    let scale = monitor.scale.max(f64::EPSILON);
    let mon_w = monitor.physical_width as i32;
    let mon_h = monitor.physical_height as i32;
    let cap_x = capture.x as i32;
    let cap_y = capture.y as i32;
    let cap_w = capture.width as i32;
    let cap_h = capture.height as i32;
    let margin = physical_px(CONTROL_MARGIN, scale);
    let width = physical_px(size.width, scale).min(mon_w.max(1));
    let mut height = physical_px(size.height, scale);
    let bottom_space = mon_h - (cap_y + cap_h);
    let top_space = cap_y;
    let y = if bottom_space >= height + margin {
        cap_y + cap_h + margin
    } else if top_space >= height + margin {
        cap_y - height - margin
    } else if bottom_space > margin {
        height = (bottom_space - margin).max(1);
        cap_y + cap_h + margin
    } else if top_space > margin {
        height = (top_space - margin).max(1);
        cap_y - height - margin
    } else {
        (mon_h - height).max(0)
    };
    let x = (cap_x + (cap_w - width) / 2).clamp(0, (mon_w - width).max(0));
    let y = y.clamp(0, (mon_h - height).max(0));
    ScreenRect {
        x: monitor.physical_x + x,
        y: monitor.physical_y + y,
        width,
        height,
    }
}

/// 控制条在标注层坐标系中的矩形。`prefer_outside` 与 [`place_control`] 一致时,
/// 全屏或贴住显示器上下沿会落在区域内侧底边。
pub(crate) fn control_frame_in_region(
    region: RecordRegion,
    monitor: &MonitorGeom,
    size: LogicalSize<f64>,
    prefer_outside: bool,
) -> HudControlFrame {
    let (px, py) = control_origin(region, monitor, size, prefer_outside);
    let scale = monitor.scale.max(f64::EPSILON);
    let region_left = monitor.physical_x + region.x as i32;
    let region_top = monitor.physical_y + region.y as i32;
    HudControlFrame {
        x: (px - region_left) as f64 / scale,
        y: (py - region_top) as f64 / scale,
        width: size.width,
        height: size.height,
    }
}

/// 控制条物理坐标:默认贴录制区域底边居中;无捕获排除能力时优先放到区域外
/// (区域下方,放不下则上方),避免控制条进入录制画面。
pub fn control_origin(
    region: RecordRegion,
    monitor: &MonitorGeom,
    size: LogicalSize<f64>,
    prefer_outside: bool,
) -> (i32, i32) {
    let scale = monitor.scale.max(f64::EPSILON);
    let width = ((size.width * scale).round() as i32).max(1);
    let height = ((size.height * scale).round() as i32).max(1);
    let margin = ((CONTROL_MARGIN * scale).round() as i32).max(1);
    let region_left = monitor.physical_x + region.x as i32;
    let region_top = monitor.physical_y + region.y as i32;
    let region_bottom = region_top + region.height as i32;
    let monitor_right = monitor.physical_x + monitor.physical_width as i32;
    let monitor_bottom = monitor.physical_y + monitor.physical_height as i32;

    let mut x = region_left + (region.width as i32 - width) / 2;
    let mut y = region_bottom - height - margin;
    if prefer_outside {
        let below = region_bottom + margin;
        let above = region_top - height - margin;
        if below + height <= monitor_bottom {
            y = below;
        } else if above >= monitor.physical_y {
            y = above;
        }
    }
    x = x.clamp(
        monitor.physical_x,
        (monitor_right - width).max(monitor.physical_x),
    );
    y = y.clamp(
        monitor.physical_y,
        (monitor_bottom - height).max(monitor.physical_y),
    );
    (x, y)
}
