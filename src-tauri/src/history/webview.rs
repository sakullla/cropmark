//! 迁移期 Tauri 适配器:历史命令、窗口、后台落盘与失败提示。
//!
//! 索引/文件格式与列表视图在父模块完成;这里只把 `AppHandle` 的设置、
//! 预览会话、WebView 窗口与主线程/阻塞线程接到核心函数上。

use tauri::{AppHandle, Emitter, Manager, WebviewUrl, WebviewWindowBuilder};

use crate::capture::buffer::{decode_png, Frame};
use crate::capture::session;
use crate::capture::ui;
use crate::i18n;

use super::{
    clear_entries, delete_entry, friendly, history_dir, list_views, load_entry_frame, load_pending,
    lock_store, now_millis, read_entry, read_thumbnail, record_frame, set_favorite, set_note,
    sweep_pending, undo_pending_delete, HistoryListPayload, PendingUndoPayload, HISTORY_WINDOW,
};

/// 完成路径调用:仅当 history.enabled 时把最终帧交给后台线程落盘,
/// 编码与缩略图生成都在 spawn_blocking 内,不阻塞完成路径。
/// `mode` 由调用方在会话仍在时取好,避免后台线程读到已清空的会话。
/// `png` 为同一帧的现成编码(完成路径已编码过),后台直接落盘,避免二次编码。
pub fn record_capture(
    app: &AppHandle,
    frame: Frame,
    mode: Option<crate::hotkeys::CaptureMode>,
    png: Option<Vec<u8>>,
) {
    let settings = crate::settings::current_history(app);
    if !settings.enabled {
        log::debug!("history skipped kind=disabled");
        return;
    }
    let mode = mode
        .map(crate::export::capture_mode_token)
        .map(str::to_string);
    let dir = history_dir();
    let app = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        if let Err(error) = record_frame(
            &dir,
            &frame,
            settings.limit,
            now_millis(),
            mode.as_deref(),
            png.as_deref(),
        ) {
            log::warn!("history write failed kind=io");
            eprintln!("Cropmark: 无法写入截图历史：{error}");
            crate::capture::ui::show_toast_key(&app, "toast.history_write_failed");
        }
    });
}

/// 设置页调低上限后异步裁剪,不阻塞设置窗口。
pub fn prune_async(app: &AppHandle, limit: u32) {
    let _ = app;
    let dir = history_dir();
    tauri::async_runtime::spawn_blocking(move || {
        if let Err(error) = super::prune_to_limit(&dir, limit) {
            log::warn!("history prune failed kind=io");
            eprintln!("Cropmark: 无法裁剪历史记录：{error}");
        }
    });
}

fn list_payload(_app: &AppHandle) -> HistoryListPayload {
    let dir = history_dir();
    let (entries, notice) = list_views(&dir);
    let pending_undo = {
        let _guard = lock_store();
        load_pending(&dir)
            .filter(|pending| now_millis() < pending.deadline)
            .map(|pending| PendingUndoPayload {
                kind: pending.kind,
                count: pending.entries.len(),
                expires_at: pending.deadline,
            })
    };
    HistoryListPayload {
        entries,
        notice,
        tools_enabled: true,
        pending_undo,
    }
}

#[tauri::command]
pub fn get_history(app: AppHandle) -> HistoryListPayload {
    list_payload(&app)
}

#[tauri::command]
pub fn get_history_thumbnail(app: AppHandle, id: String) -> Result<tauri::ipc::Response, String> {
    let _ = app;
    read_thumbnail(&history_dir(), &id).map(tauri::ipc::Response::new)
}

/// 复制一条历史:读盘、解码与剪贴板写入都在阻塞线程(与 `reedit_history_entry`
/// 同一约定),主线程不被大图 IO/像素工作占用。
#[tauri::command]
pub async fn copy_history_entry(app: AppHandle, id: String) -> Result<(), String> {
    let _ = app;
    tauri::async_runtime::spawn_blocking(move || {
        let (_, png) = read_entry(&history_dir(), &id)?;
        let frame = decode_png(&png).map_err(friendly)?;
        crate::clipboard::copy_frame_with_png(&frame, &png).map_err(friendly)
    })
    .await
    .map_err(|_| i18n::t("error.history.failed"))?
}

