//! R10 录屏控制条与 HUD 状态视图。
//!
//! 录制会话、暂停/继续、停止、待保存产物与保存链路由 [`crate::record`] 与
//! [`crate::capture::session`] 提供；本模块把快照画成紧凑控制条，并把用户
//! 动作转成 [`RecordCommand`]。预览播放使用 [`crate::ui::video`] 的纯 Rust
//! 解码器，不再依赖 WebView `<video>`。
//!
//! 视图本身不接触窗口、文件系统或线程，因此可以直接用 `egui_kittest`
//! 覆盖暂停/继续/停止、放弃二次确认、待保存重试、展开/收起与预览失败。

pub mod border;



use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use egui::{CornerRadius, FontId, Frame, Id, Margin, RichText, Stroke, Ui, Vec2};

use crate::i18n;
use crate::record::hud::{
    capabilities_for, current_platform, pending_info, HudCapabilities, HudRegion,
    PendingRecordingInfo, RecordingPreviewInfo,
};
use crate::record::native_chrome;
use crate::record::{
    resolve_recording_fps, RecordFormat, RecordingOutput, RecordingPhase, RecordingStatus,
    MAX_RECORDING_MS,
};
use crate::settings::RecordingSettings;

use super::design;
use super::theme::Palette;
use super::video::{format_time, VideoView};

/// native 宿主暂存的停止预览：保存/丢弃前只留在临时文件里。
static PARKED_PREVIEW: Mutex<Option<RecordingOutput>> = Mutex::new(None);
/// 当前录制区域与显示器：控制条与边框窗口共用。
static HUD_CONTEXT: Mutex<Option<HudContext>> = Mutex::new(None);

#[derive(Debug, Clone)]
struct HudContext {
    region: crate::record::RecordRegion,
    monitor: crate::capture::geometry::MonitorGeom,
    /// native chrome 规划后的捕获矩形：保留用户选区（仅偶数对齐）。
    capture: crate::record::RecordRegion,
    /// 边框覆盖层窗口逻辑矩形 `(x, y, width, height)`（外扩紧贴捕获区外缘）。
    overlay: (f64, f64, f64, f64),
    /// 边框窗口四边到捕获区的逻辑内边距 `(left, top, right, bottom)`。
    capture_insets: (f32, f32, f32, f32),
    /// 控制条逻辑屏幕矩形 `(x, y, width, height)`。
    control: (f64, f64, f64, f64),
    /// 控制条是否因全屏/贴边不得不位于捕获区内部。
    control_inside: bool,
    /// 用户手动拖动控制条后记录的逻辑左上角位置，避免自动重定位覆盖偏移。
    control_manual_pos: Option<(f64, f64)>,
}

fn parked_lock() -> MutexGuard<'static, Option<RecordingOutput>> {
    PARKED_PREVIEW
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn context_lock() -> MutexGuard<'static, Option<HudContext>> {
    HUD_CONTEXT
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// 后台停止线程暂存预览产物；UI 线程随后打开控制条。
/// 若已有不同路径的旧暂存产物，立即删除其临时文件，避免覆盖引用导致泄漏。
pub fn park_preview(output: RecordingOutput) {
    let replaced = {
        let mut guard = parked_lock();
        let prev = guard.take();
        let same_path = prev
            .as_ref()
            .is_some_and(|old| old.temp_path == output.temp_path);
        *guard = Some(output);
        if same_path {
            None
        } else {
            prev
        }
    };
    if let Some(prev) = replaced {
        crate::record::discard_recording(&prev);
    }
}

pub fn parked_preview() -> Option<RecordingOutput> {
    parked_lock().clone()
}

pub fn take_parked_preview() -> Option<RecordingOutput> {
    parked_lock().take()
}

/// 收起暂存预览并删除临时文件；避免“清空引用但留下临时成片”。
pub fn clear_parked_preview() {
    let output = parked_lock().take();
    if let Some(output) = output {
        crate::record::discard_recording(&output);
    }
}

fn build_hud_context(
    region: crate::record::RecordRegion,
    monitor: crate::capture::geometry::MonitorGeom,
    control_manual_pos: Option<(f64, f64)>,
) -> (HudContext, Option<native_chrome::NativeChromePlan>) {
    let scale = if monitor.scale.is_finite() && monitor.scale > 0.0 {
        monitor.scale
    } else {
        1.0
    };
    match native_chrome::plan(region, &monitor) {
        Some(plan) => {
            let overlay = screen_to_logical(plan.overlay, &monitor);
            let (cx, cy, cw, ch) = screen_to_logical(plan.control, &monitor);
            let target_h = f64::from(RECORDING_COMPACT_HEIGHT);
            let display_top =
                (f64::from(monitor.physical_y) + f64::from(plan.capture.y)) / scale;
            let adj_y = if cy + ch <= display_top + 0.5 {
                cy + ch - target_h
            } else {
                cy
            };
            let control = (cx, adj_y, cw, target_h);
            let capture_x = monitor.physical_x.saturating_add(plan.capture.x as i32);
            let capture_y = monitor.physical_y.saturating_add(plan.capture.y as i32);
            let pad_l = ((capture_x - plan.overlay.x).max(0) as f64 / scale) as f32;
            let pad_t = ((capture_y - plan.overlay.y).max(0) as f64 / scale) as f32;
            let pad_r = (((plan.overlay.x + plan.overlay.width)
                - (capture_x + plan.capture.width as i32))
                .max(0) as f64
                / scale) as f32;
            let pad_b = (((plan.overlay.y + plan.overlay.height)
                - (capture_y + plan.capture.height as i32))
                .max(0) as f64
                / scale) as f32;
            let ctx = HudContext {
                region: plan.capture,
                monitor,
                capture: plan.capture,
                overlay,
                capture_insets: (pad_l, pad_t, pad_r, pad_b),
                control,
                control_inside: plan.control_inside,
                control_manual_pos,
            };
            (ctx, Some(plan))
        }
        None => {
            let overlay = (
                (f64::from(monitor.physical_x) + f64::from(region.x)) / scale,
                (f64::from(monitor.physical_y) + f64::from(region.y)) / scale,
                f64::from(region.width) / scale,
                f64::from(region.height) / scale,
            );
            let control = fallback_control_bounds(region, &monitor);
            let ctx = HudContext {
                region,
                monitor,
                capture: region,
                overlay,
                capture_insets: (0.0, 0.0, 0.0, 0.0),
                control,
                control_inside: false,
                control_manual_pos,
            };
            (ctx, None)
        }
    }
}

/// 记录录制区域；`clear_hud_context` 在会话结束时收起边框。
pub fn set_hud_context(
    region: crate::record::RecordRegion,
    monitor: crate::capture::geometry::MonitorGeom,
) {
    let (ctx, _) = build_hud_context(region, monitor, None);
    *context_lock() = Some(ctx);
}

/// 就绪态拖移/缩放录制框后更新 HUD 上下文并重新规划外扩边框与控制条；
/// 若用户已手动拖动过控制条，则保留其手动偏移位置。
pub fn update_hud_region(
    region: crate::record::RecordRegion,
) -> Option<native_chrome::NativeChromePlan> {
    let mut guard = context_lock();
    let existing = guard.as_ref()?;
    let monitor = existing.monitor.clone();
    let manual = existing.control_manual_pos;
    let clamped = clamp_region_to_monitor(region, &monitor)?;
    let (ctx, plan) = build_hud_context(clamped, monitor, manual);
    let plan = plan?;
    *guard = Some(ctx);
    Some(plan)
}

/// 记录用户手动拖动后的控制条逻辑左上角坐标。
pub fn set_control_manual_position(pos: (f64, f64)) {
    if let Some(context) = context_lock().as_mut() {
        context.control_manual_pos = Some(pos);
    }
}

