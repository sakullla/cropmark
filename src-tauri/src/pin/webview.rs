//! 迁移期 Tauri 适配器:贴图窗口、命令、持久化后台线程与提示。
//!
//! 贴图状态、几何/变换、分组与磁盘格式都在父模块完成;这里只负责
//! WebView 窗口、按 label 的事件、主线程/阻塞线程与平台显示器查询。
//! native 宿主实现自己的贴图窗口后删除本文件。

use serde::Serialize;
use tauri::{
    AppHandle, Emitter, LogicalPosition, LogicalSize, Manager, WebviewUrl, WebviewWindow,
    WebviewWindowBuilder,
};

use std::sync::atomic::Ordering;

use crate::annotate::{rasterize, Annotation};
use crate::capture::buffer::{decode_png, encode_png};
use crate::capture::session;
use crate::i18n;
use crate::pin_store::{self, PinRecord};
use crate::settings;

use super::*;

fn window_for(app: &AppHandle, label: &str) -> Result<WebviewWindow, String> {
    app.get_webview_window(label)
        .ok_or_else(|| i18n::t("error.pin.window_closed"))
}

/// 当前显示器工作区(逻辑坐标),与 `pointer_work_area` 同一换算规则。
fn monitor_areas(app: &AppHandle) -> Vec<LogicalRect> {
    let Ok(monitors) = app.available_monitors() else {
        return Vec::new();
    };
    monitors
        .iter()
        .map(|monitor| {
            let scale = monitor.scale_factor().max(f64::EPSILON);
            let area = monitor.work_area();
            (
                area.position.x as f64 / scale,
                area.position.y as f64 / scale,
                area.size.width as f64 / scale,
                area.size.height as f64 / scale,
            )
        })
        .collect()
}

/// 光标逻辑坐标与光标所在显示器的工作区(逻辑)。
fn pointer_work_area(app: &AppHandle) -> (Option<LogicalPoint>, Option<LogicalRect>) {
    let Some(cursor) = app.cursor_position().ok() else {
        return (None, None);
    };
    let Some(monitor) = app
        .monitor_from_point(cursor.x, cursor.y)
        .ok()
        .flatten()
        .or_else(|| app.primary_monitor().ok().flatten())
    else {
        return (None, None);
    };
    let scale = monitor.scale_factor().max(f64::EPSILON);
    let origin = monitor.position();
    let area = monitor.work_area();
    let work = (
        area.position.x as f64 / scale,
        area.position.y as f64 / scale,
        area.size.width as f64 / scale,
        area.size.height as f64 / scale,
    );
    // 光标按「显示器物理原点→逻辑」换算,再叠加工作区逻辑原点。
    let cursor_logical = (
        work.0 + (cursor.x - origin.x as f64) / scale,
        work.1 + (cursor.y - origin.y as f64) / scale,
    );
    (Some(cursor_logical), Some(work))
}

fn park_pin_window(window: &WebviewWindow) {
    // GTK 窗未 realize 时 tao 会对 GdkWindow unwrap 崩掉。
    #[cfg(not(target_os = "linux"))]
    let _ = window.set_ignore_cursor_events(true);
    let _ = window.set_always_on_top(false);
    let _ = window.hide();
    let _ = window.set_size(tauri::Size::Logical(tauri::LogicalSize {
        width: 1.0,
        height: 1.0,
    }));
    let _ = window.set_position(tauri::Position::Logical(tauri::LogicalPosition {
        x: -32000.0,
        y: -32000.0,
    }));
}

fn ensure_pin_window(app: &AppHandle, slot: usize) -> Result<WebviewWindow, String> {
    let label = slot_label(slot);
    if let Some(window) = app.get_webview_window(&label) {
        return Ok(window);
    }
    let window =
        WebviewWindowBuilder::new(app, label, WebviewUrl::App("index.html?view=pin".into()))
            .title("Cropmark")
            .decorations(false)
            .shadow(true)
            .skip_taskbar(true)
            .resizable(false)
            .maximizable(false)
            .minimizable(false)
            .always_on_top(false)
            .visible(false)
            .inner_size(1.0, 1.0)
            .build()
            .map_err(|error| {
                i18n::tp("error.pin.window_create", &[("error", &error.to_string())])
            })?;
    park_pin_window(&window);
    Ok(window)
}

/// 启动期预建空闲贴图窗,让第一次选区贴图不必现拉 WebView2。
pub fn precreate(app: &AppHandle) {
    for slot in 0..PIN_PRECREATE {
        if let Err(error) = ensure_pin_window(app, slot) {
            eprintln!("Cropmark: 预创建贴图窗口失败 slot={slot}: {error}");
        }
    }
}

/// 打开一张贴图:按 STORE 占用轮转空闲槽;窗口尽量复用预建/已关闭的 webview。
/// 源图与状态存入 STORE,前端经 `pin-reload` 再拉 `get_pin_image`/`get_pin_state`。
pub fn open_pin(
    app: &AppHandle,
    frame: Frame,
    logical_width: f64,
    logical_height: f64,
) -> Result<WebviewWindow, String> {
    open_pin_with_text(app, frame, logical_width, logical_height, None)
}