/// 再编辑:把该条历史图像装入现有预览,不写回贴图,也不改历史目录。
#[tauri::command]
pub async fn reedit_history_entry(app: AppHandle, id: String) -> Result<(), String> {
    let frame = tauri::async_runtime::spawn_blocking(move || load_entry_frame(&history_dir(), &id))
        .await
        .map_err(|_| i18n::t("error.history.failed"))??;
    crate::pin::finish_pin_edit(&app);
    session::adopt_history_frame(&app, frame.clone()).map_err(friendly)?;
    ui::open_preview(&app, &frame).map_err(friendly).map(|_| ())
}

#[tauri::command]
pub async fn pin_history_entry(app: AppHandle, id: String) -> Result<(), String> {
    let (entry, png) =
        tauri::async_runtime::spawn_blocking(move || read_entry(&history_dir(), &id))
            .await
            .map_err(|_| i18n::t("error.pin.thread_pin"))??;
    crate::pin::open_pin_from_frame(&app, png, entry.width, entry.height, entry.scale)
}

#[tauri::command]
pub fn set_history_favorite(
    app: AppHandle,
    id: String,
    favorite: bool,
) -> Result<HistoryListPayload, String> {
    set_favorite(&history_dir(), &id, favorite)?;
    Ok(list_payload(&app))
}

#[tauri::command]
pub fn set_history_note(
    app: AppHandle,
    id: String,
    note: String,
) -> Result<HistoryListPayload, String> {
    set_note(&history_dir(), &id, &note)?;
    Ok(list_payload(&app))
}

#[tauri::command]
pub fn delete_history_entry(app: AppHandle, id: String) -> Result<HistoryListPayload, String> {
    delete_entry(&history_dir(), &id)?;
    Ok(list_payload(&app))
}

#[tauri::command]
pub fn clear_history(app: AppHandle) -> Result<HistoryListPayload, String> {
    clear_entries(&history_dir())?;
    Ok(list_payload(&app))
}

/// R6:撤销最近一次删除/清空。窗口已过或无待撤销批时为无害空操作,
/// 返回的列表如实反映当前状态。
#[tauri::command]
pub fn undo_history_delete(app: AppHandle) -> Result<HistoryListPayload, String> {
    undo_pending_delete(&history_dir())?;
    Ok(list_payload(&app))
}

/// R6 启动兜底:后台线程清理异常退出遗留的 pending-delete,不在启动路径
/// 同步做历史 IO(R15)。
pub fn sweep_on_startup(_app: &AppHandle) {
    let dir = history_dir();
    tauri::async_runtime::spawn_blocking(move || sweep_pending(&dir));
}

/// R6 退出兜底:窗口期内退出时条目与文件最终删除,重启不复活。
pub fn sweep_on_exit(_app: &AppHandle) {
    sweep_pending(&history_dir());
}

/// 打开(或唤出)历史窗口;托盘与设置页入口共用。窗口按需创建,
/// 不在启动路径做任何历史 IO(R15)。已存在的窗口在显示后收到
/// `history-refresh`,避免截取期间被隐藏后列表停留在旧数据。
pub fn open_window(app: &AppHandle) -> Result<(), String> {
    if let Some(window) = app.get_webview_window(HISTORY_WINDOW) {
        crate::front::reveal(app, &window);
        let _ = window.emit("history-refresh", ());
        return Ok(());
    }
    let window = WebviewWindowBuilder::new(
        app,
        HISTORY_WINDOW,
        WebviewUrl::App("index.html?view=history".into()),
    )
    .title("Cropmark")
    .inner_size(1000.0, 700.0)
    .min_inner_size(560.0, 420.0)
    .resizable(true)
    .maximizable(false)
    .minimizable(false)
    .decorations(false)
    .transparent(true)
    .shadow(false)
    .skip_taskbar(true)
    .always_on_top(false)
    .visible(true)
    .center()
    .build()
    .map_err(|error| error.to_string())?;
    crate::front::reveal(app, &window);
    Ok(())
}

/// 从设置页打开历史窗口。async 与 `pin_current` 同因:窗口构建需要泵
/// 平台消息,同步 command 会占住主线程。
#[tauri::command]
pub async fn open_history(app: AppHandle) -> Result<(), String> {
    open_window(&app)
}