/// 将目标录制矩形钳制到显示器物理像素边界内，保证最小尺寸与偶数像素对齐。
pub fn clamp_region_to_monitor(
    region: crate::record::RecordRegion,
    monitor: &crate::capture::geometry::MonitorGeom,
) -> Option<crate::record::RecordRegion> {
    let mon_w = monitor.physical_width;
    let mon_h = monitor.physical_height;
    if mon_w < 2 || mon_h < 2 {
        return None;
    }
    let scale = if monitor.scale.is_finite() && monitor.scale > 0.0 {
        monitor.scale
    } else {
        1.0
    };
    let min_edge = ((32.0 * scale).round() as u32).max(16).min(mon_w).min(mon_h);
    let width = (region.width.clamp(min_edge, mon_w) & !1).max(2);
    let height = (region.height.clamp(min_edge, mon_h) & !1).max(2);
    let x = region.x.min(mon_w.saturating_sub(width));
    let y = region.y.min(mon_h.saturating_sub(height));
    Some(crate::record::RecordRegion::new(x, y, width, height))
}

pub fn clear_hud_context() {
    *context_lock() = None;
}

/// native 宿主能力：Windows/macOS 经 `window_effects::set_content_protected` 支持
/// 防录屏内容保护，Linux 保持 `false` 并通过外扩边框与绘制期自动暂停避免污染画面。
pub fn native_capabilities() -> HudCapabilities {
    let mut capabilities = capabilities_for(current_platform());
    capabilities.capture_protection = crate::platform::window_effects::content_protection_supported();
    capabilities
}

pub fn hud_region() -> Option<HudRegion> {
    let context = context_lock();
    let context = context.as_ref()?;
    Some(HudRegion {
        x: context.region.x,
        y: context.region.y,
        width: context.region.width,
        height: context.region.height,
        scale: context.monitor.scale,
    })
}

pub fn hud_monitor() -> Option<crate::capture::geometry::MonitorGeom> {
    context_lock().as_ref().map(|context| context.monitor.clone())
}

pub fn hud_control_inside() -> bool {
    context_lock()
        .as_ref()
        .is_some_and(|context| context.control_inside)
}

/// 边框窗口的逻辑位置与尺寸（左上原点、逻辑像素，外扩紧贴捕获区外缘）。
pub fn overlay_bounds() -> Option<(f64, f64, f64, f64)> {
    context_lock().as_ref().map(|context| context.overlay)
}

/// 边框窗口四边到捕获区外缘的逻辑内边距 `(left, top, right, bottom)`。
pub fn overlay_capture_insets() -> (f32, f32, f32, f32) {
    context_lock()
        .as_ref()
        .map(|context| context.capture_insets)
        .unwrap_or((0.0, 0.0, 0.0, 0.0))
}

fn context_monitor_scale(context: &HudContext) -> f64 {
    if context.monitor.scale.is_finite() && context.monitor.scale > 0.0 {
        context.monitor.scale
    } else {
        1.0
    }
}

/// 捕获矩形（物理像素，相对显示器）。测试与几何核对使用。
pub fn hud_capture_region() -> Option<crate::record::RecordRegion> {
    context_lock().as_ref().map(|context| context.capture)
}

/// 控制条的逻辑位置与尺寸：若用户已手动拖动则保留手动位置，否则按规划位置摆放。
pub fn control_bounds() -> Option<(f64, f64, f64, f64)> {
    let context = context_lock();
    let context = context.as_ref()?;
    let (x, y, width, height) = context.control;
    if let Some((mx, my)) = context.control_manual_pos {
        Some((mx, my, width, height))
    } else {
        Some((x, y, width, height))
    }
}

/// 按实际内容高度放置控制条。若用户手动拖动过则保持其左上角不变；否则位于
/// 录制区域上方时向上展开，避免展开后的窗口压进捕获矩形。
pub fn control_bounds_for_height(height: f32) -> Option<(f64, f64, f64, f64)> {
    let context = context_lock();
    let context = context.as_ref()?;
    let (x, y, width, planned_height) = context.control;
    let height = f64::from(height.max(1.0));
    if let Some((mx, my)) = context.control_manual_pos {
        return Some((mx, my, width, height));
    }
    let scale = context_monitor_scale(context);
    let monitor_top = f64::from(context.monitor.physical_y) / scale;
    let monitor_bottom =
        f64::from(context.monitor.physical_y.saturating_add(context.monitor.physical_height as i32))
            / scale;
    let display_top = (f64::from(context.monitor.physical_y) + f64::from(context.region.y)) / scale;
    let grow_up = y + planned_height <= display_top + 0.5;
    let y = if grow_up {
        (y + planned_height - height).max(monitor_top)
    } else if y + height > monitor_bottom {
        (monitor_bottom - height).max(monitor_top)
    } else {
        y
    };
    Some((x, y, width, height))
}

fn screen_to_logical(
    rect: crate::record::hud::ScreenRect,
    monitor: &crate::capture::geometry::MonitorGeom,
) -> (f64, f64, f64, f64) {
    let scale = if monitor.scale.is_finite() && monitor.scale > 0.0 {
        monitor.scale
    } else {
        1.0
    };
    (
        f64::from(rect.x) / scale,
        f64::from(rect.y) / scale,
        f64::from(rect.width) / scale,
        f64::from(rect.height) / scale,
    )
}

/// 规划失败时的兜底：沿用旧的控制条放置规则。正常流程不会走到这里。
fn fallback_control_bounds(
    region: crate::record::RecordRegion,
    monitor: &crate::capture::geometry::MonitorGeom,
) -> (f64, f64, f64, f64) {
    let scale = if monitor.scale.is_finite() && monitor.scale > 0.0 {
        monitor.scale
    } else {
        1.0
    };
    let monitor_width = f64::from(monitor.physical_width) / scale;
    let monitor_height = f64::from(monitor.physical_height) / scale;
    let monitor_x = f64::from(monitor.physical_x) / scale;
    let monitor_y = f64::from(monitor.physical_y) / scale;
    let region_x = f64::from(region.x) / scale;
    let region_y = f64::from(region.y) / scale;
    let region_width = f64::from(region.width) / scale;
    let region_height = f64::from(region.height) / scale;
    const MARGIN: f64 = 12.0;
    let width = CONTROL_WIDTH as f64;
    let height = CONTROL_PLACEMENT_HEIGHT;
    let x = monitor_x
        + (region_x + (region_width - width) / 2.0).clamp(0.0, (monitor_width - width).max(0.0));
    let below = region_y + region_height + MARGIN;
    let y = monitor_y
        + if below + height <= monitor_height {
            below
        } else {
            (region_y - height - MARGIN).max(0.0)
        };
    (x, y, width, RECORDING_COMPACT_HEIGHT as f64)
}

pub const COMPACT_HEIGHT: f32 = 96.0;
pub const RECORDING_COMPACT_HEIGHT: f32 = 104.0;
pub const READY_COMPACT_HEIGHT: f32 = 104.0;
pub const EXPANDED_MAX_HEIGHT: f32 = 560.0;
pub const CONTROL_WIDTH: f32 = 420.0;
/// 控制条放置时预留展开高度，避免展开后盖住录制区域。
const CONTROL_PLACEMENT_HEIGHT: f64 = 248.0;