/// R8:带原文的文本贴图入口;`text` 只影响复制回剪贴板的内容,图像仍是渲染结果。
pub fn open_pin_with_text(
    app: &AppHandle,
    frame: Frame,
    logical_width: f64,
    logical_height: f64,
    text: Option<String>,
) -> Result<WebviewWindow, String> {
    let cursor = NEXT_SLOT.load(Ordering::SeqCst);
    let slot =
        with_store(|slots| pick_slot(cursor, |slot| slots[slot].is_some())).ok_or_else(|| {
            log::warn!("pin create failed kind=full");
            pin_full_message()
        })?;
    NEXT_SLOT.store((slot + 1) % PIN_MAX, Ordering::SeqCst);

    let (cursor_pos, work) = pointer_work_area(app);
    let (width, height) = (logical_width.max(1.0), logical_height.max(1.0));
    let (x, y) = pin_origin(cursor_pos, work, width, height);
    let (pixel_w, pixel_h) = (frame.width, frame.height);

    with_store(|slots| {
        let mut entry = PinEntry::new(next_token('p'), frame, width, height, (x, y));
        entry.text = text;
        slots[slot] = Some(entry);
    });
    let pin_id =
        with_store(|slots| slots[slot].as_ref().map(|entry| entry.id.clone())).unwrap_or_default();
    let window = match ensure_pin_window(app, slot) {
        Ok(window) => window,
        Err(error) => {
            log::warn!("pin create failed id={pin_id} kind=window");
            with_store(|slots| slots[slot] = None);
            return Err(error);
        }
    };
    // 先定位再显示,避免窗口在左上角闪现后再跳到光标附近。
    let _ = window.set_position(LogicalPosition { x, y });
    let _ = window.set_size(LogicalSize { width, height });
    let _ = window.set_ignore_cursor_events(false);
    let _ = window.set_always_on_top(true);
    emit_pin(app, window.label(), "pin-reload", ());
    let _ = window.show();
    let _ = window.unminimize();
    let _ = window.set_focus();
    schedule_persist(app);
    ensure_monitor_watcher(app);
    log::info!("pin created id={pin_id} size={pixel_w}x{pixel_h}");
    Ok(window)
}

/// 截取开始:贴图不要盖在原生选区上面,否则看起来像「选区出不来」。
pub fn lower_for_capture(app: &AppHandle) {
    for slot in 0..PIN_MAX {
        if let Some(window) = app.get_webview_window(&slot_label(slot)) {
            let _ = window.set_always_on_top(false);
        }
    }
}

/// 截取结束:把仍在用的贴图重新置顶。
pub fn restore_after_capture(app: &AppHandle) {
    for slot in 0..PIN_MAX {
        let in_use = with_store(|slots| slots[slot].is_some());
        if !in_use {
            continue;
        }
        if let Some(window) = app.get_webview_window(&slot_label(slot)) {
            if window.is_visible().unwrap_or(false) {
                let _ = window.set_always_on_top(true);
            }
        }
    }
}

/// 从已存 PNG(历史记录等外部入口)打开贴图:按工作区适配窗口逻辑尺寸,
/// 复用与预览贴图相同的 `pin_logical_size` 规则;解码后的 RGBA 存入 STORE。
pub fn open_pin_from_frame(
    app: &AppHandle,
    png: Vec<u8>,
    width: u32,
    height: u32,
    scale: f64,
) -> Result<(), String> {
    let mut frame = decode_png(&png).map_err(fail)?;
    // 索引尺寸只作核对;两者不一致(外部改动文件等)时以 PNG 实际为准,
    // 避免窗口基准与图像比例错位。
    if frame.width != width.max(1) || frame.height != height.max(1) {
        eprintln!(
            "Cropmark: 历史贴图尺寸 {}x{} 与索引 {width}x{height} 不一致，按文件尺寸显示。",
            frame.width, frame.height
        );
    }
    frame.scale = scale;
    let (_, work) = pointer_work_area(app);
    let (work_w, work_h) = work.map(|(.., w, h)| (w, h)).unwrap_or((1920.0, 1080.0));
    let (logical_w, logical_h) = pin_logical_size(frame.width, frame.height, scale, work_w, work_h);
    open_pin(app, frame, logical_w, logical_h).map(|_| ())
}

/// 从会话保留帧(预览帧或 Quiet TTL 帧)合成帧与窗口尺寸;不含建窗。
fn prepare_pin(app: &AppHandle, annotations: &[Annotation]) -> Result<PreparedPin, String> {
    let frame = session::current_preview_frame(app).map_err(fail)?;
    let rendered = if annotations.is_empty() {
        frame
    } else {
        rasterize(&frame, annotations).map_err(fail)?
    };
    let (_, work) = pointer_work_area(app);
    let (work_w, work_h) = work.map(|(.., w, h)| (w, h)).unwrap_or((1920.0, 1080.0));
    let (width, height) = pin_logical_size(
        rendered.width,
        rendered.height,
        rendered.scale,
        work_w,
        work_h,
    );
    Ok(PreparedPin {
        frame: rendered,
        width,
        height,
    })
}

/// 预览工具条「贴图」:必须是 async。Windows 上同步 command 占主线程,
/// WebviewWindowBuilder::build 要泵 WebView2 消息,会和 invoke 死锁,
/// 预览停在「正在贴图…」且整个 UI 卡死。
#[tauri::command]
pub async fn pin_current(app: AppHandle, annotations: Vec<Annotation>) -> Result<(), String> {
    let prepared = tauri::async_runtime::spawn_blocking({
        let app = app.clone();
        move || prepare_pin(&app, &annotations)
    })
    .await
    .map_err(|_| i18n::t("error.pin.thread_pin"))??;
    open_pin(&app, prepared.frame, prepared.width, prepared.height).map(|_| ())
}

/// Quiet Pin 动作入口(选区操作条 Pin:不经前端、不带标注)。
/// 供 capture 动作分发接线(capture/mod.rs `run_quiet_action` 的 Pin 分支,
/// 归 shell-wiring 任务):成功无提示(贴图窗即反馈),失败走 toast。
#[allow(dead_code)]
pub fn pin_retained(app: &AppHandle) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        if let Err(message) = pin_current(app.clone(), Vec::new()).await {
            let toast = quiet_pin_toast(&message);
            crate::capture::ui::show_toast(&app, &toast);
        }
    });
}

