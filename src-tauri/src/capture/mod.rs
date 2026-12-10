pub mod buffer;
pub mod error;
pub mod geometry;
pub mod hide;
#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
pub mod native_overlay;
pub mod platform;
pub mod scroll;
pub mod selection;
pub mod session;
pub mod snap;
pub mod ui;
pub mod windows_list;

use crate::hotkeys::CaptureMode;
use crate::settings::{
    AnnotationDefaults, CaptureSettings, ExportSettings, LastRegion, RecordingSettings,
    RegionTools, StoredSettings,
};
use buffer::Frame;
use error::CaptureError;
use geometry::LogicalRect;
use session::{QuietAction, RegionSelection};

/// 抓取宿主的零尺寸令牌。
///
/// capture 模块不再持有旧壳窗口句柄；旧壳通过 [`HostArg`] 在调用边界
/// 换成这个令牌，具体窗口/托盘/贴图操作由 [`crate::host`] 的适配器按已
/// 安装的宿主完成。native 入口直接使用 [`CaptureHost`]。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CaptureHost;

/// 迁移期调用边界：旧壳传自己的窗口句柄，native/核心传 `&CaptureHost`。
pub trait HostArg {
    fn capture_host(&self) -> CaptureHost;
}

impl HostArg for CaptureHost {
    fn capture_host(&self) -> CaptureHost {
        *self
    }
}

impl CaptureHost {
    /// 通知 UI 宿主刷新托盘菜单(原生宿主可忽略)。
    pub(crate) fn refresh_tray(&self) {
        crate::host::refresh_tray();
    }
}

/// 当前进程设置快照。抓取核心不直接读取 Tauri `SessionState`；旧壳的持久化
/// 入口在保存成功后会同步 AppCtx 快照。
pub(crate) fn stored_settings() -> StoredSettings {
    crate::context::get()
        .map(|context| context.settings())
        .unwrap_or_default()
}

pub(crate) fn capture_settings() -> CaptureSettings {
    stored_settings().capture
}

pub(crate) fn recording_settings() -> RecordingSettings {
    stored_settings().recording
}

pub(crate) fn export_settings() -> ExportSettings {
    stored_settings().export
}

pub(crate) fn region_tools() -> RegionTools {
    stored_settings().region_tools
}

pub(crate) fn annotation_defaults() -> AnnotationDefaults {
    stored_settings().annotation_defaults
}

pub(crate) fn last_region() -> Option<LastRegion> {
    stored_settings().last_region
}

pub fn begin(host: &impl HostArg, mode: CaptureMode, delay_ms: u64) {
    begin_with_target(
        host.capture_host(),
        mode,
        delay_ms,
        session::FullscreenTarget::Pointer,
    );
}

/// 托盘全屏子菜单:指针屏、指定显示器或全部拼接。热键不走这里。
pub fn begin_fullscreen(host: &impl HostArg, delay_ms: u64, target: session::FullscreenTarget) {
    begin_with_target(
        host.capture_host(),
        CaptureMode::Fullscreen,
        delay_ms,
        target,
    );
}

/// 不依赖旧壳入口的调度入口，供 native 菜单/热键直接复用。
pub fn dispatch_mode(mode: CaptureMode, delay_ms: u64, target: session::FullscreenTarget) {
    begin_with_target(CaptureHost, mode, delay_ms, target);
}

/// R3 托盘录屏入口:受录屏开关门控(关闭时不产生任何行为);延时与热键/
/// 托盘截取同源,随后进入现有区域选区,确认后启动录制会话。
pub fn dispatch_recording(host: &impl HostArg) {
    dispatch_recording_core(host.capture_host());
}

pub fn dispatch_recording_core(host: CaptureHost) {
    if !recording_settings().enabled {
        return;
    }
    let delay_ms = capture_settings().delay_ms();
    crate::host::notify_capture_requested(CaptureMode::Recording);
    begin_with_target(
        host,
        CaptureMode::Recording,
        delay_ms,
        session::FullscreenTarget::Pointer,
    );
}

/// R3:停止活动录制并先在控制条里播放。无活动录制时 no-op。
/// 保存和丢弃由控制条继续处理;这里不把成品写进保存目录。
pub fn stop_recording(host: &impl HostArg) {
    stop_recording_core(host.capture_host());
}

pub fn stop_recording_core(host: CaptureHost) {
    crate::host::spawn(async move {
        stop_recording_inner(host).await;
    });
}

async fn stop_recording_inner(host: CaptureHost) {
    let Some(recording) = session::take_recording_session(&host) else {
        return;
    };
    let stopped = crate::host::spawn_blocking(move || recording.stop()).await;
    let output = match stopped {
        Ok(Ok(output)) => output,
        Ok(Err(error)) => {
            ui::show_toast(&host, &error.user_message());
            host.refresh_tray();
            return;
        }
        Err(_) => {
            ui::show_toast_key(&host, "error.record.thread");
            host.refresh_tray();
            return;
        }
    };
    // 托盘停止和满时自动停止都先在控制条里播放,不立刻写入保存目录。
    crate::host::present_recording_preview(output);
}