/// 控制条/标注层共用的动作。运行时负责会话、窗口、文件与保存对话框。
#[derive(Debug, Clone, PartialEq)]
pub enum RecordCommand {
    Start,
    Pause,
    Resume,
    Stop,
    ToggleExpanded,
    /// 用户拖动控制条顶部抓手移动窗口。
    StartDrag,
    /// 就绪态切换输出格式与帧率。
    SetConfig {
        format: RecordFormat,
        fps: u32,
    },
    /// 就绪态拖移或缩放录制框（显示器物理像素坐标）。
    UpdateRegion(crate::record::RecordRegion),
    /// 录制期间一键切换鼠标点击波纹高亮（R7）。
    SetHighlightClicks(bool),
    /// 录制期间一键切换按键提示胶囊（R7，密码输入前可一键关闭）。
    SetShowKeystrokes(bool),
    Annotate(bool),
    /// 录制中再标注的完整图元（物理像素，相对录制区域）。
    SetAnnotations(Vec<crate::annotate::Annotation>),
    SavePreview,
    /// R9: 宽屏剪辑窗一键快存（遵循默认保存目录与文件名模板）。
    QuickSavePreview,
    /// R9: 宽屏剪辑窗复制当前录制/裁剪产物为文件至剪贴板。
    CopyPreviewFile,
    /// R9: 宽屏剪辑窗原生文件拖出（DragOut）。
    DragOutPreview,
    /// 取消正在进行的裁剪重编码导出（保留原始临时录像）。
    CancelExport,
    DiscardPreview,
    RetrySave(String),
    DiscardPending(String),
    Close,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub enum RecordOutcome {
    #[default]
    None,
    Commands(Vec<RecordCommand>),
    Close,
}

#[derive(Debug, Clone)]
pub struct RecordNotice {
    pub text: String,
    pub is_error: bool,
}

/// 待丢弃目标：预览或某条待保存产物（按临时文件路径定位）。
#[derive(Debug, Clone, PartialEq, Eq)]
enum DiscardTarget {
    Preview,
    Pending(String),
}

/// 录屏控制条展示快照。
pub struct RecordView {
    status: Option<RecordingStatus>,
    pending: Vec<PendingRecordingInfo>,
    capabilities: HudCapabilities,
    interactive: bool,
    highlight_clicks: bool,
    show_keystrokes: bool,
    exporting_progress: Option<f32>,
    options_open: bool,
    expanded: bool,
    notice: Option<RecordNotice>,
    confirm: Option<DiscardTarget>,
    preview: Option<PreviewState>,
    settings: RecordingSettings,
    last_requested_size: Option<Vec2>,
    focused: Option<Id>,
    dirty: bool,
}

pub struct PreviewState {
    pub info: RecordingPreviewInfo,
    pub path: PathBuf,
    pub video: Option<VideoView>,
    pub error: Option<String>,
}

impl RecordView {
    pub fn new(settings: RecordingSettings) -> Self {
        Self {
            status: None,
            pending: Vec::new(),
            capabilities: native_capabilities(),
            interactive: false,
            highlight_clicks: settings.highlight_clicks,
            show_keystrokes: settings.show_keystrokes,
            exporting_progress: None,
            options_open: false,
            expanded: false,
            notice: None,
            confirm: None,
            preview: None,
            settings,
            last_requested_size: None,
            focused: None,
            dirty: true,
        }
    }

    fn t(&self, key: &str) -> String {
        i18n::t(key)
    }

    fn tp(&self, key: &str, params: &[(&str, &str)]) -> String {
        i18n::tp(key, params)
    }

    fn current_language(&self) -> crate::i18n::Language {
        crate::i18n::current()
    }

    pub fn set_input_overlay(&mut self, clicks: bool, keys: bool) {
        if self.highlight_clicks != clicks || self.show_keystrokes != keys {
            self.highlight_clicks = clicks;
            self.show_keystrokes = keys;
            self.dirty = true;
        }
    }

    pub fn set_exporting_progress(&mut self, progress: Option<f32>) {
        if self.exporting_progress != progress {
            self.exporting_progress = progress;
            self.dirty = true;
        }
    }

    pub fn preview_export_options(&self) -> Option<crate::record::RecordExportOptions> {
        self.preview
            .as_ref()
            .and_then(|preview| preview.video.as_ref())
            .map(VideoView::export_options)
    }

    pub fn sync(
        &mut self,
        status: Option<RecordingStatus>,
        pending: Vec<PendingRecordingInfo>,
        interactive: bool,
        settings: RecordingSettings,
    ) {
        let new_pending = pending.iter().any(|item| {
            !self
                .pending
                .iter()
                .any(|old| old.temp_path == item.temp_path)
        });
        self.status = status;
        self.pending = pending;
        self.interactive = interactive;
        self.settings = settings;
        if new_pending {
            self.expanded = true;
        }
        self.dirty = true;
    }

    pub fn set_capabilities(&mut self, capabilities: HudCapabilities) {
        self.capabilities = capabilities;
        self.dirty = true;
    }

    pub fn set_settings(&mut self, settings: RecordingSettings) {
        if self.settings != settings {
            self.settings = settings;
            self.dirty = true;
        }
    }

    pub fn status(&self) -> Option<&RecordingStatus> {
        self.status.as_ref()
    }

    pub fn pending(&self) -> &[PendingRecordingInfo] {
        &self.pending
    }

    pub fn is_interactive(&self) -> bool {
        self.interactive
    }

    pub fn confirming_discard(&self) -> bool {
        self.confirm.is_some()
    }

    /// 退出丢弃二次确认弹窗（用于 Esc 快捷键闭环，确保取消确认而非误丢弃）。
    pub fn cancel_discard_confirm(&mut self) -> bool {
        if self.confirm.take().is_some() {
            self.dirty = true;
            true
        } else {
            false
        }
    }

    pub fn is_expanded(&self) -> bool {
        self.expanded
    }

    pub fn preview(&self) -> Option<&PreviewState> {
        self.preview.as_ref()
    }

    pub fn notice_text(&self) -> Option<&str> {
        self.notice.as_ref().map(|notice| notice.text.as_str())
    }

    /// 运行时装上刚停止的临时成片；同一路径不重复解码。
    pub fn set_preview(&mut self, info: RecordingPreviewInfo) {
        if self
            .preview
            .as_ref()
            .is_some_and(|preview| preview.path == Path::new(&info.temp_path))
        {
            return;
        }
        let path = PathBuf::from(&info.temp_path);
        let (video, error) = match VideoView::open(&path, "") {
            Ok(video) => (Some(video), None),
            Err(error) => (None, Some(error.message())),
        };
        self.preview = Some(PreviewState {
            info,
            path,
            video,
            error,
        });
        self.expanded = true;
        self.dirty = true;
    }

    pub fn clear_preview(&mut self) {
        if self.preview.take().is_some() {
            self.dirty = true;
        }
    }

    pub fn note(&mut self, text: impl Into<String>, is_error: bool) {
        self.notice = Some(RecordNotice {
            text: text.into(),
            is_error,
        });
        self.dirty = true;
    }

    pub fn take_dirty(&mut self) -> bool {
        std::mem::take(&mut self.dirty)
    }

    pub fn clear_notice(&mut self) {
        if self.notice.take().is_some() {
            self.dirty = true;
        }
    }

    /// 控制条高度变化：运行时据此调整窗口内尺寸。
    pub fn take_size_request(&mut self) -> Option<Vec2> {
        let desired = Vec2::new(CONTROL_WIDTH, self.desired_height());
        if self.last_requested_size == Some(desired) {
            return None;
        }
        self.last_requested_size = Some(desired);
        Some(desired)
    }

    pub fn has_work(&self) -> bool {
        self.status.is_some() || self.preview.is_some() || !self.pending.is_empty()
    }

    pub fn toggle_expanded(&mut self) {
        self.expanded = !self.expanded;
        self.dirty = true;
    }

    pub fn set_expanded(&mut self, expanded: bool) {
        if self.expanded != expanded {
            self.expanded = expanded;
            self.dirty = true;
        }
    }

    fn phase(&self) -> Option<RecordingPhase> {
        self.status.as_ref().map(|status| status.phase)
    }

    fn reviewing(&self) -> bool {
        self.preview.is_some() || self.phase() == Some(RecordingPhase::Finished)
    }