/// 贴图内容按指针所在显示器的缩放因子排版,窗口逻辑尺寸与文字视觉大小
/// 在各 DPI 下保持一致;无光标/显示器信息时退回主显示器,再退回 1x。
fn pointer_scale(app: &AppHandle) -> f64 {
    let monitor = app
        .cursor_position()
        .ok()
        .and_then(|cursor| app.monitor_from_point(cursor.x, cursor.y).ok().flatten())
        .or_else(|| app.primary_monitor().ok().flatten());
    monitor
        .map(|monitor| monitor.scale_factor().max(f64::EPSILON))
        .unwrap_or(1.0)
}

/// R8 入口:从剪贴板创建贴图。R9 去门控常开,入口与快捷键始终生效;
/// 读取/排版在阻塞线程完成,建窗与预览贴图走同一条异步路径;失败/空内容
/// 只提示不建窗。
pub fn pin_from_clipboard(app: &AppHandle) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let scale = pointer_scale(&app);
        let prepared = match tauri::async_runtime::spawn_blocking(move || {
            prepare_clipboard_pin(scale)
        })
        .await
        {
            Ok(result) => result,
            Err(_) => Err(pin_retry_message()),
        };
        match prepared {
            Ok(prepared) => create_clipboard_pin(&app, prepared),
            Err(message) => crate::capture::ui::show_toast(&app, &message),
        }
    });
}

fn create_clipboard_pin(app: &AppHandle, prepared: ClipboardPinPrepare) {
    let (_, work) = pointer_work_area(app);
    let (work_w, work_h) = work.map(|(.., w, h)| (w, h)).unwrap_or((1920.0, 1080.0));
    let (width, height) = pin_logical_size(
        prepared.frame.width,
        prepared.frame.height,
        prepared.frame.scale,
        work_w,
        work_h,
    );
    match open_pin_with_text(app, prepared.frame, width, height, prepared.text) {
        Ok(_) => {
            if prepared.truncated {
                crate::capture::ui::show_toast_key_params(
                    app,
                    "clipboard.hint.truncated",
                    &[(
                        "lines",
                        &crate::clipboard::text_render::MAX_LINES.to_string(),
                    )],
                );
            }
        }
        Err(message) => crate::capture::ui::show_toast(app, &message),
    }
}

fn schedule_persist(app: &AppHandle) {
    let (lock, cv) = persist_slot();
    {
        let mut state = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        state.dirty = true;
        if state.worker {
            cv.notify_all();
            return;
        }
        state.worker = true;
        cv.notify_all();
    }
    let app = app.clone();
    std::thread::spawn(move || persist_worker(app));
}

/// 防抖写盘:静默 `PERSIST_DEBOUNCE` 后落盘;期间再有变更则重新计时。
fn persist_worker(app: AppHandle) {
    loop {
        let (lock, cv) = persist_slot();
        let mut state = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        while !state.dirty {
            state = cv
                .wait(state)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        }
        state.dirty = false;
        drop(state);
        std::thread::sleep(PERSIST_DEBOUNCE);
        let dirty_again = {
            let state = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            state.dirty
        };
        if dirty_again {
            continue;
        }
        {
            let mut state = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            state.worker = false;
        }
        persist_now(&app);
        break;
    }
}

/// 立即落盘:退出前调用,避免防抖窗口内的几何/变换变化丢失。
/// 后台防抖入口在退出后不再落盘,防止清空内存后把空索引写回。
fn persist_now(app: &AppHandle) {
    if EXITING.load(Ordering::SeqCst) {
        return;
    }
    write_snapshot(app);
}

fn write_snapshot(app: &AppHandle) {
    let dir = pin_store::dir();
    // 索引与内存状态在同一把锁下快照,避免与「关闭删除」交错写回旧记录。
    let _io = pin_store::io_lock();
    let records = snapshot_records();
    let mut contents = Vec::new();
    let mut written = Vec::new();
    for item in snapshot_pending_content() {
        let encoded = match item.text.as_deref() {
            Some(text) => crate::clipboard::text_render::encode_png_with_text(&item.frame, text),
            None => encode_png(&item.frame),
        };
        match encoded {
            Ok(png) => {
                contents.push((item.id.clone(), png));
                written.push((item.id, item.seq));
            }
            Err(error) => eprintln!(
                "Cropmark: 贴图内容编码失败 id={}:{}",
                item.id,
                error.user_message()
            ),
        }
    }
    match pin_store::persist_to_dir(&dir, &records, &contents) {
        Ok(()) => mark_persisted(&written),
        Err(error) => {
            eprintln!("Cropmark: 贴图状态写入失败:{error}");
            crate::capture::ui::show_toast_key(app, "toast.pin_persist_failed");
        }
    }
}

/// 关闭即从存储删除:移除内容 PNG 并重写索引,索引里不再出现的贴图不会
/// 因下次恢复而重现;写盘失败只记录,内存关闭语义不受影响。R9 去门控后
/// 持久化常开,索引按当前快照重写。
fn delete_entries(app: &AppHandle, ids: &[String]) {
    if ids.is_empty() {
        return;
    }
    let dir = pin_store::dir();
    let _io = pin_store::io_lock();
    for id in ids {
        pin_store::remove_files(&dir, id);
    }
    let records = snapshot_records();
    if let Err(error) = pin_store::write_index_to_dir(&dir, &records) {
        eprintln!("Cropmark: 贴图索引更新失败:{error}");
        crate::capture::ui::show_toast_key(app, "toast.pin_index_failed");
    }
}

