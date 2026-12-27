//! 截取会话：区域/窗口/全屏/长截图/录屏的入口与共享调度。
//!
//! 核心模块不含 Tauri/WebView 类型；窗口、托盘、贴图与 HUD 副作用经
//! [`crate::host`] 投递到 native 主线程。

pub use cropmark_capture::hide;
#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
pub use cropmark_capture::native_overlay;
pub use cropmark_capture::platform;
pub use cropmark_capture::selection;
pub use cropmark_capture::snap;
pub use cropmark_capture::windows_list;
pub use cropmark_core::buffer;
pub use cropmark_core::error;
pub use cropmark_core::geometry;
pub mod session;
pub mod ui;

/// 长截图宿主桥接：复用 `cropmark_capture::scroll`，把会话/窗口/托盘回调
/// 注入底层状态机。
pub mod scroll {
    use std::sync::{Arc, OnceLock};

    #[allow(unused_imports)]
    pub use cropmark_capture::scroll::{
        auto_finish_enabled, auto_scroll_enabled, auto_scroll_fallback_notice, auto_scroll_speed,
        auto_scroll_supported, cancel_scroll_capture, control_layout, control_layout_context,
        current_control_placement_for_size, finish_scroll_capture, finish_scroll_capture_with,
        get_scroll_preview, get_scroll_preview_if_newer, get_scroll_status, pause_scroll_capture,
        resize_control_placement, resume_scroll_capture, scroll_control_ready,
        scroll_session_started, set_auto_finish_enabled, set_auto_scroll_enabled,
        set_auto_scroll_speed, set_scroll_axis, start_scroll_capture, stitch_cap_height,
        stitch_cap_width, undo_scroll_segment, AutoScrollSpeed, CaptureAxis, ControlLayoutContext,
        ControlPlacement, ScrollFinishAction, ScrollPreviewThumbnail, ScrollStatus, CONTROL_GAP,
        CONTROL_HEIGHT, CONTROL_WIDTH, WINDOW,
    };
    #[allow(unused_imports)]
    pub use cropmark_capture::scroll::ScrollHost;

    use super::buffer::Frame;
    use super::error::CaptureError;
    use super::geometry::MonitorGeom;
    use super::session::{self, RegionSelection};
    use super::{CaptureHost, HostArg};
    use crate::annotate::Annotation;
    use crate::host;

    struct RootScrollHost;

    impl ScrollHost for RootScrollHost {
        fn emit_scroll_status(&self, status: &ScrollStatus) {
            host::emit_scroll_status(status);
        }

        fn open_scroll_control(&self, placement: &ControlPlacement) -> Result<(), CaptureError> {
            host::open_scroll_control(&host::ScrollControlPlacement {
                physical_x: placement.physical_x,
                physical_y: placement.physical_y,
                width: placement.width,
                height: placement.height,
            })
        }

        fn dismiss_scroll_control(&self) {
            host::dismiss_scroll_control();
        }

        fn demote_if_idle(&self) {
            #[cfg(target_os = "macos")]
            host::demote_if_idle();
        }

        fn scroll_source(&self, generation: u64) -> Result<(Frame, MonitorGeom), CaptureError> {
            session::scroll_source(&CaptureHost, generation)
        }

        fn host_monitors(&self) -> Vec<MonitorGeom> {
            session::host_monitors(&CaptureHost)
        }

        fn scroll_session_alive(&self, generation: u64) -> bool {
            session::scroll_session_alive(&CaptureHost, generation)
        }

        fn cancel_scroll_session(&self, generation: u64) {
            session::cancel_scroll_session(&CaptureHost, generation);
        }

        fn finish_scroll_frame(
            &self,
            frame: Frame,
            annotations: Vec<Annotation>,
            region: &RegionSelection,
            generation: u64,
        ) -> Result<(), CaptureError> {
            session::finish_scroll_frame(&CaptureHost, frame, annotations, region, generation)
        }

        fn finish_scroll_frame_direct(
            &self,
            frame: Frame,
            annotations: Vec<Annotation>,
            region: &RegionSelection,
            generation: u64,
            action: ScrollFinishAction,
        ) -> Result<(), CaptureError> {
            session::finish_scroll_frame_direct(
                &CaptureHost,
                frame,
                annotations,
                region,
                generation,
                action,
            )
        }

        fn show_toast(&self, message: &str) {
            super::ui::show_toast(&CaptureHost, message);
        }

        fn show_toast_key(&self, key: &str) {
            super::ui::show_toast_key(&CaptureHost, key);
        }

        fn show_toast_key_params(&self, key: &str, params: &[(&str, &str)]) {
            super::ui::show_toast_key_params(&CaptureHost, key, params);
        }