    /// 会话已收尾、没有预览/待保存项，只剩错误提示：仍允许关闭控制条。
    fn idle_error(&self) -> bool {
        self.status.is_none()
            && self.preview.is_none()
            && self.pending.is_empty()
            && self.notice.as_ref().is_some_and(|notice| notice.is_error)
    }

    fn phase_label(&self) -> Option<String> {
        let phase = self.phase()?;
        if phase == RecordingPhase::Countdown {
            let label = self.t("record.status.countdown");
            return Some(
                match self.status.as_ref().and_then(|status| status.countdown_ms) {
                    Some(ms) => format!("{label} {}", countdown_seconds(ms)),
                    None => label,
                },
            );
        }
        let key = match phase {
            RecordingPhase::Ready => "record.status.ready",
            RecordingPhase::Countdown => unreachable!(),
            RecordingPhase::Recording => "record.status.recording",
            RecordingPhase::Paused => "record.status.paused",
            RecordingPhase::Finished => "record.status.finished",
            RecordingPhase::Failed => "record.status.failed",
        };
        Some(self.t(key))
    }

    fn format_and_fps(&self) -> (RecordFormat, u32) {
        let format = self
            .status
            .as_ref()
            .map(|status| status.format)
            .or_else(|| self.preview.as_ref().map(|preview| preview.info.format))
            .unwrap_or(self.settings.format);
        let fps = self
            .status
            .as_ref()
            .map(|status| status.fps)
            .or_else(|| self.preview.as_ref().map(|preview| preview.info.fps))
            .unwrap_or_else(|| resolve_recording_fps(format, self.settings.fps));
        (format, fps)
    }

    fn notice_line(&self) -> Option<(String, bool)> {
        if let Some(notice) = self.notice.as_ref() {
            return Some((notice.text.clone(), notice.is_error));
        }
        if let Some(error) = self.status.as_ref().and_then(|status| status.error.clone()) {
            return Some((error, true));
        }
        if let Some(preview) = self.preview.as_ref() {
            if let Some(error) = preview.error.clone() {
                return Some((error, true));
            }
            if preview.info.auto_stopped {
                return Some((self.t("toast.recording_auto_stopped"), false));
            }
        }
        if self.status.as_ref().is_some_and(|status| status.behind)
            && matches!(
                self.phase(),
                Some(RecordingPhase::Recording) | Some(RecordingPhase::Paused)
            )
        {
            return Some((self.t("record.hud.behind"), false));
        }
        if self.status.is_none() && !self.pending.is_empty() {
            return Some((self.t("record.pending.kept"), true));
        }
        if let Some(key) = self.capabilities.notice_key {
            return Some((self.t(key), false));
        }
        if hud_control_inside()
            && !self.capabilities.capture_protection
            && matches!(
                self.phase(),
                Some(RecordingPhase::Ready)
                    | Some(RecordingPhase::Recording)
                    | Some(RecordingPhase::Paused)
            )
        {
            return Some((self.t("record.hud.fullscreen_inside"), false));
        }
        None
    }