/// 启动恢复(ADR-6/R9):仅「重启后恢复」普通选项开启时恢复;位置按当前
/// 显示器可见区域钳制;内容缺失或超出槽位上限的记录从索引剔除;已关闭的
/// 贴图早已从索引删除,不会重现。恢复关闭时保留存储但不恢复:
/// 「重启后恢复」只控制恢复行为,不删除已打开贴图的数据。
pub fn restore_persisted(app: &AppHandle) {
    if !settings::current_pin(app).restore {
        log::debug!("pin restore skipped kind=disabled");
        return;
    }
    let dir = pin_store::dir();
    let records = pin_store::load_from_dir(&dir);
    if records.is_empty() {
        return;
    }
    let areas = monitor_areas(app);
    let mut kept: Vec<PinRecord> = Vec::new();
    let mut cursor = NEXT_SLOT.load(Ordering::SeqCst);
    for record in records {
        if kept.len() >= PIN_MAX {
            break;
        }
        let Some(frame) = pin_store::read_frame_from_dir(&dir, &record) else {
            log::warn!("pin restore skipped id={} kind=missing", record.id);
            eprintln!("Cropmark: 贴图内容缺失，跳过恢复 {}", record.id);
            continue;
        };
        // R8:文本贴图的原文随 PNG 元数据恢复,复制语义与本次会话一致。
        let text = std::fs::read(dir.join(record.file_name()))
            .ok()
            .and_then(|bytes| crate::clipboard::text_render::extract_text(&bytes));
        let Some(slot) = with_store(|slots| pick_slot(cursor, |slot| slots[slot].is_some())) else {
            break;
        };
        cursor = (slot + 1) % PIN_MAX;
        let logical =
            rotated_logical_size(frame.width, frame.height, record.scale, record.rotation);
        let size = sanitize_window_size(record.width, record.height, logical);
        let position = clamp_pin_position((record.x, record.y), size, &areas);
        with_store(|slots| {
            let mut entry = PinEntry::new(record.id.clone(), frame, logical.0, logical.1, position);
            entry.window_width = size.0;
            entry.window_height = size.1;
            entry.rotation = record.rotation;
            entry.flip_h = record.flip_h;
            entry.flip_v = record.flip_v;
            entry.opacity = record.opacity;
            entry.group = record.group.clone();
            entry.text = text;
            // 内容直接来自磁盘,无需再写一次 PNG。
            entry.persisted_seq = entry.content_seq;
            slots[slot] = Some(entry);
        });
        let window = match ensure_pin_window(app, slot) {
            Ok(window) => window,
            Err(error) => {
                log::warn!("pin restore failed id={} kind=window", record.id);
                eprintln!("Cropmark: 恢复贴图窗口失败:{error}");
                with_store(|slots| slots[slot] = None);
                continue;
            }
        };
        let _ = window.set_position(LogicalPosition {
            x: position.0,
            y: position.1,
        });
        let _ = window.set_size(LogicalSize {
            width: size.0,
            height: size.1,
        });
        let _ = window.set_ignore_cursor_events(false);
        let _ = window.set_always_on_top(true);
        emit_pin(app, window.label(), "pin-reload", ());
        let _ = window.show();
        kept.push(PinRecord {
            x: position.0,
            y: position.1,
            width: size.0,
            height: size.1,
            ..record
        });
    }
    NEXT_SLOT.store(cursor, Ordering::SeqCst);
    let _io = pin_store::io_lock();
    if let Err(error) = pin_store::write_index_to_dir(&dir, &kept) {
        eprintln!("Cropmark: 贴图索引更新失败:{error}");
    }
    if !kept.is_empty() {
        ensure_monitor_watcher(app);
    }
    log::info!("pin restore count={}", kept.len());
}

/// 有贴图时按固定间隔检查显示器布局;签名变化(分辨率/数量)才钳制一次,
/// 不干扰用户把贴图主动拖到屏幕边缘。贴图全部关闭后线程自行退出。
fn ensure_monitor_watcher(app: &AppHandle) {
    if WATCHER_RUNNING.swap(true, Ordering::SeqCst) {
        return;
    }
    let areas = monitor_areas(app);
    if !areas.is_empty() {
        let mut signature = MONITOR_SIGNATURE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *signature = Some(monitor_signature(&areas));
    }
    let app = app.clone();
    std::thread::spawn(move || loop {
        std::thread::sleep(MONITOR_WATCH_INTERVAL);
        if !has_live_pins() {
            WATCHER_RUNNING.store(false, Ordering::SeqCst);
            // 退出窗口期内若有新贴图入库,重启监视,避免漏掉布局变化。
            if has_live_pins() {
                ensure_monitor_watcher(&app);
            }
            break;
        }
        let task = app.clone();
        let _ = app.run_on_main_thread(move || watch_monitors(&task));
    });
}

fn watch_monitors(app: &AppHandle) {
    let areas = monitor_areas(app);
    if areas.is_empty() {
        return;
    }
    let changed = {
        let mut signature = MONITOR_SIGNATURE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let next = monitor_signature(&areas);
        if signature.as_deref() == Some(next.as_str()) {
            false
        } else {
            *signature = Some(next);
            true
        }
    };
    if changed {
        clamp_all_pins(app);
    }
}