fn begin_with_target(
    host: CaptureHost,
    mode: CaptureMode,
    delay_ms: u64,
    target: session::FullscreenTarget,
) {
    // 新截取会替换预览会话:先收尾可能存在的贴图再标注(恢复来源贴图置顶)。
    crate::host::finish_pin_edit();
    // R1:新截取同样取消进行中的长截图滚动会话(不产出)。
    scroll::interrupt(&host);
    session::begin(&host, mode, delay_ms, target);
}

/// 托盘"上次区域"直取(R6):按记录区域抓取,不打开交互选区。
pub fn begin_last_region(host: &impl HostArg, delay_ms: u64) {
    begin_last_region_core(host.capture_host(), delay_ms);
}

pub fn begin_last_region_core(host: CaptureHost, delay_ms: u64) {
    crate::host::finish_pin_edit();
    scroll::interrupt(&host);
    session::begin_last_region(&host, delay_ms);
}

#[tauri::command]
pub fn get_overlay_frame() -> Result<ui::OverlayPayload, CaptureError> {
    session::overlay_frame(&CaptureHost)
}

/// 在会话锁内克隆整份预览载荷(4K 帧为数 MB):挪到阻塞线程,主线程不参与
/// 像素拷贝。
#[tauri::command]
pub async fn get_preview_frame() -> Result<tauri::ipc::Response, CaptureError> {
    crate::host::spawn_blocking(move || {
        session::preview_frame(&CaptureHost).map(|payload| tauri::ipc::Response::new(payload.bytes))
    })
    .await
    .map_err(|_| CaptureError::api("error.capture.thread_failed"))?
}

/// 贴图再标注(R9):把当前贴图内容装入预览会话并记录回写目标 label,
/// 随后复用既有预览窗口与全部预览命令;确认/取消由 pin 侧命令收尾。
pub fn open_pin_edit_preview(
    host: &impl HostArg,
    frame: Frame,
    writeback: String,
) -> Result<(), CaptureError> {
    let host = host.capture_host();
    session::adopt_external_frame(&host, frame.clone(), writeback)?;
    ui::open_preview(&host, &frame)
}

/// Web 覆盖层(Wayland)区域确认:坐标与冻帧物理像素一致,`annotations` 为
/// 覆盖层标注层导出的图元(相对冻帧物理像素);省略或为空保持旧行为。
#[tauri::command]
pub async fn confirm_region(
    x: u32,
    y: u32,
    width: u32,
    height: u32,
    annotations: Option<Vec<crate::annotate::Annotation>>,
) -> Result<(), CaptureError> {
    let annotations = annotations.unwrap_or_default();
    crate::host::spawn_blocking(move || {
        session::confirm_region(
            &CaptureHost,
            RegionSelection {
                x,
                y,
                width,
                height,
            },
            annotations,
        )
    })
    .await
    .map_err(|_| CaptureError::api("error.capture.thread_failed"))?
}

#[tauri::command]
pub async fn confirm_logical_region(
    x: f64,
    y: f64,
    width: f64,
    height: f64,
) -> Result<(), CaptureError> {
    crate::host::spawn_blocking(move || {
        session::confirm_logical_region(
            &CaptureHost,
            LogicalRect {
                x,
                y,
                width,
                height,
            },
        )
    })
    .await
    .map_err(|_| CaptureError::api("error.capture.thread_failed"))?
}

#[tauri::command]
pub async fn confirm_window(window_id: String) -> Result<(), CaptureError> {
    crate::host::spawn_blocking(move || session::confirm_window(&CaptureHost, window_id))
        .await
        .map_err(|_| CaptureError::api("error.capture.thread_failed"))?
}

/// Quiet completion with an immediate copy/save/pin action on the cropped
/// region (R3): the unannotated PNG reaches the clipboard for Copy, no preview
/// window opens, and the session keeps the frame for a short TTL while the
/// action runs. R2:取字不在此列,改走工作区覆盖层。
/// 命令层只做参数解包,守卫与动作分发全部委托会话层:只有活动
/// overlay 会话允许静默裁剪,idle-with-frame(TTL 保留帧)期间的
/// 重复 invoke 在 `session::finish_region_with` 内被拒绝。
#[tauri::command]
pub async fn finish_region_with(
    x: u32,
    y: u32,
    width: u32,
    height: u32,
    action: QuietAction,
) -> Result<(), CaptureError> {
    session::finish_region_with(
        &CaptureHost,
        RegionSelection {
            x,
            y,
            width,
            height,
        },
        Vec::new(),
        action,
        None,
    )
    .await
}

#[tauri::command]
pub fn get_toast_message() -> Option<ui::ToastPayload> {
    ui::toast_message().map(|message| ui::ToastPayload { message })
}