    pub fn desired_height(&self) -> f32 {
        let mut base = match self.phase() {
            Some(RecordingPhase::Ready) => READY_COMPACT_HEIGHT,
            Some(RecordingPhase::Recording) | Some(RecordingPhase::Paused) => {
                RECORDING_COMPACT_HEIGHT
            }
            _ => COMPACT_HEIGHT,
        };
        if self.options_open {
            base += match self.phase() {
                Some(RecordingPhase::Ready) => 68.0,
                Some(RecordingPhase::Recording) | Some(RecordingPhase::Paused) => 36.0,
                _ => 0.0,
            };
        }
        if !self.expanded {
            return base;
        }
        let mut height = base;
        if !self.pending.is_empty() {
            height += 26.0 + self.pending.len() as f32 * 44.0;
        }
        if self.preview.is_some() {
            height += 360.0;
        }
        if self.notice_line().is_some() {
            height += 24.0;
        }
        height.clamp(base, EXPANDED_MAX_HEIGHT)
    }
}

/// 倒计时剩余毫秒按秒向上取整：3-2-1 期间至少显示 1，避免闪出 0。
pub fn countdown_seconds(milliseconds: u64) -> u64 {
    milliseconds.div_ceil(1000).max(1)
}

/// 展开/收起按钮文案。字形只用当前字体已有的汉字或拉丁字母，避免缺字形。
pub fn expand_label(expanded: bool) -> String {
    let zh = matches!(crate::i18n::current(), crate::i18n::Language::ZhCn);
    match (expanded, zh) {
        (true, true) => "收起".into(),
        (true, false) => "Less".into(),
        (false, true) => "展开".into(),
        (false, false) => "More".into(),
    }
}

/// 控制条的重绘调度周期：仅在活跃录制/倒计时或预览播放/后台解码时轮询，
/// 暂停态与静态待机态返回 `None`，彻底停止 100ms 空转轮询。
pub(crate) fn repaint_interval(view: &RecordView) -> Option<Duration> {
    if view.exporting_progress.is_some() {
        return Some(Duration::from_millis(60));
    }
    if let Some(video) = view
        .preview
        .as_ref()
        .and_then(|preview| preview.video.as_ref())
    {
        if video.playback().is_playing() {
            return Some(Duration::from_millis(33));
        }
        if video.playback().is_decoding() {
            return Some(Duration::from_millis(16));
        }
    }
    match view.phase() {
        Some(RecordingPhase::Recording) | Some(RecordingPhase::Countdown) => {
            Some(Duration::from_millis(100))
        }
        _ => None,
    }
}

/// 画紧凑脉冲胶囊控制条与播放器预览卡。返回用户动作；不修改核心状态。
pub fn record_ui(ui: &mut Ui, view: &mut RecordView) -> RecordOutcome {
    let mut commands = Vec::new();
    let mut close = false;
    let now = Instant::now();
    let palette = Palette::from_ui(ui);
    let (format, fps) = view.format_and_fps();
    let status = view.status.clone();
    let phase = status.as_ref().map(|status| status.phase);

    Frame::new()
        .fill(palette.elevated)
        .stroke(Stroke::new(1.0, palette.line_strong))
        .corner_radius(CornerRadius::same(14))
        .inner_margin(Margin::symmetric(12, 6))
        .show(ui, |ui| {
            ui.set_min_height(ui.available_height());
            ui.spacing_mut().item_spacing.y = 4.0;
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                // 顶部抓手：按住拖动即可自由移动控制条（保留手动偏移位置）。
                let (grip_rect, grip_resp) =
                    ui.allocate_exact_size(Vec2::new(14.0, 20.0), egui::Sense::drag());
                let grip_color = if grip_resp.hovered() || grip_resp.dragged() {
                    palette.ink
                } else {
                    palette.muted
                };
                for row in 0..3 {
                    for col in 0..2 {
                        let cx = grip_rect.left() + 4.5 + col as f32 * 5.0;
                        let cy = grip_rect.top() + 5.0 + row as f32 * 5.0;
                        ui.painter()
                            .circle_filled(egui::pos2(cx, cy), 1.25, grip_color);
                    }
                }
                if grip_resp.hovered() {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::Grab);
                }
                if grip_resp.drag_started() {
                    commands.push(RecordCommand::StartDrag);
                }
                grip_resp.on_hover_text(view.t("record.bar.drag_hint"));

                let (indicator, phase_color, pulse) = match phase {
                    Some(RecordingPhase::Recording) => (palette.danger, palette.danger, true),
                    Some(RecordingPhase::Paused) => (palette.warning, palette.warning, false),
                    Some(RecordingPhase::Failed) => (palette.danger, palette.danger, false),
                    Some(RecordingPhase::Finished) => (palette.success, palette.success, false),
                    Some(RecordingPhase::Ready) | Some(RecordingPhase::Countdown) => {
                        (palette.accent, palette.accent, false)
                    }
                    None if view.preview.is_some() => (palette.success, palette.success, false),
                    None => (palette.accent, palette.muted, false),
                };
                let (r, _) = ui.allocate_exact_size(Vec2::splat(16.0), egui::Sense::hover());
                let pulse_factor = if pulse {
                    let t = ui.input(|i| i.time) as f32;
                    0.55 + 0.45 * (t * 4.5).sin()
                } else {
                    0.35
                };
                let halo_radius = 6.5 + 2.0 * pulse_factor;
                ui.painter().circle_filled(
                    r.center(),
                    halo_radius,
                    indicator.gamma_multiply(0.14 + 0.14 * pulse_factor),
                );
                ui.painter().circle_filled(r.center(), 4.2, indicator);

                let elapsed = status.as_ref().map(|status| status.elapsed_ms).unwrap_or(0);
                let limit = MAX_RECORDING_MS;
                let timer_tip = if matches!(
                    phase,
                    Some(RecordingPhase::Recording) | Some(RecordingPhase::Paused)
                ) {
                    format!(
                        "{}\n{}",
                        view.t("record.bar.time_title"),
                        view.t("record.hud.keys_hint")
                    )
                } else {
                    view.t("record.bar.time_title")
                };
                ui.label(
                    RichText::new(format!("{} / {}", format_time(elapsed), format_time(limit)))
                        .font(FontId::monospace(14.0))
                        .strong()
                        .color(palette.ink),
                )
                .on_hover_text(timer_tip);
                if let Some(label) = view.phase_label() {
                    ui.label(RichText::new(label).small().strong().color(phase_color));
                }
                ui.label(
                    RichText::new(format!(
                        "{} · {}",
                        format.label(),
                        view.tp("record.bar.fps", &[("fps", &fps.to_string())])
                    ))
                    .small()
                    .color(palette.muted),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let zh = matches!(view.current_language(), crate::i18n::Language::ZhCn);
                    let expand = match (view.expanded, zh) {
                        (true, true) => "收起",
                        (true, false) => "Less",
                        (false, true) => "展开",
                        (false, false) => "More",
                    };
                    if design::icon_button(ui, if view.expanded { "up" } else { "down" }, expand)
                        .clicked()
                    {
                        commands.push(RecordCommand::ToggleExpanded);
                    }
                });
            });

            let reviewing = view.reviewing();
            let cancelling = matches!(
                phase,
                Some(RecordingPhase::Ready) | Some(RecordingPhase::Countdown)
            );
            let paused = phase == Some(RecordingPhase::Paused);
            let recording = phase == Some(RecordingPhase::Recording);
            let failed = phase == Some(RecordingPhase::Failed);
            let idle_error = view.idle_error();
            let has_options = matches!(
                phase,
                Some(RecordingPhase::Ready)
                    | Some(RecordingPhase::Recording)
                    | Some(RecordingPhase::Paused)
            );

            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                if recording
                    && design::action(ui, "pause", &view.t("record.bar.pause"), false)
                        .on_hover_text(view.t("record.bar.pause_title"))
                        .clicked()
                {
                    commands.push(RecordCommand::Pause);
                }
                if paused
                    && design::action(ui, "play", &view.t("record.bar.resume"), false)
                        .on_hover_text(view.t("record.bar.resume_title"))
                        .clicked()
                {
                    commands.push(RecordCommand::Resume);
                }
                if matches!(phase, Some(RecordingPhase::Ready))
                    && ui
                        .add(design::primary(ui, view.t("record.bar.start_ready")))
                        .clicked()
                {
                    commands.push(RecordCommand::Start);
                }
                if !reviewing && !failed && !idle_error {
                    let label = if cancelling {
                        view.t("record.bar.cancel")
                    } else {
                        view.t("record.bar.stop")
                    };
                    let stop = if cancelling {
                        egui::Button::new(RichText::new(label).color(palette.ink))
                    } else {
                        let on_danger = Palette::on_accent_for(palette.danger, palette.is_dark);
                        egui::Button::new(
                            RichText::new(label)
                                .strong()
                                .variation("wght", 600.0)
                                .color(on_danger),
                        )
                        .fill(palette.danger)
                    };
                    let button = ui.add_enabled(
                        status.is_some(),
                        stop.min_size(egui::vec2(82.0, 30.0))
                            .corner_radius(CornerRadius::same(15)),
                    );
                    if button
                        .on_hover_text(if cancelling {
                            view.t("record.bar.cancel_title")
                        } else {
                            view.t("record.bar.stop_save_title")
                        })
                        .clicked()
                    {
                        commands.push(RecordCommand::Stop);
                    }
                }
                if reviewing {
                    if let Some(progress) = view.exporting_progress {
                        let pct = (progress.clamp(0.0, 1.0) * 100.0).round() as u32;
                        ui.label(
                            RichText::new(view.tp(
                                "record.export.progress",
                                &[("percent", &pct.to_string())],
                            ))
                            .small()
                            .strong()
                            .color(palette.accent),
                        );
                        if ui
                            .add(
                                egui::Button::new(
                                    RichText::new(view.t("record.bar.cancel"))
                                        .color(palette.danger),
                                )
                                .fill(palette.danger_soft)
                                .corner_radius(CornerRadius::same(9))
                                .min_size(egui::vec2(64.0, 30.0)),
                            )
                            .clicked()
                        {
                            commands.push(RecordCommand::CancelExport);
                        }
                    } else {
                        if ui
                            .add(design::primary(ui, view.t("record.bar.save")))
                            .on_hover_text(view.t("record.bar.save_title"))
                            .clicked()
                        {
                            commands.push(RecordCommand::SavePreview);
                        }
                        if ui
                            .add(
                                egui::Button::new(
                                    RichText::new(view.t("record.pending.discard"))
                                        .color(palette.danger),
                                )
                                .fill(palette.danger_soft)
                                .corner_radius(CornerRadius::same(9))
                                .min_size(egui::vec2(72.0, 32.0)),
                            )
                            .clicked()
                        {
                            view.confirm = Some(DiscardTarget::Preview);
                            view.dirty = true;
                        }
                    }
                }
                if (failed || idle_error)
                    && ui
                        .add(
                            egui::Button::new(
                                RichText::new(view.t("record.bar.close")).color(palette.ink),
                            )
                            .corner_radius(CornerRadius::same(9))
                            .min_size(egui::vec2(72.0, 30.0)),
                        )
                        .on_hover_text(view.t("record.bar.failed_close_title"))
                        .clicked()
                {
                    close = true;
                }
                if matches!(
                    phase,
                    Some(RecordingPhase::Recording) | Some(RecordingPhase::Paused)
                ) {
                    let draw = if view.interactive {
                        view.t("record.bar.draw_done")
                    } else {
                        view.t("record.bar.draw")
                    };
                    if design::action(ui, "edit", &draw, view.interactive)
                        .on_hover_text(if view.interactive {
                            view.t("record.bar.draw_done_title")
                        } else {
                            view.t("record.bar.draw_enter_title")
                        })
                        .clicked()
                    {
                        commands.push(RecordCommand::Annotate(!view.interactive));
                    }
                }
                if has_options {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let opt_label = view.t("record.bar.options");
                        if options_toggle_button(ui, palette, &opt_label, view.options_open)
                            .clicked()
                        {
                            view.options_open = !view.options_open;
                            view.dirty = true;
                        }
                    });
                }
            });

            if view.options_open && has_options {
                ui.add_space(2.0);
                if matches!(phase, Some(RecordingPhase::Ready)) {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 3.0;
                        for candidate in [RecordFormat::Mp4, RecordFormat::Gif, RecordFormat::Webp]
                        {
                            let selected = format == candidate;
                            if design::choice(ui, candidate.label(), selected, None).clicked()
                                && !selected
                            {
                                commands.push(RecordCommand::SetConfig {
                                    format: candidate,
                                    fps,
                                });
                            }
                        }
                        ui.separator();
                        for candidate_fps in crate::settings::RECORDING_FPS_CHOICES {
                            let selected = fps == candidate_fps;
                            let label = format!("{candidate_fps}fps");
                            if design::choice(ui, &label, selected, None).clicked() && !selected {
                                commands.push(RecordCommand::SetConfig {
                                    format,
                                    fps: candidate_fps,
                                });
                            }
                        }
                    });
                }
                let clicks_supported = crate::record::input_overlay::clicks_supported();
                let keys_supported = crate::record::input_overlay::keystrokes_supported();
                let clicks_label = view.t("record.bar.clicks");
                let clicks_title = view.t("record.bar.clicks_title");
                let keys_label = view.t("record.bar.keys");
                let keys_title = view.t("record.bar.keys_title");
                let unsupported_text = view.t("record.input_overlay.unsupported");
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    let mut clicks_val = clicks_supported && view.highlight_clicks;
                    let clicks_resp = ui
                        .add_enabled(
                            clicks_supported,
                            egui::Checkbox::new(&mut clicks_val, &clicks_label),
                        )
                        .on_hover_text(&clicks_title)
                        .on_disabled_hover_text(&unsupported_text);
                    if clicks_supported && clicks_resp.changed() {
                        view.highlight_clicks = clicks_val;
                        view.dirty = true;
                        commands.push(RecordCommand::SetHighlightClicks(view.highlight_clicks));
                    }
                    let mut keys_val = keys_supported && view.show_keystrokes;
                    let keys_resp = ui
                        .add_enabled(
                            keys_supported,
                            egui::Checkbox::new(&mut keys_val, &keys_label),
                        )
                        .on_hover_text(&keys_title)
                        .on_disabled_hover_text(&unsupported_text);
                    if keys_supported && keys_resp.changed() {
                        view.show_keystrokes = keys_val;
                        view.dirty = true;
                        commands.push(RecordCommand::SetShowKeystrokes(view.show_keystrokes));
                    }
                    if !clicks_supported || !keys_supported {
                        ui.label(
                            RichText::new(&unsupported_text)
                                .small()
                                .color(palette.muted),
                        );
                    }
                });
            }

            if let Some((text, error)) = view.notice_line() {
                let duplicated_in_preview = view.expanded
                    && view
                        .preview
                        .as_ref()
                        .and_then(|preview| preview.error.as_deref())
                        == Some(text.as_str());
                if !duplicated_in_preview {
                    let color = if error { palette.danger } else { palette.muted };
                    ui.add(egui::Label::new(RichText::new(&text).small().color(color)).truncate())
                        .on_hover_text(text);
                }
            }

            if view.expanded {
                ui.add_space(2.0);
                ui.separator();
                egui::ScrollArea::vertical()
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing.y = 6.0;
                        if !view.pending.is_empty() {
                            ui.label(
                                RichText::new(i18n::tp(
                                    "record.pending.title",
                                    &[("count", &view.pending.len().to_string())],
                                ))
                                .strong()
                                .color(palette.ink),
                            );
                            let mut retry = None;
                            for pending in view.pending.clone() {
                                ui.horizontal(|ui| {
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            ui.spacing_mut().item_spacing.x = 4.0;
                                            if ui
                                                .button(i18n::t("record.pending.discard"))
                                                .clicked()
                                            {
                                                view.confirm = Some(DiscardTarget::Pending(
                                                    pending.temp_path.clone(),
                                                ));
                                                view.dirty = true;
                                            }
                                            if ui.button(i18n::t("record.pending.retry")).clicked()
                                            {
                                                retry = Some(pending.temp_path.clone());
                                            }
                                            ui.with_layout(
                                                egui::Layout::left_to_right(egui::Align::Center),
                                                |ui| {
                                                    ui.vertical(|ui| {
                                                        ui.spacing_mut().item_spacing.y = 1.0;
                                                        ui.add(
                                                            egui::Label::new(
                                                                RichText::new(&pending.file_name)
                                                                    .small()
                                                                    .color(palette.ink),
                                                            )
                                                            .truncate(),
                                                        )
                                                        .on_hover_text(&pending.file_name);
                                                        ui.add(
                                                            egui::Label::new(
                                                                RichText::new(format!(
                                                                    "{} · {} · {}×{}",
                                                                    pending.format.label(),
                                                                    format_time(
                                                                        pending.duration_ms
                                                                    ),
                                                                    pending.width,
                                                                    pending.height
                                                                ))
                                                                .small()
                                                                .color(palette.muted),
                                                            )
                                                            .truncate(),
                                                        );
                                                    });
                                                },
                                            );
                                        },
                                    );
                                });
                            }
                            if let Some(path) = retry {
                                commands.push(RecordCommand::RetrySave(path));
                            }
                            if view.preview.is_some() {
                                ui.separator();
                            }
                        }

                        let preview_title = view.t("record.preview.title");
                        if let Some(preview) = view.preview.as_mut() {
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(&preview_title)
                                        .strong()
                                        .color(palette.ink),
                                );
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        ui.label(
                                            RichText::new(format!(
                                                "{} · {} · {}×{}",
                                                preview.info.format.label(),
                                                format_time(preview.info.duration_ms),
                                                preview.info.width,
                                                preview.info.height
                                            ))
                                            .small()
                                            .color(palette.muted),
                                        );
                                    },
                                );
                            });
                            if let Some(video) = preview.video.as_mut() {
                                video.ui(ui, now);
                            } else if let Some(error) = preview.error.as_deref() {
                                ui.label(RichText::new(error).small().color(palette.danger));
                            }
                        }
                    });
            }
        });

    if let Some(target) = view.confirm.clone() {
        let title = match &target {
            DiscardTarget::Preview => i18n::t("record.pending.discard_title"),
            DiscardTarget::Pending(_) => i18n::t("record.pending.discard_title"),
        };
        let modal = egui::Modal::new(Id::unique("cropmark-record-discard")).show(ui.ctx(), |ui| {
            ui.set_width(280.0);
            ui.heading(title);
            ui.label(
                RichText::new(i18n::t("record.pending.discard_confirm_title"))
                    .color(palette.muted),
            );
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                let on_danger = Palette::on_accent_for(palette.danger, palette.is_dark);
                if ui
                    .add(
                        egui::Button::new(
                            RichText::new(i18n::t("record.pending.discard_confirm"))
                                .strong()
                                .color(on_danger),
                        )
                        .fill(palette.danger)
                        .corner_radius(CornerRadius::same(8)),
                    )
                    .clicked()
                {
                    match target.clone() {
                        DiscardTarget::Preview => commands.push(RecordCommand::DiscardPreview),
                        DiscardTarget::Pending(path) => {
                            commands.push(RecordCommand::DiscardPending(path))
                        }
                    }
                    view.confirm = None;
                    view.dirty = true;
                }
                if ui.button(i18n::t("record.bar.cancel")).clicked() {
                    view.confirm = None;
                    view.dirty = true;
                }
            });
        });
        if modal.should_close() {
            view.confirm = None;
            view.dirty = true;
        }
    }

    view.focused = ui.ctx().memory(|memory| memory.focused());
    if let Some(interval) = repaint_interval(view) {
        ui.ctx().request_repaint_after(interval);
    }
    if close {
        return RecordOutcome::Close;
    }
    if commands.is_empty() {
        RecordOutcome::None
    } else {
        RecordOutcome::Commands(commands)
    }
}