/// 把所有越界贴图钳回当前显示器可见区域;已在可见区的不动。
fn clamp_all_pins(app: &AppHandle) {
    let areas = monitor_areas(app);
    if areas.is_empty() {
        return;
    }
    let mut updates: Vec<(usize, LogicalPoint)> = Vec::new();
    with_store(|slots| {
        for (slot, entry) in slots.iter_mut().enumerate() {
            let Some(entry) = entry else {
                continue;
            };
            let clamped = clamp_pin_position(
                entry.position,
                (entry.window_width, entry.window_height),
                &areas,
            );
            if (clamped.0 - entry.position.0).abs() < MOVE_EPSILON
                && (clamped.1 - entry.position.1).abs() < MOVE_EPSILON
            {
                continue;
            }
            entry.position = clamped;
            updates.push((slot, clamped));
        }
    });
    if updates.is_empty() {
        return;
    }
    for (slot, position) in &updates {
        if let Some(window) = app.get_webview_window(&slot_label(*slot)) {
            let _ = window.set_position(LogicalPosition {
                x: position.0,
                y: position.1,
            });
        }
    }
    schedule_persist(app);
}

/// DPI/缩放变化时立即钳制单张贴图(lib.rs 的窗口事件接线)。
pub fn clamp_pin_label(app: &AppHandle, label: &str) {
    let areas = monitor_areas(app);
    if areas.is_empty() {
        return;
    }
    let Some((slot, position, size)) = with_store(|slots| {
        let slot = slot_from_label(label)?;
        let entry = slots[slot].as_ref()?;
        Some((
            slot,
            entry.position,
            (entry.window_width, entry.window_height),
        ))
    }) else {
        return;
    };
    let clamped = clamp_pin_position(position, size, &areas);
    if (clamped.0 - position.0).abs() < MOVE_EPSILON
        && (clamped.1 - position.1).abs() < MOVE_EPSILON
    {
        return;
    }
    with_store(|slots| {
        if let Some(entry) = slots[slot].as_mut() {
            entry.position = clamped;
        }
    });
    if let Some(window) = app.get_webview_window(label) {
        let _ = window.set_position(LogicalPosition {
            x: clamped.0,
            y: clamped.1,
        });
    }
    schedule_persist(app);
}

/// 贴图事件只发给目标 label。`Emitter::emit` 会送到全部 webview;
/// 窗口不存在时忽略,不退回广播。
fn emit_pin<S: Serialize + Clone>(app: &AppHandle, label: &str, event: &str, payload: S) {
    if app.get_webview_window(label).is_none() {
        log::debug!("pin event dropped label={label} event={event} kind=window_missing");
        return;
    }
    let _ = app.emit_to(label, event, payload);
}

fn emit_reload(app: &AppHandle, label: &str) {
    emit_pin(app, label, "pin-reload", ());
}

/// 逐槽同步状态(编组/穿透/几何):每个槽位只发给自己的窗口,不重拉图像。
fn broadcast_state(app: &AppHandle) {
    let labels = with_store(|slots| occupied_state_labels(slots));
    for label in labels {
        let Some(state) = state_snapshot_for(&label) else {
            continue;
        };
        emit_pin(app, &label, "pin-state", state);
    }
}

/// 读取本窗口源图按当前变换处理后的 PNG:画面、复制、保存共用同一变换。
/// 打开/旋转/翻转都会触发重拉;整帧克隆/变换与编码放到阻塞线程(与
/// `copy_pin` 同一管线),主线程不参与像素工作。
#[tauri::command]
pub async fn get_pin_image(app: AppHandle, label: String) -> Result<tauri::ipc::Response, String> {
    tauri::async_runtime::spawn_blocking(move || {
        if app.get_webview_window(&label).is_none() {
            return Err(i18n::t("error.pin.window_closed"));
        }
        let entry = entry_snapshot(&label)?;
        let png = encode_png(&transformed_frame(&entry)).map_err(fail)?;
        Ok(tauri::ipc::Response::new(png))
    })
    .await
    .map_err(|_| i18n::t("error.pin.failed"))?
}

#[tauri::command]
pub fn get_pin_state(app: AppHandle, label: String) -> Result<PinState, String> {
    window_for(&app, &label)?;
    state_for(&label)
}

#[tauri::command]
pub fn get_pin_options(app: AppHandle) -> PinOptions {
    let supported = click_through_supported();
    let tray = tray_available(&app);
    let reason = if !supported {
        Some(i18n::t("pin.click_through.unsupported"))
    } else if !tray {
        Some(i18n::t("pin.click_through.no_tray"))
    } else {
        None
    };
    PinOptions {
        // R9:贴图增强去门控常开,增强动作入口固定可用。
        enhance: true,
        restore: settings::current_pin(&app).restore,
        click_through_supported: supported,
        click_through_reason: reason,
        tray_available: tray,
    }
}

/// 顺时针旋转 90°:状态与窗口尺寸同步换向,画面经 `pin-reload` 重拉。
#[tauri::command]
pub fn rotate_pin(app: AppHandle, label: String) -> Result<PinState, String> {
    let window = window_for(&app, &label)?;
    let (position, size) = with_entry(&label, |entry| {
        let (position, size) =
            rotated_geometry(entry.position, (entry.window_width, entry.window_height));
        entry.rotation = (entry.rotation + 90) % 360;
        std::mem::swap(&mut entry.logical_width, &mut entry.logical_height);
        entry.position = position;
        entry.window_width = size.0;
        entry.window_height = size.1;
        (position, size)
    })?;
    let _ = window.set_position(LogicalPosition {
        x: position.0,
        y: position.1,
    });
    let _ = window.set_size(LogicalSize {
        width: size.0,
        height: size.1,
    });
    schedule_persist(&app);
    emit_reload(&app, &label);
    state_for(&label)
}

/// 水平/垂直翻转:画面、复制与保存都走同一变换。
#[tauri::command]
pub fn flip_pin(app: AppHandle, label: String, axis: String) -> Result<PinState, String> {
    let horizontal = match axis.as_str() {
        "horizontal" | "h" => true,
        "vertical" | "v" => false,
        _ => return Err(i18n::t("pin.error.flip")),
    };
    window_for(&app, &label)?;
    with_entry(&label, |entry| {
        if horizontal {
            entry.flip_h = !entry.flip_h;
        } else {
            entry.flip_v = !entry.flip_v;
        }
    })?;
    schedule_persist(&app);
    emit_reload(&app, &label);
    state_for(&label)
}

