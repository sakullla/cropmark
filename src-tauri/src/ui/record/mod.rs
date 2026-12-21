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

#[cfg(test)]
mod tests;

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

use super::design::{self, BadgeTone};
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
    /// native chrome 规划后的捕获矩形：边框、工具行、提示与控制条都在它之外。
    capture: crate::record::RecordRegion,
    /// 控制条逻辑屏幕矩形 `(x, y, width, height)`。
    control: (f64, f64, f64, f64),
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
pub fn park_preview(output: RecordingOutput) {
    *parked_lock() = Some(output);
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

/// 记录录制区域；`clear_hud_context` 在会话结束时收起边框。
pub fn set_hud_context(
    region: crate::record::RecordRegion,
    monitor: crate::capture::geometry::MonitorGeom,
) {
    let (capture, control) = match native_chrome::plan(region, &monitor) {
        Some(plan) => (plan.capture, screen_to_logical(plan.control, &monitor)),
        None => (region, fallback_control_bounds(region, &monitor)),
    };
    *context_lock() = Some(HudContext {
        region,
        monitor,
        capture,
        control,
    });
}

pub fn clear_hud_context() {
    *context_lock() = None;
}

/// native 宿主能力：winit 没有 `set_content_protected` 对应能力，窗口本身
/// 不能从录制画面里排除；录制引擎改用向内收的捕获矩形。能力标志必须与
/// 实际布局一致，否则 chrome 规划会误以为边框可以压在捕获帧边缘。
pub fn native_capabilities() -> HudCapabilities {
    let mut capabilities = capabilities_for(current_platform());
    capabilities.capture_protection = false;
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

/// 边框窗口的逻辑位置与尺寸（左上原点、逻辑像素）。
pub fn overlay_bounds() -> Option<(f64, f64, f64, f64)> {
    let context = context_lock();
    let context = context.as_ref()?;
    let scale = context_monitor_scale(context);
    Some((
        (f64::from(context.monitor.physical_x) + f64::from(context.region.x)) / scale,
        (f64::from(context.monitor.physical_y) + f64::from(context.region.y)) / scale,
        f64::from(context.region.width) / scale,
        f64::from(context.region.height) / scale,
    ))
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

/// 控制条的逻辑位置与尺寸：与 native chrome 规划一致，永远不进入捕获矩形。
pub fn control_bounds() -> Option<(f64, f64, f64, f64)> {
    context_lock().as_ref().map(|context| context.control)
}

/// 按实际内容高度放置控制条。控制条位于录制区域上方时向上展开，避免
/// 展开后的窗口压进捕获矩形；其余情况保持规划位置向下展开。
pub fn control_bounds_for_height(height: f32) -> Option<(f64, f64, f64, f64)> {
    let context = context_lock();
    let context = context.as_ref()?;
    let (x, y, width, planned_height) = context.control;
    let scale = context_monitor_scale(context);
    let display_top = (f64::from(context.monitor.physical_y) + f64::from(context.region.y)) / scale;
    let height = f64::from(height.max(1.0));
    let grow_up = y + planned_height <= display_top + 0.5;
    let y = if grow_up {
        (y + planned_height - height).max(f64::from(context.monitor.physical_y) / scale)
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
    (x, y, width, COMPACT_HEIGHT as f64)
}

pub const COMPACT_HEIGHT: f32 = 96.0;
pub const EXPANDED_MAX_HEIGHT: f32 = 420.0;
const CONTROL_WIDTH: f32 = 420.0;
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
    Annotate(bool),
    /// 录制中再标注的完整图元（物理像素，相对录制区域）。
    SetAnnotations(Vec<crate::annotate::Annotation>),
    SavePreview,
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
        let (video, error) = match VideoView::open(&path, info.format.label()) {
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
            let label = i18n::t("record.status.countdown");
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
        Some(i18n::t(key))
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
                return Some((i18n::t("toast.recording_auto_stopped"), false));
            }
        }
        if self.status.as_ref().is_some_and(|status| status.behind)
            && matches!(
                self.phase(),
                Some(RecordingPhase::Recording) | Some(RecordingPhase::Paused)
            )
        {
            return Some((i18n::t("record.hud.behind"), false));
        }
        if self.status.is_none() && !self.pending.is_empty() {
            return Some((i18n::t("record.pending.kept"), true));
        }
        if let Some(key) = self.capabilities.notice_key {
            return Some((i18n::t(key), false));
        }
        if matches!(
            self.phase(),
            Some(RecordingPhase::Recording) | Some(RecordingPhase::Paused)
        ) {
            return Some((i18n::t("record.hud.keys_hint"), false));
        }
        None
    }

    fn desired_height(&self) -> f32 {
        if !self.expanded {
            return COMPACT_HEIGHT;
        }
        let mut height = 96.0;
        if !self.pending.is_empty() {
            height += 22.0 + self.pending.len() as f32 * 32.0;
        }
        if self.preview.is_some() {
            height += 222.0;
        }
        if self.notice_line().is_some() {
            height += 36.0;
        }
        height.clamp(COMPACT_HEIGHT, EXPANDED_MAX_HEIGHT)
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
                let (indicator, tone, pulse) = match phase {
                    Some(RecordingPhase::Recording) => (palette.danger, BadgeTone::Danger, true),
                    Some(RecordingPhase::Paused) => (palette.warning, BadgeTone::Warning, false),
                    Some(RecordingPhase::Failed) => (palette.danger, BadgeTone::Danger, false),
                    Some(RecordingPhase::Finished) => (palette.success, BadgeTone::Success, false),
                    Some(RecordingPhase::Ready) | Some(RecordingPhase::Countdown) => {
                        (palette.accent, BadgeTone::Accent, false)
                    }
                    None if view.preview.is_some() => (palette.success, BadgeTone::Success, false),
                    None => (palette.accent, BadgeTone::Neutral, false),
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
                ui.label(
                    RichText::new(format!("{} / {}", format_time(elapsed), format_time(limit)))
                        .font(FontId::monospace(14.0))
                        .strong()
                        .color(palette.ink),
                )
                .on_hover_text(i18n::t("record.bar.time_title"));
                if let Some(label) = view.phase_label() {
                    design::status_badge(ui, &label, tone);
                }
                ui.label(
                    RichText::new(format!(
                        "{} · {}",
                        format.label(),
                        i18n::tp("record.bar.fps", &[("fps", &fps.to_string())])
                    ))
                    .small()
                    .color(palette.muted),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let expand = expand_label(view.expanded);
                    if design::icon_button(ui, if view.expanded { "up" } else { "down" }, &expand)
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

            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                if recording
                    && design::action(ui, "pause", &i18n::t("record.bar.pause"), false)
                        .on_hover_text(i18n::t("record.bar.pause_title"))
                        .clicked()
                {
                    commands.push(RecordCommand::Pause);
                }
                if paused
                    && design::action(ui, "play", &i18n::t("record.bar.resume"), false)
                        .on_hover_text(i18n::t("record.bar.resume_title"))
                        .clicked()
                {
                    commands.push(RecordCommand::Resume);
                }
                if matches!(phase, Some(RecordingPhase::Ready))
                    && ui
                        .add(design::primary(ui, i18n::t("record.bar.start_ready")))
                        .clicked()
                {
                    commands.push(RecordCommand::Start);
                }
                if !reviewing && !failed && !idle_error {
                    let label = if cancelling {
                        i18n::t("record.bar.cancel")
                    } else {
                        i18n::t("record.bar.stop")
                    };
                    let stop = if cancelling {
                        egui::Button::new(RichText::new(label).color(palette.ink))
                            .fill(palette.panel)
                            .stroke(Stroke::new(1.0, palette.line))
                    } else {
                        let on_danger = Palette::on_accent_for(palette.danger, palette.is_dark);
                        egui::Button::new(
                            RichText::new(label)
                                .strong()
                                .variation("wght", 600.0)
                                .color(on_danger),
                        )
                        .fill(palette.danger)
                        .stroke(Stroke::NONE)
                    };
                    let button = ui.add_enabled(
                        status.is_some(),
                        stop.min_size(egui::vec2(104.0, 30.0))
                            .corner_radius(CornerRadius::same(15)),
                    );
                    if button
                        .on_hover_text(if cancelling {
                            i18n::t("record.bar.cancel_title")
                        } else {
                            i18n::t("record.bar.stop_save_title")
                        })
                        .clicked()
                    {
                        commands.push(RecordCommand::Stop);
                    }
                }
                if reviewing {
                    if ui
                        .add(design::primary(ui, i18n::t("record.bar.save")))
                        .on_hover_text(i18n::t("record.bar.save_title"))
                        .clicked()
                    {
                        commands.push(RecordCommand::SavePreview);
                    }
                    if ui
                        .add(
                            egui::Button::new(
                                RichText::new(i18n::t("record.pending.discard"))
                                    .color(palette.danger),
                            )
                            .fill(palette.danger_soft)
                            .stroke(Stroke::new(1.0, palette.danger.gamma_multiply(0.35)))
                            .corner_radius(CornerRadius::same(9))
                            .min_size(egui::vec2(72.0, 32.0)),
                        )
                        .clicked()
                    {
                        view.confirm = Some(DiscardTarget::Preview);
                        view.dirty = true;
                    }
                }
                if (failed || idle_error)
                    && ui
                        .add(
                            egui::Button::new(
                                RichText::new(i18n::t("record.bar.close")).color(palette.ink),
                            )
                            .fill(palette.panel)
                            .stroke(Stroke::new(1.0, palette.line))
                            .corner_radius(CornerRadius::same(9))
                            .min_size(egui::vec2(72.0, 30.0)),
                        )
                        .on_hover_text(i18n::t("record.bar.failed_close_title"))
                        .clicked()
                {
                    close = true;
                }
                if matches!(
                    phase,
                    Some(RecordingPhase::Recording) | Some(RecordingPhase::Paused)
                ) {
                    let draw = if view.interactive {
                        i18n::t("record.bar.draw_done")
                    } else {
                        i18n::t("record.bar.draw")
                    };
                    if design::action(ui, "edit", &draw, view.interactive)
                        .on_hover_text(if view.interactive {
                            i18n::t("record.bar.draw_done_title")
                        } else {
                            i18n::t("record.bar.draw_enter_title")
                        })
                        .clicked()
                    {
                        commands.push(RecordCommand::Annotate(!view.interactive));
                    }
                }
            });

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
                if !view.pending.is_empty() {
                    Frame::new()
                        .fill(palette.card)
                        .stroke(Stroke::new(1.0, palette.line))
                        .corner_radius(CornerRadius::same(10))
                        .inner_margin(Margin::symmetric(10, 8))
                        .show(ui, |ui| {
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
                                    ui.label(
                                        RichText::new(&pending.file_name)
                                            .small()
                                            .color(palette.ink),
                                    );
                                    ui.label(
                                        RichText::new(format!(
                                            "{} · {} · {}×{}",
                                            pending.format.label(),
                                            format_time(pending.duration_ms),
                                            pending.width,
                                            pending.height
                                        ))
                                        .small()
                                        .color(palette.muted),
                                    );
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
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
                                        },
                                    );
                                });
                            }
                            if let Some(path) = retry {
                                commands.push(RecordCommand::RetrySave(path));
                            }
                        });
                }

                if let Some(preview) = view.preview.as_mut() {
                    Frame::new()
                        .fill(palette.card)
                        .stroke(Stroke::new(1.0, palette.line))
                        .corner_radius(CornerRadius::same(12))
                        .inner_margin(Margin::symmetric(10, 8))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(i18n::t("record.preview.title"))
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
                            ui.add_space(4.0);
                            if let Some(video) = preview.video.as_mut() {
                                video.ui(ui, now);
                            } else if let Some(error) = preview.error.as_deref() {
                                ui.label(RichText::new(error).small().color(palette.danger));
                            }
                        });
                }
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
                        .stroke(Stroke::NONE)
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