fn options_toggle_button(
    ui: &mut Ui,
    palette: Palette,
    label: &str,
    selected: bool,
) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(30.0), egui::Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::selected(
            egui::accesskit::Role::Button,
            ui.is_enabled(),
            selected,
            label,
        )
    });
    let active = selected || response.hovered() || response.has_focus();
    if active {
        ui.painter().rect_filled(rect, 8, palette.accent_soft);
    }
    if response.has_focus() {
        ui.painter().rect_stroke(
            rect,
            8,
            Stroke::new(1.5, palette.accent),
            egui::StrokeKind::Inside,
        );
    }
    design::paint(
        ui,
        "settings",
        rect.center(),
        Vec2::splat(17.0),
        if active { palette.accent } else { palette.muted },
    );
    response
        .on_hover_text(label)
        .on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// 把待处理录制转成视图展示信息。
pub fn pending_views(outputs: &[RecordingOutput]) -> Vec<PendingRecordingInfo> {
    outputs.iter().map(pending_info).collect()
}

/// worker 自己收尾（自动停止或连续抓帧失败）时控制条应显示的说明。
///
/// 正常停止由用户触发，不额外提示；自动停止与中断必须有可读原因，否则
/// 预览出现时用户不知道录制为什么结束。
pub fn stop_notice(output: &RecordingOutput) -> Option<(String, bool)> {
    if let Some(detail) = output.interrupted.as_ref() {
        return Some((
            format!("{} {detail}", i18n::t("record.status.failed")),
            true,
        ));
    }
    if output.auto_stopped {
        return Some((i18n::t("toast.recording_auto_stopped"), false));
    }
    None
}