#[tauri::command]
pub fn set_pin_opacity(app: AppHandle, label: String, opacity: f64) -> Result<PinState, String> {
    window_for(&app, &label)?;
    let opacity = (opacity as f32).clamp(MIN_OPACITY, 1.0);
    with_entry(&label, |entry| entry.opacity = opacity)?;
    schedule_persist(&app);
    emit_reload(&app, &label);
    state_for(&label)
}

/// 托盘不可用时不得进入无法退出的穿透状态(退出入口在托盘菜单)。
fn tray_available(app: &AppHandle) -> bool {
    let state = app.state::<settings::SessionState>();
    let tray = state
        .tray
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    tray.available
}

/// 切换点击穿透:平台不支持或托盘不可用时拒绝并给出原因。
#[tauri::command]
pub fn set_pin_click_through(
    app: AppHandle,
    label: String,
    enabled: bool,
) -> Result<PinState, String> {
    if enabled && !click_through_supported() {
        return Err(i18n::t("pin.click_through.unsupported"));
    }
    if enabled && !tray_available(&app) {
        return Err(i18n::t("pin.click_through.no_tray"));
    }
    let window = window_for(&app, &label)?;
    window
        .set_ignore_cursor_events(enabled)
        .map_err(|error| i18n::tp("error.pin.click_through", &[("error", &error.to_string())]))?;
    with_entry(&label, |entry| entry.click_through = enabled)?;
    crate::tray::refresh_menu(&app);
    state_for(&label)
}

/// 托盘「退出贴图穿透」:任一贴图穿透时必达的全局退出路径。
#[tauri::command]
pub fn exit_pin_click_through(app: AppHandle) {
    let mut changed = false;
    for slot in 0..PIN_MAX {
        let label = slot_label(slot);
        let was = with_store(|slots| {
            slots[slot]
                .as_mut()
                .map(|entry| std::mem::replace(&mut entry.click_through, false))
                .unwrap_or(false)
        });
        if !was {
            continue;
        }
        changed = true;
        if let Some(window) = app.get_webview_window(&label) {
            let _ = window.set_ignore_cursor_events(false);
        }
    }
    if changed {
        broadcast_state(&app);
        crate::tray::refresh_menu(&app);
    }
}

/// 编组当前全部贴图(至少两张);组 id 由后端生成并随索引持久化。
#[tauri::command]
pub fn group_all_pins(app: AppHandle) -> Result<usize, String> {
    let count = with_store(|slots| slots.iter().filter(|entry| entry.is_some()).count());
    if count < 2 {
        return Err(i18n::t("pin.error.group_need_two"));
    }
    let group = next_token('g');
    with_store(|slots| {
        for entry in slots.iter_mut().flatten() {
            entry.group = Some(group.clone());
        }
    });
    schedule_persist(&app);
    broadcast_state(&app);
    Ok(count)
}

/// 解组当前贴图;只剩单个成员的组自动消散,便于单独关闭。
#[tauri::command]
pub fn ungroup_pin(app: AppHandle, label: String) -> Result<PinState, String> {
    window_for(&app, &label)?;
    with_entry(&label, |entry| entry.group = None)?;
    normalize_groups();
    schedule_persist(&app);
    broadcast_state(&app);
    state_for(&label)
}

/// 窗口移动回执:自身是增量起点,组内其它成员同步位移;
/// 后端移动成员窗口产生的回执增量约为 0,不会递归。
#[tauri::command]
pub fn move_pin(app: AppHandle, label: String, x: f64, y: f64) -> Result<PinState, String> {
    window_for(&app, &label)?;
    if !x.is_finite() || !y.is_finite() {
        return state_for(&label);
    }
    type MovePlan = (f64, f64, Vec<usize>, (f64, f64));
    let plan = with_store(|slots| -> Result<MovePlan, String> {
        let slot = slot_from_label(&label).ok_or_else(|| i18n::t("error.pin.window_unknown"))?;
        let entry = slots[slot]
            .as_ref()
            .ok_or_else(|| i18n::t("error.pin.source_gone"))?;
        Ok((
            x - entry.position.0,
            y - entry.position.1,
            group_targets(slots, slot),
            (entry.window_width, entry.window_height),
        ))
    })?;
    let (dx, dy, targets, size) = plan;
    if dx.abs() < MOVE_EPSILON && dy.abs() < MOVE_EPSILON {
        return state_for(&label);
    }
    // 仅对大幅度的回执做陈旧位置检查(停窗回执),正常拖动不枚举显示器。
    if dx.hypot(dy) > 1000.0 && position_is_stale((x, y), size, &monitor_areas(&app)) {
        return state_for(&label);
    }
    let mut positions = Vec::new();
    with_store(|slots| {
        for &slot in &targets {
            let Some(entry) = slots[slot].as_mut() else {
                continue;
            };
            entry.position.0 += dx;
            entry.position.1 += dy;
            positions.push((slot, entry.position));
        }
    });
    for (slot, position) in positions {
        if let Some(window) = app.get_webview_window(&slot_label(slot)) {
            let _ = window.set_position(LogicalPosition {
                x: position.0,
                y: position.1,
            });
        }
    }
    schedule_persist(&app);
    state_for(&label)
}