pub fn precreate_windows(host: &impl HostArg) {
    ui::precreate(&host.capture_host());
    crate::host::precreate_pins();
}

/// 浮层保存前:摘掉全屏置顶,让保存对话框的父窗口(预览)拿到焦点。
#[tauri::command]
pub fn prepare_workspace_save_dialog() {
    ui::yield_overlay_for_save_dialog();
}

/// 保存取消或失败:藏起临时预览窗,把浮层放回置顶。不重载页面,标注还在。
#[tauri::command]
pub fn restore_workspace_after_save_dialog() {
    ui::restore_overlay_after_save_dialog();
}

#[tauri::command]
pub fn complete_workspace(kind: String, name: Option<String>) -> Result<(), CaptureError> {
    session::complete_workspace(&CaptureHost, &kind, name.as_deref())
}

/// 下方工作区命令在完成路径做全帧 PNG 编码与载荷构建(与 `confirm_region`
/// 家族同一套 `finish_with_ttl` 流程):统一放到阻塞线程执行,主线程只等结果。
#[tauri::command]
pub async fn preview_workspace_ocr(
    annotations: Vec<crate::annotate::Annotation>,
) -> Result<(), CaptureError> {
    crate::host::spawn_blocking(move || session::preview_workspace_ocr(&CaptureHost, annotations))
        .await
        .map_err(|_| CaptureError::api("error.capture.thread_failed"))?
}

#[tauri::command]
pub async fn preview_workspace_qr(
    annotations: Vec<crate::annotate::Annotation>,
) -> Result<(), CaptureError> {
    crate::host::spawn_blocking(move || session::preview_workspace_qr(&CaptureHost, annotations))
        .await
        .map_err(|_| CaptureError::api("error.capture.thread_failed"))?
}

#[tauri::command]
pub async fn edit_workspace_further(
    annotations: Vec<crate::annotate::Annotation>,
) -> Result<(), CaptureError> {
    crate::host::spawn_blocking(move || session::edit_workspace_further(&CaptureHost, annotations))
        .await
        .map_err(|_| CaptureError::api("error.capture.thread_failed"))?
}

#[tauri::command]
pub async fn fallback_workspace_preview(
    annotations: Vec<crate::annotate::Annotation>,
) -> Result<(), CaptureError> {
    crate::host::spawn_blocking(move || {
        session::fallback_workspace_preview(&CaptureHost, annotations)
    })
    .await
    .map_err(|_| CaptureError::api("error.capture.thread_failed"))?
}

#[tauri::command]
pub fn cancel_capture() -> Result<(), CaptureError> {
    session::cancel(&CaptureHost).map(|_| ())
}

#[tauri::command]
pub fn close_preview() {
    // 再标注路径的取消语义:恢复来源贴图置顶,不改贴图内容。
    crate::host::finish_pin_edit();
    session::close_preview(&CaptureHost);
}

#[tauri::command]
pub fn take_pending_preview_ocr() -> bool {
    session::take_pending_preview_ocr(&CaptureHost)
}

#[tauri::command]
pub fn take_pending_preview_qr() -> bool {
    session::take_pending_preview_qr(&CaptureHost)
}

#[tauri::command]
pub fn close_capture_error() {
    session::close_error(&CaptureHost);
}

#[tauri::command]
pub fn get_delay_state() -> ui::DelayPayload {
    session::delay_state(&CaptureHost)
}

#[tauri::command]
pub fn get_capture_error() -> Option<CaptureError> {
    session::last_error(&CaptureHost)
}

impl From<CaptureError> for String {
    fn from(value: CaptureError) -> Self {
        value.user_message()
    }
}

#[cfg(test)]
mod tests {
    use crate::annotate::Annotation;

    /// R21:Wayland 覆盖层确认请求携带的标注 JSON(共享标注层 `exportList`
    /// 的序列化形状)必须能被命令参数解析;`null` 线宽与省略的样式字段回退
    /// 默认值,空列表表示"无标注"的旧行为。
    #[test]
    fn overlay_annotation_payload_parses_for_confirm_region() {
        let payload: Vec<Annotation> = serde_json::from_str(
            r##"[
                {"type":"rect","x":10,"y":12,"width":40,"height":30,"color":"#e11d48","strokeWidth":null},
                {"type":"text","x":5,"y":5,"text":"你好","size":22,"color":"#2563eb"},
                {"type":"blur","x":0,"y":0,"width":20,"height":16,"sigma":3}
            ]"##,
        )
        .unwrap();
        assert_eq!(payload.len(), 3);
        assert!(matches!(payload[0], Annotation::Rect { .. }));
        assert!(matches!(payload[1], Annotation::Text { .. }));
        assert!(matches!(payload[2], Annotation::Blur { .. }));
        // 无标注时前端发送空列表(旧行为:空裁剪仍走同一条完成路径)。
        assert!(serde_json::from_str::<Vec<Annotation>>("[]")
            .unwrap()
            .is_empty());
    }
}