/// 停止结果对应的预览信息。
pub fn preview_info(output: &RecordingOutput) -> RecordingPreviewInfo {
    RecordingPreviewInfo {
        temp_path: output.temp_path.to_string_lossy().into_owned(),
        format: output.format,
        width: output.width,
        height: output.height,
        duration_ms: output.duration_ms,
        fps: output.fps,
        auto_stopped: output.auto_stopped,
    }
}

pub fn preview_path(info: &RecordingPreviewInfo) -> &Path {
    Path::new(&info.temp_path)
}

/// R9: 独立宽屏录屏预览与剪辑窗状态（`WindowKey::RecordPreview`）。
/// 替代旧 420px 控制条内 84–148px 局促预览，充分展示视频舞台、裁剪条与完整交付链路。
pub struct RecordPreviewView {
    preview: Option<PreviewState>,
    pending: Vec<PendingRecordingInfo>,
    exporting_progress: Option<f32>,
    notice: Option<RecordNotice>,
    confirm: Option<DiscardTarget>,
    drag_origin: Option<egui::Pos2>,
    drag_triggered: bool,
    dirty: bool,
}

impl Default for RecordPreviewView {
    fn default() -> Self {
        Self::new()
    }
}

impl RecordPreviewView {
    pub fn new() -> Self {
        Self {
            preview: None,
            pending: Vec::new(),
            exporting_progress: None,
            notice: None,
            confirm: None,
            drag_origin: None,
            drag_triggered: false,
            dirty: true,
        }
    }

    pub fn set_preview(&mut self, info: RecordingPreviewInfo) {
        if self
            .preview
            .as_ref()
            .is_some_and(|preview| preview.path == Path::new(&info.temp_path))
        {
            return;
        }
        let path = PathBuf::from(&info.temp_path);
        let (video, error) = match VideoView::open(&path, "") {
            Ok(video) => (Some(video), None),
            Err(error) => (None, Some(error.message())),
        };
        self.preview = Some(PreviewState {
            info,
            path,
            video,
            error,
        });
        self.dirty = true;
    }

    pub fn clear_preview(&mut self) {
        if self.preview.take().is_some() {
            self.dirty = true;
        }
    }

    pub fn preview(&self) -> Option<&PreviewState> {
        self.preview.as_ref()
    }

    pub fn preview_export_options(&self) -> Option<crate::record::RecordExportOptions> {
        self.preview
            .as_ref()
            .and_then(|preview| preview.video.as_ref())
            .map(VideoView::export_options)
    }

    pub fn set_pending(&mut self, pending: Vec<PendingRecordingInfo>) {
        let changed = self.pending.len() != pending.len()
            || self
                .pending
                .iter()
                .zip(&pending)
                .any(|(a, b)| a.temp_path != b.temp_path);
        if changed {
            self.pending = pending;
            self.dirty = true;
        }
    }

    pub fn pending(&self) -> &[PendingRecordingInfo] {
        &self.pending
    }

    pub fn set_exporting_progress(&mut self, progress: Option<f32>) {
        if self.exporting_progress != progress {
            self.exporting_progress = progress;
            self.dirty = true;
        }
    }

    pub fn note(&mut self, text: impl Into<String>, is_error: bool) {
        self.notice = Some(RecordNotice {
            text: text.into(),
            is_error,
        });
        self.dirty = true;
    }

    pub fn clear_notice(&mut self) {
        if self.notice.take().is_some() {
            self.dirty = true;
        }
    }

    pub fn confirming_discard(&self) -> bool {
        self.confirm.is_some()
    }

    pub fn cancel_discard_confirm(&mut self) -> bool {
        if self.confirm.take().is_some() {
            self.dirty = true;
            true
        } else {
            false
        }
    }

    pub fn take_dirty(&mut self) -> bool {
        std::mem::take(&mut self.dirty)
    }

    pub fn has_work(&self) -> bool {
        self.preview.is_some() || !self.pending.is_empty()
    }
}

pub(crate) fn preview_repaint_interval(view: &RecordPreviewView) -> Option<Duration> {
    if view.exporting_progress.is_some() {
        return Some(Duration::from_millis(60));
    }
    if let Some(video) = view
        .preview
        .as_ref()
        .and_then(|preview| preview.video.as_ref())
    {
        if video.playback().is_playing() {
            return Some(Duration::from_millis(33));
        }
        if video.playback().is_decoding() {
            return Some(Duration::from_millis(16));
        }
    }
    None
}