/// 滚轮缩放:倍率在 Rust 钳制,组内成员以同一锚点等比缩放。
#[tauri::command]
pub fn zoom_pin(
    app: AppHandle,
    label: String,
    zoom_in: bool,
    anchor_x: f64,
    anchor_y: f64,
) -> Result<PinState, String> {
    window_for(&app, &label)?;
    let current = with_entry(&label, |entry| entry.zoom())?;
    let target = if zoom_in {
        current * ZOOM_STEP
    } else {
        current / ZOOM_STEP
    };
    let target = target.clamp(MIN_ZOOM, MAX_ZOOM);
    apply_scale(
        &app,
        &label,
        target / current.max(f64::EPSILON),
        (anchor_x, anchor_y),
    )
}

#[tauri::command]
pub fn reset_pin_zoom(app: AppHandle, label: String) -> Result<PinState, String> {
    window_for(&app, &label)?;
    let current = with_entry(&label, |entry| entry.zoom())?;
    let anchor = with_entry(&label, |entry| {
        (
            entry.position.0 + entry.window_width / 2.0,
            entry.position.1 + entry.window_height / 2.0,
        )
    })?;
    apply_scale(&app, &label, 1.0 / current.max(f64::EPSILON), anchor)
}

fn apply_scale(
    app: &AppHandle,
    label: &str,
    factor: f64,
    anchor: LogicalPoint,
) -> Result<PinState, String> {
    if !factor.is_finite() || factor <= 0.0 {
        return state_for(label);
    }
    let targets = with_store(|slots| -> Result<Vec<usize>, String> {
        let slot = slot_from_label(label).ok_or_else(|| i18n::t("error.pin.window_unknown"))?;
        if slots[slot].is_none() {
            return Err(i18n::t("error.pin.source_gone"));
        }
        Ok(group_targets(slots, slot))
    })?;
    let mut geometry = Vec::new();
    with_store(|slots| {
        for &slot in &targets {
            let Some(entry) = slots[slot].as_mut() else {
                continue;
            };
            let (position, size) = scaled_geometry(
                entry.position,
                (entry.window_width, entry.window_height),
                factor,
                anchor,
            );
            entry.position = position;
            entry.window_width = size.0;
            entry.window_height = size.1;
            geometry.push((slot, position, size));
        }
    });
    for (slot, position, size) in geometry {
        if let Some(window) = app.get_webview_window(&slot_label(slot)) {
            let _ = window.set_position(LogicalPosition {
                x: position.0,
                y: position.1,
            });
            let _ = window.set_size(LogicalSize {
                width: size.0,
                height: size.1,
            });
        }
    }
    schedule_persist(app);
    broadcast_state(app);
    state_for(label)
}

/// 复制当前显示内容为无损 PNG;R8 文本贴图复制回原始文本而不是渲染图像。
#[tauri::command]
pub async fn copy_pin(app: AppHandle, label: String) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking({
        let app = app.clone();
        move || {
            if app.get_webview_window(&label).is_none() {
                return Err(i18n::t("error.pin.window_closed"));
            }
            let entry = entry_snapshot(&label)?;
            if let Some(text) = entry.text.as_deref() {
                return crate::clipboard::copy_text(text).map_err(fail);
            }
            let frame = transformed_frame(&entry);
            let png = encode_png(&frame).map_err(fail)?;
            crate::clipboard::copy_frame_with_png(&frame, &png).map_err(fail)
        }
    })
    .await
    .map_err(|_| i18n::t("error.pin.thread_copy"))?
}

/// 保存当前显示内容为 PNG:一次编码写盘,不经过标注/导出管线。
#[tauri::command]
pub async fn save_pin(app: AppHandle, label: String) -> Result<PinSaveResult, String> {
    let frame = tauri::async_runtime::spawn_blocking({
        let app = app.clone();
        let label = label.clone();
        move || transformed_frame_for(&app, &label)
    })
    .await
    .map_err(|_| i18n::t("error.pin.thread_save"))??;

    let mut dialog = rfd::AsyncFileDialog::new()
        .add_filter(i18n::t("dialog.png_filter"), &["png"])
        .set_file_name(crate::export::default_pin_file_name())
        .set_title(i18n::t("dialog.save_pin_title"));
    if let Some(directory) = crate::settings::current_export(&app).existing_directory() {
        dialog = dialog.set_directory(directory);
    }
    if let Some(window) = app.get_webview_window(&label) {
        dialog = dialog.set_parent(&window);
    }
    let Some(file) = dialog.save_file().await else {
        return Ok(PinSaveResult {
            saved: false,
            path: None,
        });
    };
    let path = ensure_png_extension(file.path().to_path_buf());
    let width = frame.width;
    let height = frame.height;
    let bytes = tauri::async_runtime::spawn_blocking(move || encode_png(&frame).map_err(fail))
        .await
        .map_err(|_| i18n::t("error.pin.thread_save"))??;
    let byte_len = bytes.len();
    let path = write_pin_png(&path, &bytes)?;
    log::info!("save wrote format=png bytes={byte_len} size={width}x{height}");
    Ok(PinSaveResult {
        saved: true,
        path: Some(path.to_string_lossy().into_owned()),
    })
}

/// 当前显示内容(旋转/翻转/透明度已应用);复制/保存/再标注共用。
fn transformed_frame_for(app: &AppHandle, label: &str) -> Result<Frame, String> {
    if app.get_webview_window(label).is_none() {
        return Err(i18n::t("error.pin.window_closed"));
    }
    let entry = entry_snapshot(label)?;
    Ok(transformed_frame(&entry))
}