        fn control_window_protected(&self) -> bool {
            crate::platform::window_effects::content_protection_supported()
        }
    }

    fn root_host() -> Arc<dyn ScrollHost> {
        static HOST: OnceLock<Arc<dyn ScrollHost>> = OnceLock::new();
        Arc::clone(HOST.get_or_init(|| Arc::new(RootScrollHost)))
    }

    pub(crate) fn start(
        _app: &CaptureHost,
        generation: u64,
        region: RegionSelection,
        annotations: Vec<Annotation>,
        axis: CaptureAxis,
    ) -> Result<(), CaptureError> {
        cropmark_capture::scroll::start(root_host(), generation, region, annotations, axis)
    }

    pub(crate) fn interrupt(_host: &impl HostArg) {
        cropmark_capture::scroll::install_host(root_host());
        cropmark_capture::scroll::interrupt();
    }

    pub(crate) fn handle_window_destroyed(_host: &impl HostArg) {
        cropmark_capture::scroll::install_host(root_host());
        cropmark_capture::scroll::handle_window_destroyed();
    }

    pub(crate) fn shutdown(_host: &impl HostArg) {
        cropmark_capture::scroll::install_host(root_host());
        cropmark_capture::scroll::shutdown();
    }
}

use crate::hotkeys::CaptureMode;
use crate::settings::{
    AnnotationDefaults, CaptureSettings, ExportSettings, LastRegion, RecordingSettings,
    RegionTools, StoredSettings,
};
use buffer::Frame;
use error::CaptureError;
use session::FullscreenTarget;

/// 抓取宿主的零尺寸令牌。
///
/// capture 模块不持有任何窗口句柄；具体窗口/托盘/贴图操作由
/// [`crate::host`] 按已安装的 native UI 宿主完成。保留 `HostArg` 是为了让
/// 选区壳与会话层共享同一调用边界，并让测试可直接传 [`CaptureHost`]。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CaptureHost;

/// 抓取调用边界：所有宿主都折叠成 [`CaptureHost`]。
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

/// 当前进程设置快照。抓取核心不直接读取窗口宿主的设置状态。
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
pub fn begin_fullscreen(host: &impl HostArg, delay_ms: u64, target: FullscreenTarget) {
    begin_with_target(
        host.capture_host(),
        CaptureMode::Fullscreen,
        delay_ms,
        target,
    );
}

/// 不依赖旧壳入口的调度入口，供 native 菜单/热键直接复用。
pub fn dispatch_mode(mode: CaptureMode, delay_ms: u64, target: FullscreenTarget) {
    begin_with_target(CaptureHost, mode, delay_ms, target);
}

/// R8: 直接区域 OCR 调度入口（框选完成后自动进入预览离线 OCR）。
pub fn dispatch_direct_ocr(delay_ms: u64) {
    crate::host::finish_pin_edit();
    scroll::interrupt(&CaptureHost);
    session::begin_direct_ocr(&CaptureHost, delay_ms);
}

/// R6: 独立屏幕取色调度入口（直接进入放大镜取色态，点击/按 C 复制色值后自动退出）。
pub fn dispatch_color_picker() {
    crate::host::finish_pin_edit();
    scroll::interrupt(&CaptureHost);
    session::begin_color_picker(&CaptureHost);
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
            report_stop_recording_error(&host, &error.user_message());
            return;
        }
        Err(_) => {
            ui::show_toast_key(&host, "error.record.thread");
            notify_tray_recording_changed(&host);
            return;
        }
    };
    // 托盘停止和满时自动停止都先在控制条里播放,不立刻写入保存目录。
    crate::host::present_recording_preview(output);
}

fn report_stop_recording_error(host: &CaptureHost, message: &str) {
    ui::show_toast_with_tone(host, message, ui::ToastTone::Danger);
    notify_tray_recording_changed(host);
}

fn notify_tray_recording_changed(host: &CaptureHost) {
    host.refresh_tray();
    if let Some(dispatch) = crate::host::native_dispatch() {
        let _ = dispatch.dispatch(crate::ui::dispatch::UiCommand::Task(Box::new(|| {})));
    }
}

fn begin_with_target(
    host: CaptureHost,
    mode: CaptureMode,
    delay_ms: u64,
    target: FullscreenTarget,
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

/// 贴图离线 OCR(R4):保留原贴图不回写、不关闭，装入预览会话并直接进入离线 OCR 检视器。
pub fn open_pin_ocr_preview(host: &impl HostArg, frame: Frame) -> Result<(), CaptureError> {
    let host = host.capture_host();
    session::adopt_pin_ocr_frame(&host, frame.clone())?;
    ui::open_preview(&host, &frame)
}