/// R9: 独立宽屏录屏预览与剪辑窗渲染入口。
///
/// 使用固定顶栏（`Panel::top`）与固定底部交付动作栏（`Panel::bottom`），中间
/// `CentralPanel` 独占剩余高度承载 `VideoView`，确保在默认 `880×620`（含 MP4
/// 跨格式胶囊）与最小 `640×440` 尺寸下交付按钮永远完全位于视口内不被裁切。
pub fn record_preview_ui(ui: &mut Ui, view: &mut RecordPreviewView) -> RecordOutcome {
    const DRAG_OUT_THRESHOLD: f32 = 6.0;
    let mut commands = Vec::new();
    let mut close = false;
    let now = Instant::now();
    let palette = Palette::from_ui(ui);

    // 1. 固定顶栏：窗口标题 + 录屏元信息 + 可选状态提示
    egui::Panel::top("cropmark-record-preview-top")
        .resizable(false)
        .show_separator_line(false)
        .frame(
            Frame::new()
                .fill(palette.bg)
                .inner_margin(Margin {
                    left: 18,
                    right: 18,
                    top: 12,
                    bottom: 4,
                }),
        )
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 4.0;
            ui.horizontal(|ui| {
                design::panel_title(ui, "capture", i18n::t("record.preview.window_title"));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if let Some(preview) = view.preview.as_ref() {
                        ui.label(
                            RichText::new(format!(
                                "{} · {} · {}×{} · {} fps",
                                preview.info.format.label(),
                                format_time(preview.info.duration_ms),
                                preview.info.width,
                                preview.info.height,
                                preview.info.fps,
                            ))
                            .font(FontId::monospace(12.0))
                            .color(palette.muted),
                        );
                    }
                });
            });

            if let Some(notice) = view.notice.as_ref() {
                let color = if notice.is_error {
                    palette.danger
                } else {
                    palette.muted
                };
                ui.label(RichText::new(&notice.text).small().color(color));
            } else if let Some(preview) = view.preview.as_ref() {
                if preview.info.auto_stopped {
                    ui.label(
                        RichText::new(i18n::t("toast.recording_auto_stopped"))
                            .small()
                            .color(palette.warning),
                    );
                }
            }
        });

    // 2. 固定底栏：待处理失败录像（若存在） + 交付动作条
    egui::Panel::bottom("cropmark-record-preview-bottom")
        .resizable(false)
        .show_separator_line(false)
        .frame(
            Frame::new()
                .fill(palette.bg)
                .inner_margin(Margin {
                    left: 18,
                    right: 18,
                    top: 4,
                    bottom: 12,
                }),
        )
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 6.0;

            // 待处理失败录像（若存在）
            if !view.pending.is_empty() {
                ui.separator();
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        RichText::new(i18n::tp(
                            "record.pending.title",
                            &[("count", &view.pending.len().to_string())],
                        ))
                        .small()
                        .strong()
                        .color(palette.ink),
                    );
                    let mut retry = None;
                    for pending in view.pending.clone() {
                        ui.label(
                            RichText::new(&pending.file_name)
                                .small()
                                .color(palette.muted),
                        );
                        if ui.small_button(i18n::t("record.pending.retry")).clicked() {
                            retry = Some(pending.temp_path.clone());
                        }
                        if ui.small_button(i18n::t("record.pending.discard")).clicked() {
                            view.confirm = Some(DiscardTarget::Pending(pending.temp_path.clone()));
                            view.dirty = true;
                        }
                    }
                    if let Some(path) = retry {
                        commands.push(RecordCommand::RetrySave(path));
                    }
                });
            }

            ui.separator();
            // 底部交付动作条：放弃 / 拖出文件 / 复制文件 / 一键快存 / 另存为
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                if let Some(progress) = view.exporting_progress {
                    let pct = (progress.clamp(0.0, 1.0) * 100.0).round() as u32;
                    ui.label(
                        RichText::new(i18n::tp(
                            "record.export.progress",
                            &[("percent", &pct.to_string())],
                        ))
                        .strong()
                        .color(palette.accent),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .add(
                                egui::Button::new(
                                    RichText::new(i18n::t("record.bar.cancel"))
                                        .color(palette.danger),
                                )
                                .fill(palette.danger_soft)
                                .corner_radius(CornerRadius::same(9))
                                .min_size(Vec2::new(76.0, 32.0)),
                            )
                            .clicked()
                        {
                            commands.push(RecordCommand::CancelExport);
                        }
                    });
                } else if view.preview.is_some() {
                    if ui
                        .add(
                            egui::Button::new(
                                RichText::new(i18n::t("record.pending.discard"))
                                    .color(palette.danger),
                            )
                            .fill(palette.danger_soft)
                            .corner_radius(CornerRadius::same(9))
                            .min_size(Vec2::new(72.0, 32.0)),
                        )
                        .clicked()
                    {
                        view.confirm = Some(DiscardTarget::Preview);
                        view.dirty = true;
                    }

                    // 拖出文件：仅在主按键按住拖动达到阈值（>= 6px）时触发原生文件拖出，
                    // 不响应松手后的 clicked()，遵循 macOS/Win/Linux 拖拽开始事件约束。
                    let drag_btn = ui
                        .add(
                            egui::Button::new(
                                RichText::new(i18n::t("record.preview.drag_out"))
                                    .color(palette.ink),
                            )
                            .corner_radius(CornerRadius::same(9))
                            .min_size(Vec2::new(82.0, 32.0))
                            .sense(egui::Sense::click_and_drag()),
                        )
                        .on_hover_text(i18n::t("pin.toolbar.drag_out_title"));
                    let dragging = drag_btn.dragged_by(egui::PointerButton::Primary);
                    let drag_btn = drag_btn.on_hover_cursor(if dragging {
                        egui::CursorIcon::Grabbing
                    } else {
                        egui::CursorIcon::Grab
                    });
                    if dragging {
                        ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
                    }
                    if drag_btn.drag_started_by(egui::PointerButton::Primary) {
                        view.drag_origin =
                            ui.input(|i| i.pointer.press_origin().or(i.pointer.interact_pos()));
                        view.drag_triggered = false;
                    }
                    if dragging
                        && ui.input(|i| i.pointer.primary_down())
                        && !view.drag_triggered
                    {
                        if let (Some(origin), Some(curr)) =
                            (view.drag_origin, ui.input(|i| i.pointer.interact_pos()))
                        {
                            if origin.distance(curr) >= DRAG_OUT_THRESHOLD {
                                view.drag_triggered = true;
                                commands.push(RecordCommand::DragOutPreview);
                            }
                        }
                    }
                    if !ui.input(|i| i.pointer.primary_down()) {
                        view.drag_origin = None;
                        view.drag_triggered = false;
                    }

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        if ui
                            .add(design::primary(ui, i18n::t("record.bar.save")))
                            .on_hover_text(i18n::t("record.bar.save_title"))
                            .clicked()
                        {
                            commands.push(RecordCommand::SavePreview);
                        }
                        if design::action(
                            ui,
                            "save",
                            &i18n::t("record.preview.quick_save"),
                            false,
                        )
                        .clicked()
                        {
                            commands.push(RecordCommand::QuickSavePreview);
                        }
                        if design::action(
                            ui,
                            "copy",
                            &i18n::t("record.preview.copy_file"),
                            false,
                        )
                        .clicked()
                        {
                            commands.push(RecordCommand::CopyPreviewFile);
                        }
                    });
                } else if ui.button(i18n::t("record.bar.close")).clicked() {
                    close = true;
                }
            });
        });

    // 3. 中央舞台区：独占剩余高度承载视频播放器与裁剪/导出控件
    egui::CentralPanel::default()
        .frame(
            Frame::new()
                .fill(palette.bg)
                .inner_margin(Margin {
                    left: 18,
                    right: 18,
                    top: 4,
                    bottom: 4,
                }),
        )
        .show(ui, |ui| {
            if let Some(preview) = view.preview.as_mut() {
                if let Some(video) = preview.video.as_mut() {
                    video.ui(ui, now);
                } else if let Some(error) = preview.error.as_deref() {
                    ui.centered_and_justified(|ui| {
                        ui.label(RichText::new(error).color(palette.danger));
                    });
                }
            } else {
                ui.centered_and_justified(|ui| {
                    ui.label(
                        RichText::new(i18n::t("record.preview.loading")).color(palette.muted),
                    );
                });
            }
        });

    if let Some(target) = view.confirm.clone() {
        let modal = egui::Modal::new(Id::unique("cropmark-record-preview-discard")).show(
            ui.ctx(),
            |ui| {
                ui.set_width(300.0);
                ui.heading(i18n::t("record.pending.discard_title"));
                ui.label(
                    RichText::new(i18n::t("record.pending.discard_confirm_title"))
                        .color(palette.muted),
                );
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    let on_danger = Palette::on_accent_for(palette.danger, palette.is_dark);
                    if ui
                        .add(
                            egui::Button::new(
                                RichText::new(i18n::t("record.pending.discard_confirm"))
                                    .strong()
                                    .color(on_danger),
                            )
                            .fill(palette.danger)
                            .corner_radius(CornerRadius::same(8)),
                        )
                        .clicked()
                    {
                        match target.clone() {
                            DiscardTarget::Preview => commands.push(RecordCommand::DiscardPreview),
                            DiscardTarget::Pending(path) => {
                                commands.push(RecordCommand::DiscardPending(path))
                            }
                        }
                        view.confirm = None;
                        view.dirty = true;
                    }
                    if ui.button(i18n::t("record.bar.cancel")).clicked() {
                        view.confirm = None;
                        view.dirty = true;
                    }
                });
            },
        );
        if modal.should_close() {
            view.confirm = None;
            view.dirty = true;
        }
    }

    if let Some(interval) = preview_repaint_interval(view) {
        ui.ctx().request_repaint_after(interval);
    }
    if close {
        return RecordOutcome::Close;
    }
    if commands.is_empty() {
        RecordOutcome::None
    } else {
        RecordOutcome::Commands(commands)
    }
}