/// 贴图再标注(R9):把当前显示内容装入预览会话,并标记回写目标 label;
/// 确认/取消由 `update_pin_from_preview` 与预览关闭路径收尾。打开期间来源
/// 贴图取消置顶,避免盖住编辑器。
#[tauri::command]
pub async fn begin_pin_edit(app: AppHandle, label: String) -> Result<(), String> {
    let frame = tauri::async_runtime::spawn_blocking({
        let app = app.clone();
        let label = label.clone();
        move || transformed_frame_for(&app, &label)
    })
    .await
    .map_err(|_| i18n::t("error.pin.thread_pin"))??;

    let window = app.get_webview_window(&label);
    // 切换再标注目标时先把上一个来源贴图恢复置顶,避免遗留非置顶窗口。
    if let Some(previous) = session::writeback_target(&app) {
        if previous != label {
            if let Some(previous) = app.get_webview_window(&previous) {
                let _ = previous.set_always_on_top(true);
            }
        }
    }
    if let Some(window) = window.as_ref() {
        let _ = window.set_always_on_top(false);
    }
    if let Err(error) = crate::capture::open_pin_edit_preview(&app, frame, label) {
        if let Some(window) = window.as_ref() {
            let _ = window.set_always_on_top(true);
        }
        return Err(fail(error));
    }
    Ok(())
}

/// 预览侧查询当前是否处于贴图再标注模式;返回回写目标 label。
#[tauri::command]
pub fn get_pin_writeback(app: AppHandle) -> Option<String> {
    session::writeback_target(&app)
}

/// 再标注确认:把预览帧 + 标注栅格化后写回贴图源,通知贴图窗换图并关闭预览。
/// 取消(预览直接关闭)不调用本命令,贴图内容保持不变。
#[tauri::command]
pub async fn update_pin_from_preview(
    app: AppHandle,
    annotations: Vec<Annotation>,
) -> Result<(), String> {
    let Some(label) = session::writeback_target(&app) else {
        return Err(i18n::t("error.pin.not_editing"));
    };
    let frame = session::current_preview_frame(&app).map_err(fail)?;
    let rendered =
        tauri::async_runtime::spawn_blocking(move || rasterize(&frame, &annotations).map_err(fail))
            .await
            .map_err(|_| i18n::t("error.pin.thread_pin"))??;

    let slot = slot_from_label(&label).ok_or_else(|| i18n::t("error.pin.window_unknown"))?;
    let stored = with_store(|slots| {
        let Some(entry) = slots[slot].as_mut() else {
            return Err(i18n::t("error.pin.closed"));
        };
        replace_source_content(entry, rendered);
        Ok(())
    });
    stored?;
    schedule_persist(&app);

    if let Some(window) = app.get_webview_window(&label) {
        let _ = window.set_always_on_top(true);
    }
    emit_pin(&app, &label, "pin-reload", "writeback");
    session::close_preview(&app);
    Ok(())
}

/// 预览关闭/新截取开始时的贴图收尾:恢复再标注来源贴图的置顶;
/// 不改贴图内容(取消语义)。
pub fn finish_pin_edit(app: &AppHandle) {
    let Some(label) = session::writeback_target(app) else {
        return;
    };
    if let Some(window) = app.get_webview_window(&label) {
        let _ = window.set_always_on_top(true);
    }
}

fn close_entries(app: &AppHandle, labels: &[String]) {
    let mut ids = Vec::new();
    for label in labels {
        let Some(slot) = slot_from_label(label) else {
            continue;
        };
        let removed = with_store(|slots| slots[slot].take());
        let Some(entry) = removed else {
            continue;
        };
        ids.push(entry.id);
        if let Some(window) = app.get_webview_window(label) {
            // 关闭前清掉穿透,避免池窗口带着空输入区被复用。
            let _ = window.set_ignore_cursor_events(false);
            emit_pin(app, label, "pin-cleared", ());
            park_pin_window(&window);
        }
    }
    delete_entries(app, &ids);
}

/// 关闭贴图:编组内任一成员关闭即关闭整组(菜单文案先提示);
/// 关闭即从存储删除,重启不重现。
#[tauri::command]
pub fn close_pin(app: AppHandle, label: String) {
    let targets = close_targets(&label);
    let targets = if targets.is_empty() {
        vec![label]
    } else {
        targets
    };
    close_entries(&app, &targets);
    crate::tray::refresh_menu(&app);
}

#[tauri::command]
pub fn close_all_pins(app: AppHandle) {
    let labels: Vec<String> = with_store(|slots| {
        (0..PIN_MAX)
            .filter(|&slot| slots[slot].is_some())
            .map(slot_label)
            .collect()
    });
    close_entries(&app, &labels);
    crate::tray::refresh_menu(&app);
}

/// 退出清理:先落盘(防抖窗口内的变化不丢),再关闭全部贴图窗口;
/// 与用户关闭不同,退出不删除存储,重启由「重启后恢复」普通选项决定是否恢复。
/// 先置位退出闸门,避免清空内存后的后台防抖写入把空索引写回。
pub fn close_all(app: &AppHandle) {
    let already_exiting = EXITING.swap(true, Ordering::SeqCst);
    if !already_exiting {
        write_snapshot(app);
    }
    for slot in 0..PIN_MAX {
        with_store(|slots| slots[slot] = None);
        if let Some(window) = app.get_webview_window(&slot_label(slot)) {
            let _ = window.close();
        }
    }
}

/// 窗口销毁(手动关闭/显示器断开/应用退出)时清掉内存状态并从存储删除,
/// 保证用户关闭的贴图不会因下次恢复重现;退出路径先由 `close_all` 清空
/// 内存,再销毁窗口,因此正常退出不触发删除。
pub fn handle_destroyed(app: &AppHandle, label: &str) {
    let Some(slot) = slot_from_label(label) else {
        return;
    };
    let removed = with_store(|slots| slots[slot].take());
    let Some(entry) = removed else {
        return;
    };
    delete_entries(app, &[entry.id]);
    crate::tray::refresh_menu(app);
}
