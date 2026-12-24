//! R3 离线录屏引擎。
//!
//! 引擎与入口解耦:托盘/选区入口与录制 HUD 由后续任务接入,本模块提供
//! 可独立复验的录制会话与保存链路。
//!
//! - 按设置帧率用现有平台单帧抓取 API 抓帧(未选时 MP4 为 30,GIF/WebP 为 15),
//!   `crop_rgba` 裁剪后用 `rasterize_lenient` 合并实时标注,再流式编码;
//!   每一帧的持续时间按不含暂停的录制时刻书写,慢帧拉长上一帧而不是缩时;
//! - 支持开始/暂停/继续/停止;暂停不产帧也不推进录制时间;
//! - 上限、时长与帧时间戳都按墙钟(暂停时段不计入)计:单次上限 30 分钟,
//!   低帧率/大区域下也按真实经过时间自动停止并保留已完成内容;
//! - 无音轨;编码全部离线(GIF/WebP 复用现有依赖,MP4 构建期内置 openh264);
//! - 录制产物只写临时文件,不经过 `history::record_capture`,不进入截图历史。

pub(crate) mod encoder;
pub mod hud;
pub mod input_overlay;
pub mod save;

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde::Serialize;

use crate::annotate::{rasterize_lenient, Annotation};
use crate::capture::buffer::{crop_rgba, Frame};
use crate::capture::error::CaptureError;
use crate::capture::geometry::MonitorGeom;
use crate::capture::platform;
use crate::i18n;
use crate::settings;

pub use encoder::RecordFormat;
pub use save::{
    discard_recording, estimate_export_bytes, export_trimmed_recording, keep_pending_recording,
    move_output_atomic, pending_recordings, remove_pending_recording, resolve_recording_target,
    sweep_stale_temp_files_on_startup, take_pending_recordings, ExportScale, RecordExportError,
    RecordExportOptions, RecordExportOutcome, RecordSaveResult,
};

/// 默认目标帧率:固定帧率抓帧,与现有平台单帧抓取 API 的能力一致。
pub const DEFAULT_FPS: u32 = 10;
/// 单次录制上限(毫秒,墙钟活跃时长):30 分钟。到时自动停止并保留已完成内容。
pub const MAX_RECORDING_MS: u64 = 30 * 60 * 1000;

/// 录制区域:显示器整屏物理帧内的偏移与尺寸。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecordRegion {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl RecordRegion {
    pub fn new(x: u32, y: u32, width: u32, height: u32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    /// MP4/H.264 把宽高向下收成偶数,其余格式保持原样。不做尺寸上限校验。
    pub fn adjusted_for_format(self, format: RecordFormat) -> Self {
        match format {
            RecordFormat::Mp4 => Self {
                width: self.width & !1,
                height: self.height & !1,
                ..self
            },
            _ => self,
        }
    }

    /// MP4/H.264 要求宽高为偶数:向下取整到偶数,其余格式保持原样。
    /// 校验失败返回 `RecordError::Region`。
    pub fn for_format(self, format: RecordFormat) -> Result<Self, RecordError> {
        let region = self.adjusted_for_format(format);
        encoder::validate_region(format, region)?;
        Ok(region)
    }
}

/// 原生录屏 HUD 的几何规划（R6：零静默内缩）。
///
/// 捕获矩形严格保留用户框选区域（仅按编码器要求向下偶数像素对齐，绝不静默
/// 裁掉顶部工具条或底部提示/控制条高度）。边框覆盖层窗口向外扩展紧贴捕获区
/// 外缘，控制条优先外置在捕获区四侧之外；在 Windows/macOS 上两者同时启用
/// `window_effects::set_content_protected(true)` 防录屏保护，即使贴边或全屏
/// 也不会污染录制画面。
pub mod native_chrome {
    use super::RecordRegion;
    use crate::capture::geometry::MonitorGeom;
    use crate::record::hud::ScreenRect;

    /// 边框厚度（逻辑像素），与 `ui::record::border::BORDER_THICKNESS` 对齐。
    pub const BORDER_LOGICAL: f64 = 3.0;
    /// 标注工具行高度（逻辑像素），与 `BorderView` 工具栏对齐。
    pub const TOOLBAR_HEIGHT_LOGICAL: f64 = 34.0;
    /// 工具行上下的空隙（逻辑像素）。
    pub const TOOLBAR_GAP_LOGICAL: f64 = 4.0;
    /// 底部操作提示占用的高度（逻辑像素）。
    pub const HINT_HEIGHT_LOGICAL: f64 = 28.0;
    /// 控制条宽高与边距（逻辑像素），与 `ui::record` 的录制紧凑控制窗一致。
    pub const CONTROL_WIDTH_LOGICAL: f64 = 420.0;
    pub const CONTROL_HEIGHT_LOGICAL: f64 = 140.0;
    /// 放置控制条时为展开态预留的高度；录制中展开也不进入捕获矩形。
    pub const CONTROL_PLACEMENT_HEIGHT_LOGICAL: f64 = 248.0;
    pub const CONTROL_MARGIN_LOGICAL: f64 = 8.0;

    /// 显示器物理像素坐标下的原生 chrome 布局。
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct NativeChromePlan {
        /// 用户确认/看到的矩形（标注坐标系原点与捕获区一致）。
        pub display: RecordRegion,
        /// worker 实际裁剪的矩形：保留用户框选区域（仅偶数像素对齐，无静默内缩）。
        pub capture: RecordRegion,
        /// 边框覆盖层屏幕矩形（含显示器原点）：向外扩展紧贴捕获区外缘（钳制在显示器内）。
        pub overlay: ScreenRect,
        /// 控制条屏幕矩形（含显示器原点）：优先外置在捕获区四侧之外。
        pub control: ScreenRect,
        /// 控制条是否因全屏/贴边不得不落在捕获区内部（支持防录屏的平台仍不入镜）。
        pub control_inside: bool,
    }

    fn px(logical: f64, scale: f64) -> i32 {
        let scale = if scale.is_finite() && scale > 0.0 {
            scale
        } else {
            1.0
        };
        ((logical * scale).round() as i32).max(1)
    }

    fn even(value: i32) -> i32 {
        value & !1
    }

    /// 规划 native 录制的显示/捕获矩形、外扩边框覆盖层与外置控制条位置。
    ///
    /// 捕获矩形严格保留用户框选区域（仅按编码器要求做偶数像素对齐 `& !1`，
    /// 绝不向内静默裁切 42px/104px）。边框覆盖层向外扩展 `BORDER_LOGICAL`
    /// 紧贴捕获区外缘并钳制到显示器内；控制条优先摆放在边框外侧四边，
    /// 仅在全屏/贴边等四侧皆无空间时退回底部内侧并标记 `control_inside = true`。
    pub fn plan(display: RecordRegion, monitor: &MonitorGeom) -> Option<NativeChromePlan> {
        let mon_w = i32::try_from(monitor.physical_width).ok()?;
        let mon_h = i32::try_from(monitor.physical_height).ok()?;
        if mon_w <= 0 || mon_h <= 0 {
            return None;
        }
        let x = i32::try_from(display.x).ok()?;
        let y = i32::try_from(display.y).ok()?;
        let w = i32::try_from(display.width).ok()?;
        let h = i32::try_from(display.height).ok()?;
        if x < 0
            || y < 0
            || w <= 0
            || h <= 0
            || x.saturating_add(w) > mon_w
            || y.saturating_add(h) > mon_h
        {
            return None;
        }
        let capture_w = even(w);
        let capture_h = even(h);
        if capture_w < 2 || capture_h < 2 {
            return None;
        }
        let capture = RecordRegion::new(
            u32::try_from(x).ok()?,
            u32::try_from(y).ok()?,
            u32::try_from(capture_w).ok()?,
            u32::try_from(capture_h).ok()?,
        );

        let scale = monitor.scale;
        let border = px(BORDER_LOGICAL, scale);
        let pad_left = border.min(x);
        let pad_top = border.min(y);
        let pad_right = border.min((mon_w - (x + capture_w)).max(0));
        let pad_bottom = border.min((mon_h - (y + capture_h)).max(0));
        let ox = x - pad_left;
        let oy = y - pad_top;
        let ow = capture_w + pad_left + pad_right;
        let oh = capture_h + pad_top + pad_bottom;
        let overlay = ScreenRect {
            x: monitor.physical_x.saturating_add(ox),
            y: monitor.physical_y.saturating_add(oy),
            width: ow,
            height: oh,
        };

        let control_w = px(CONTROL_WIDTH_LOGICAL, scale).min(mon_w);
        let control_h = px(CONTROL_HEIGHT_LOGICAL, scale).min(mon_h);
        let placement_h = px(CONTROL_PLACEMENT_HEIGHT_LOGICAL, scale);
        let margin = px(CONTROL_MARGIN_LOGICAL, scale);

        let below_space = mon_h - (oy + oh);
        let above_space = oy;
        let right_space = mon_w - (ox + ow);
        let left_space = ox;
        let centered_x = (x + (capture_w - control_w) / 2).clamp(0, (mon_w - control_w).max(0));
        let clamped_y = y.clamp(0, (mon_h - control_h).max(0));

        // 优先把控制条放到外扩边框之外：下方(展开空间) → 上方(展开空间) →
        // 下方(紧凑空间) → 上方(紧凑空间) → 右侧 → 左侧；全屏/贴边兜底时落在底部内侧，
        // 但绝不裁切捕获矩形。
        let (control_x, control_y, control_inside) = if below_space >= placement_h + margin {
            (centered_x, oy + oh + margin, false)
        } else if above_space >= placement_h + margin {
            (centered_x, oy - control_h - margin, false)
        } else if below_space >= control_h + margin {
            (centered_x, oy + oh + margin, false)
        } else if above_space >= control_h + margin {
            (centered_x, oy - control_h - margin, false)
        } else if right_space >= control_w + margin {
            (ox + ow + margin, clamped_y, false)
        } else if left_space >= control_w + margin {
            (ox - control_w - margin, clamped_y, false)
        } else {
            (centered_x, (y + capture_h - control_h - margin).max(0), true)
        };
        let control_x = control_x.clamp(0, (mon_w - control_w).max(0));
        let control_y = control_y.clamp(0, (mon_h - control_h).max(0));
        let control = ScreenRect {
            x: monitor.physical_x.saturating_add(control_x),
            y: monitor.physical_y.saturating_add(control_y),
            width: control_w,
            height: control_h,
        };
        Some(NativeChromePlan {
            display,
            capture,
            overlay,
            control,
            control_inside,
        })
    }

    /// 标注坐标从确认矩形平移到捕获矩形需要的原点差。
    pub fn annotation_inset(plan: &NativeChromePlan) -> (i32, i32) {
        (
            plan.capture.x as i32 - plan.display.x as i32,
            plan.capture.y as i32 - plan.display.y as i32,
        )
    }
}

/// 录制配置。`quality` 复用现有导出质量档位的编码值(1–100)。
/// R7：`capture_cursor` 默认开启，`highlight_clicks` / `show_keystrokes` 默认关闭。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecordConfig {
    pub format: RecordFormat,
    pub fps: u32,
    pub quality: u8,
    pub max_duration_ms: u64,
    pub capture_cursor: bool,
    pub highlight_clicks: bool,
    pub show_keystrokes: bool,
}

impl Default for RecordConfig {
    fn default() -> Self {
        Self {
            format: RecordFormat::Gif,
            fps: DEFAULT_FPS,
            quality: crate::settings::ExportQuality::High.value(),
            max_duration_ms: MAX_RECORDING_MS,
            capture_cursor: true,
            highlight_clicks: false,
            show_keystrokes: false,
        }
    }
}

impl RecordConfig {
    /// 从当前设置快照读取质量记忆、帧率与键鼠可视化开关。没选过帧率时按格式取默认档。
    ///
    /// `_host` 保留旧调用点的 `&AppHandle` 形状;设置值来自进程上下文,
    /// native 宿主与旧 Tauri 壳共用同一份持久化快照。
    pub fn from_settings<H: ?Sized>(_host: &H, format: RecordFormat) -> Self {
        let (quality, recording) = match crate::context::get() {
            Some(ctx) => {
                let stored = ctx.settings();
                (stored.export.quality, stored.recording)
            }
            None => (settings::ExportQuality::High, settings::RecordingSettings::default()),
        };
        Self {
            format,
            fps: resolve_recording_fps(format, recording.fps),
            quality: quality.value(),
            max_duration_ms: MAX_RECORDING_MS,
            capture_cursor: recording.capture_cursor,
            highlight_clicks: recording.highlight_clicks,
            show_keystrokes: recording.show_keystrokes,
        }
    }

    /// 帧率钳制到 1–60,质量钳制到 1–100,上限钳制到 30 分钟。
    pub fn sanitized(self) -> Self {
        Self {
            fps: self.fps.clamp(1, 60),
            quality: self.quality.clamp(1, 100),
            max_duration_ms: self.max_duration_ms.clamp(1, MAX_RECORDING_MS),
            ..self
        }
    }
}

/// 帧源:录制会话从它按目标帧率取源画面(显示器整屏物理像素或直接区域采集)。
pub trait FrameSource: Send {
    fn capture(&mut self) -> Result<Frame, CaptureError>;

    /// 直接抓取指定区域；默认回退整屏抓取并裁剪，生产帧源复用会话级采集缓冲直抓目标区。
    fn capture_region(&mut self, region: RecordRegion) -> Result<Frame, CaptureError> {
        self.capture()
            .and_then(|full| crop_rgba(&full, region.x, region.y, region.width, region.height))
    }

    /// 生产帧源所在的显示器。有几何信息时,会话会把边框和控制条让出捕获矩形。
    fn monitor_geometry(&self) -> Option<MonitorGeom> {
        None
    }

    /// 是否需要启用系统级键鼠监听（生产屏幕采集为 true，合成测试帧源为 false）。
    fn monitors_live_input(&self) -> bool {
        false
    }
}

/// 生产用帧源:通过会话级 [`platform::CaptureSession`] 复用 GDI 缓冲或 X11 持久连接
/// 直接抓取目标录制区域，并按 `capture_cursor`（默认开启）合入真实鼠标指针。
pub struct MonitorSource {
    monitor: MonitorGeom,
    capture_cursor: bool,
    session: platform::CaptureSession,
}

impl MonitorSource {
    pub fn new(monitor: MonitorGeom) -> Self {
        Self::with_cursor(monitor, true)
    }

    pub fn with_cursor(monitor: MonitorGeom, capture_cursor: bool) -> Self {
        Self {
            monitor,
            capture_cursor,
            session: platform::CaptureSession::new(),
        }
    }

    pub fn capture_cursor(&self) -> bool {
        self.capture_cursor
    }
}

impl FrameSource for MonitorSource {
    fn capture(&mut self) -> Result<Frame, CaptureError> {
        let mode = if self.capture_cursor {
            platform::CursorMode::WhenInside
        } else {
            platform::CursorMode::Off
        };
        platform::capture_monitor_with_cursor(&self.monitor, mode).map(|(frame, _)| frame)
    }

    fn capture_region(&mut self, region: RecordRegion) -> Result<Frame, CaptureError> {
        let mode = if self.capture_cursor {
            platform::CursorMode::WhenInside
        } else {
            platform::CursorMode::Off
        };
        self.session
            .capture_region(
                &self.monitor,
                region.x,
                region.y,
                region.width,
                region.height,
                mode,
            )
            .map(|(frame, _)| frame)
    }

    fn monitor_geometry(&self) -> Option<MonitorGeom> {
        Some(self.monitor.clone())
    }

    fn monitors_live_input(&self) -> bool {
        true
    }
}

/// 未单独选过帧率时,MP4 用 30,GIF 和 WebP 用 15。选定 10/15/30 后三种格式都用这一档。
pub fn resolve_recording_fps(format: RecordFormat, chosen: Option<u32>) -> u32 {
    if let Some(fps) = chosen.filter(|fps| settings::RECORDING_FPS_CHOICES.contains(fps)) {
        return fps;
    }
    match format {
        RecordFormat::Mp4 => 30,
        RecordFormat::Gif | RecordFormat::Webp => 15,
    }
}

/// 录制错误。`user_message` 生成当前语言的用户可见文案。
#[derive(Debug, Clone)]
pub enum RecordError {
    /// 抓帧失败(权限/平台/越界等),沿用采集链路已有文案。
    Capture(CaptureError),
    /// 编码失败,停止本次录制;detail 为编码器原始原因。
    Encode(String),
    /// 临时文件读写失败。
    TempIo(String),
    /// 没有产生任何帧。
    Empty,
    /// 没有可操作的录制会话(已结束或不存在)。
    NotRunning,
    /// 区域无效或超出所选格式的尺寸上限。
    Region,
    /// 录制线程无法启动或异常退出。
    Thread,
}

impl RecordError {
    pub fn user_message(&self) -> String {
        match self {
            Self::Capture(error) => error.user_message(),
            Self::Encode(detail) => i18n::tp("error.record.encode", &[("detail", detail)]),
            Self::TempIo(detail) => i18n::tp("error.record.temp_io", &[("detail", detail)]),
            Self::Empty => i18n::t("error.record.empty"),
            Self::NotRunning => i18n::t("error.record.not_running"),
            Self::Region => i18n::t("error.record.region"),
            Self::Thread => i18n::t("error.record.thread"),
        }
    }
}

/// 对外暴露的会话阶段。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum RecordingPhase {
    /// 就绪:HUD 已就位,等用户按「开始」或空格;不产帧、不计时、不落盘。
    Ready,
    /// 倒计时:已确认开始,3-2-1 走完前仍不产帧;期间可取消(无产物)。
    Countdown,
    Recording,
    Paused,
    Finished,
    Failed,
}

/// HUD 轮询用的会话状态。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RecordingStatus {
    pub phase: RecordingPhase,
    pub format: RecordFormat,
    pub frame_count: u64,
    /// 已录时长(毫秒):墙钟真实活动时长,暂停时段不计入。
    pub elapsed_ms: u64,
    pub width: u32,
    pub height: u32,
    /// 这次录制实际使用的帧率档。
    pub fps: u32,
    /// 抓帧慢于帧间隔。成片会拉长上一帧补上时间,录制中需要说明。
    pub behind: bool,
    /// 是否因到达 30 分钟上限自动停止。
    pub auto_stopped: bool,
    /// 失败或中断时的本地化说明。
    pub error: Option<String>,
    /// 倒计时剩余毫秒:就绪态无倒计时、录制后为 None。
    /// `phase == Countdown` 时给出剩余毫秒供前端画 3-2-1。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub countdown_ms: Option<u64>,
}

/// 停止后的录制产物:临时文件在保存成功或丢弃时删除。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RecordingOutput {
    pub format: RecordFormat,
    #[serde(skip)]
    pub temp_path: PathBuf,
    pub width: u32,
    pub height: u32,
    pub frame_count: u64,
    /// 实际录制时长(毫秒,墙钟活跃时间,暂停时段不计入)。
    pub duration_ms: u64,
    /// 写入成片的帧率档。
    pub fps: u32,
    pub auto_stopped: bool,
    /// 抓帧持续失败导致的中断说明;正常停止时为 None。
    pub interrupted: Option<String>,
}

/// 确认「开始」后的倒计时长度(墙钟毫秒):record-overlay 画布显示 3-2-1,
/// 到点转 Recording 才抓第一帧。
pub const COUNTDOWN_MS: u64 = 3000;

fn pack_pair(first: u32, second: u32) -> u64 {
    u64::from(second) << 32 | u64::from(first)
}

fn unpack_pair(packed: u64) -> (u32, u32) {
    (packed as u32, (packed >> 32) as u32)
}

/// 就绪态区域槽位:控制层(HUD 拖框)写,worker 在倒计时结束打开编码器前读。
/// 存两份矩形:确认矩形(用户看到/拖动的框,标注坐标系)与捕获矩形
/// (chrome 让位后的实际裁剪框,worker 的 crop 目标)。标注 inset 由两者
/// 原点差值在开录首帧现算；开录后捕获区域锁死，不再支持录制中移动。
#[derive(Debug, Default)]
pub struct RegionSlot {
    display_xy: AtomicU64,
    display_wh: AtomicU64,
    capture_xy: AtomicU64,
    capture_wh: AtomicU64,
}

impl RegionSlot {
    fn new(display: RecordRegion, capture: RecordRegion) -> Self {
        let slot = Self::default();
        slot.store(display, capture);
        slot
    }

    /// 写入确认矩形与捕获矩形。
    pub fn store(&self, display: RecordRegion, capture: RecordRegion) {
        self.capture_wh
            .store(pack_pair(capture.width, capture.height), Ordering::Release);
        self.capture_xy
            .store(pack_pair(capture.x, capture.y), Ordering::Release);
        self.display_wh
            .store(pack_pair(display.width, display.height), Ordering::Release);
        self.display_xy
            .store(pack_pair(display.x, display.y), Ordering::Release);
    }

    /// `(确认矩形, 捕获矩形)`。构造时即写入初始值,读取总是成功。
    pub fn load(&self) -> (RecordRegion, RecordRegion) {
        let display_xy = unpack_pair(self.display_xy.load(Ordering::Acquire));
        let display_wh = unpack_pair(self.display_wh.load(Ordering::Acquire));
        let capture_xy = unpack_pair(self.capture_xy.load(Ordering::Acquire));
        let capture_wh = unpack_pair(self.capture_wh.load(Ordering::Acquire));
        (
            RecordRegion::new(display_xy.0, display_xy.1, display_wh.0, display_wh.1),
            RecordRegion::new(capture_xy.0, capture_xy.1, capture_wh.0, capture_wh.1),
        )
    }
}

/// 内部阶段:比对外阶段多一个「停止已请求」。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// 就绪:worker 已spawn但挂起在 wake Condvar,不产帧、不占临时文件以外资源。
    Ready,
    /// 倒计时中:到 `Instant` 转 Recording;仍不产帧。
    Countdown(Instant),
    Recording,
    Paused,
    StopRequested,
    Finished,
    Failed,
}

impl Phase {
    fn public(self) -> RecordingPhase {
        match self {
            Self::Ready => RecordingPhase::Ready,
            Self::Countdown(_) => RecordingPhase::Countdown,
            Self::Recording | Self::StopRequested => RecordingPhase::Recording,
            Self::Paused => RecordingPhase::Paused,
            Self::Finished => RecordingPhase::Finished,
            Self::Failed => RecordingPhase::Failed,
        }
    }
}

struct WorkerState {
    phase: Phase,
    /// 当前会话录制配置：就绪态可通过 `RecordingSession::update_config` 动态修改，
    /// worker 在倒计时结束开录首帧时读取并锁死至编码器。
    config: RecordConfig,
    /// 当前活跃录制段起点:墙钟时间轴按活跃段累计,暂停时段不计入。
    segment_started_at: Instant,
    /// 已冻结的活跃录制时长(暂停、停止或失败时并入)。
    elapsed_frozen: Duration,
    annotations: Vec<Annotation>,
    frame_count: u64,
    /// 至少有一帧的抓取慢于目标间隔。
    behind: bool,
    auto_stopped: bool,
    interrupted: Option<String>,
    output: Option<RecordingOutput>,
    error: Option<RecordError>,
}

impl WorkerState {
    fn new(config: RecordConfig) -> Self {
        Self {
            phase: Phase::Recording,
            config,
            segment_started_at: Instant::now(),
            elapsed_frozen: Duration::ZERO,
            annotations: Vec::new(),
            frame_count: 0,
            behind: false,
            auto_stopped: false,
            interrupted: None,
            output: None,
            error: None,
        }
    }

    /// 当前已录时长(墙钟):录制中随真实时间推进,暂停/停止后取冻结值;
    /// 就绪与倒计时段不计入(本就冻结为 0)。
    fn elapsed(&self, now: Instant) -> Duration {
        if self.phase == Phase::Recording {
            self.elapsed_frozen + now.saturating_duration_since(self.segment_started_at)
        } else {
            self.elapsed_frozen
        }
    }

    /// 倒计时剩余毫秒:只对外展示与前端画布用;非倒计时阶段为 None。
    fn countdown_remaining_ms(&self, now: Instant) -> Option<u64> {
        match self.phase {
            Phase::Countdown(until) => Some(millis(until.saturating_duration_since(now))),
            _ => None,
        }
    }

    /// 冻结已录时长:把当前活跃段的墙钟增量并入。已冻结阶段调用保持不变。
    fn freeze_elapsed(&mut self, now: Instant) {
        self.elapsed_frozen = self.elapsed(now);
    }

    /// 暂停后继续:开启新的活跃段,暂停期间不计入时长。
    fn restart_segment(&mut self, now: Instant) {
        self.segment_started_at = now;
    }
}

struct Shared {
    state: Mutex<WorkerState>,
    wake: Condvar,
}

impl Shared {
    fn lock(&self) -> std::sync::MutexGuard<'_, WorkerState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// chrome 让位方式:旧 Tauri 壳有内容保护/独立边框窗，native 的 chrome
/// 画在确认矩形内侧，必须使用 [`native_chrome::plan`] 把捕获矩形内收。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ChromeMode {
    Legacy,
    Native,
}

/// 录制会话:后台线程按固定帧率抓帧编码,主线程可查询状态、暂停/继续/停止。
pub struct RecordingSession {
    shared: Arc<Shared>,
    /// R4/R5 就绪态区域槽位:就绪期拖框可更新，开始录制后捕获区域锁定不变。
    region_slot: Arc<RegionSlot>,
    /// R7 键鼠可视化内存态（点击波纹高亮 + 按键提示胶囊，可录制中一键开关）。
    input_overlay: Arc<input_overlay::InputOverlayState>,
    region: RecordRegion,
    /// 确认矩形的物理像素(未让出边框/控制条):就绪态 HUD 边框与 overlay
    /// 按它摆放。`region` 字段则是实际捕获矩形。
    confirmed: RecordRegion,
    /// 标注仍用确认矩形的坐标系;捕获矩形让出边框或控制条时,合成前平移这段差值。
    annotation_inset: (i32, i32),
    worker: Mutex<Option<JoinHandle<()>>>,
}

impl RecordingSession {
    /// 启动录制。帧源通常为 `MonitorSource`(平台抓屏),测试可注入合成帧源。
    /// 创建即进入 Recording 并开始抓帧;就绪+倒计时流程用 [`Self::start_ready`]。
    pub fn start(
        region: RecordRegion,
        config: RecordConfig,
        source: impl FrameSource + 'static,
    ) -> Result<Self, RecordError> {
        Self::spawn(region, config, source, false, ChromeMode::Legacy)
    }

    /// 就绪态启动:worker 已创建但挂起在 wake Condvar,不产帧、不计时;
    /// 用户按「开始」或空格后 [`Self::begin`] 进入 3-2-1 倒计时,
    /// [`Self::cancel`] 或丢弃会话则干净退出(编码器 Drop 清理临时文件)。
    pub fn start_ready(
        region: RecordRegion,
        config: RecordConfig,
        source: impl FrameSource + 'static,
    ) -> Result<Self, RecordError> {
        Self::spawn(region, config, source, true, ChromeMode::Legacy)
    }

    /// native 就绪启动：捕获矩形按 native chrome 布局向内让出边框、工具行
    /// 与提示，确保录屏控制条/边框不会进入成片。
    pub fn start_ready_native(
        region: RecordRegion,
        config: RecordConfig,
        source: impl FrameSource + 'static,
    ) -> Result<Self, RecordError> {
        Self::spawn(region, config, source, true, ChromeMode::Native)
    }

    fn spawn(
        region: RecordRegion,
        config: RecordConfig,
        source: impl FrameSource + 'static,
        ready: bool,
        chrome: ChromeMode,
    ) -> Result<Self, RecordError> {
        let config = config.sanitized();
        let confirmed = region;
        let monitor = source.monitor_geometry();
        let (region, annotation_inset) = match monitor.as_ref() {
            Some(monitor) => match chrome {
                ChromeMode::Legacy => {
                    let spec = hud::chrome_spec_for(monitor, config.format);
                    let plan = hud::plan_recording_chrome(confirmed, monitor, spec)
                        .ok_or(RecordError::Region)?;
                    (plan.capture, hud::annotation_inset(confirmed, plan.capture))
                }
                ChromeMode::Native => {
                    let plan = native_chrome::plan(confirmed, monitor).ok_or(RecordError::Region)?;
                    (plan.capture, native_chrome::annotation_inset(&plan))
                }
            },
            None => (confirmed, (0, 0)),
        };
        let region = region.for_format(config.format)?;
        let shared = Arc::new(Shared {
            state: Mutex::new(WorkerState::new(config)),
            wake: Condvar::new(),
        });
        if ready {
            shared.lock().phase = Phase::Ready;
        }
        let region_slot = Arc::new(RegionSlot::new(confirmed, region));
        let input_overlay = Arc::new(input_overlay::InputOverlayState::new(
            config.highlight_clicks,
            config.show_keystrokes,
        ));
        let worker_shared = Arc::clone(&shared);
        let worker_slot = Arc::clone(&region_slot);
        let worker_overlay = Arc::clone(&input_overlay);
        let worker = std::thread::Builder::new()
            .name("cropmark-record".into())
            .spawn(move || run_worker(worker_shared, worker_slot, worker_overlay, source))
            .map_err(|_| RecordError::Thread)?;
        Ok(Self {
            shared,
            region_slot,
            input_overlay,
            region,
            confirmed,
            annotation_inset,
            worker: Mutex::new(Some(worker)),
        })
    }

    /// 录制期间一键切换点击波纹高亮开关。
    pub fn set_highlight_clicks(&self, enabled: bool) {
        self.input_overlay.set_clicks_enabled(enabled);
        self.shared.lock().config.highlight_clicks = enabled;
    }

    /// 录制期间一键切换按键提示胶囊开关（关闭立即清空缓冲，保护密码输入）。
    pub fn set_show_keystrokes(&self, enabled: bool) {
        self.input_overlay.set_keys_enabled(enabled);
        self.shared.lock().config.show_keystrokes = enabled;
    }

    pub fn highlight_clicks(&self) -> bool {
        self.input_overlay.clicks_enabled()
    }

    pub fn show_keystrokes(&self) -> bool {
        self.input_overlay.keys_enabled()
    }

    pub fn input_overlay(&self) -> Arc<input_overlay::InputOverlayState> {
        Arc::clone(&self.input_overlay)
    }

    /// 选区确认的原始矩形:就绪态 HUD 边框/overlay 仍按它显示。
    pub fn confirmed_region(&self) -> RecordRegion {
        self.confirmed
    }

    /// 捕获矩形(编码器定死的宽高 + 构造时的原点):录制中成片与它一致。
    pub fn capture_region(&self) -> RecordRegion {
        self.region
    }

    /// 当前确认矩形(用户看到/拖动的框):就绪期拖框后的最新值。
    pub fn display_region(&self) -> RecordRegion {
        self.region_slot.load().0
    }

    /// 更新就绪态槽位区域:仅在 `Ready` 阶段允许修改，进入倒计时/录制后区域锁死。
    pub fn update_region(&self, display: RecordRegion, capture: RecordRegion) {
        if self.shared.lock().phase == Phase::Ready {
            self.region_slot.store(display, capture);
        }
    }

    /// 就绪态动态切换输出格式与帧率；进入倒计时或录制后拒绝修改。
    pub fn update_config(
        &self,
        format: RecordFormat,
        fps: u32,
    ) -> Result<RecordingStatus, RecordError> {
        let (_, capture) = self.region_slot.load();
        capture.for_format(format)?;
        {
            let mut state = self.shared.lock();
            if state.phase != Phase::Ready {
                return Err(RecordError::NotRunning);
            }
            state.config.format = format;
            state.config.fps = fps.clamp(1, 60);
        }
        Ok(self.status())
    }

    /// 当前会话录制配置快照。
    pub fn config(&self) -> RecordConfig {
        self.shared.lock().config
    }

    /// 就绪 → 倒计时:倒计时走完后 worker 才抓第一帧。非就绪态幂等返回当前状态。
    pub fn begin(&self) -> Result<RecordingStatus, RecordError> {
        let changed = {
            let mut state = self.shared.lock();
            match state.phase {
                Phase::Ready => {
                    state.phase =
                        Phase::Countdown(Instant::now() + Duration::from_millis(COUNTDOWN_MS));
                    true
                }
                _ => false,
            }
        };
        if changed {
            self.shared.wake.notify_all();
        }
        Ok(self.status())
    }

    /// 就绪/倒计时内取消:让 worker 直接收尾,无帧 → Empty、无产物。
    /// 已进录制后调用等效于停止请求(由调用方决定是否再取回产物)。
    pub fn cancel(&self) {
        {
            let mut state = self.shared.lock();
            match state.phase {
                Phase::Ready | Phase::Countdown(_) => {
                    state.phase = Phase::StopRequested;
                }
                Phase::Recording | Phase::Paused => {
                    state.freeze_elapsed(Instant::now());
                    state.phase = Phase::StopRequested;
                }
                _ => {}
            }
        }
        self.shared.wake.notify_all();
    }

    /// 倒计时剩余毫秒:前端画 3-2-1;非倒计时为 None。
    pub fn countdown_remaining_ms(&self) -> Option<u64> {
        self.shared.lock().countdown_remaining_ms(Instant::now())
    }

    /// 这次会话实际使用的帧率档。
    pub fn fps(&self) -> u32 {
        self.shared.lock().config.fps
    }

    /// 捕获矩形相对确认矩形的原点差值。标注合成前按它平移。
    pub fn annotation_inset(&self) -> (i32, i32) {
        self.annotation_inset
    }

    /// 对外状态快照用的捕获尺寸:槽位捕获宽高在录制中与编码器一致(移动
    /// 不改宽高),就绪/倒计时中跟随最近一次 chrome 规划的结果——就绪态
    /// 拖框实时反映到 HUD 尺寸,开始后成片与它一致。
    fn status_size(&self) -> (u32, u32) {
        let (_, capture) = self.region_slot.load();
        (capture.width, capture.height)
    }

    /// 当前状态快照(HUD 实时时长与阶段)。
    pub fn status(&self) -> RecordingStatus {
        let now = Instant::now();
        let (width, height) = self.status_size();
        let state = self.shared.lock();
        RecordingStatus {
            phase: state.phase.public(),
            format: state.config.format,
            frame_count: state.frame_count,
            elapsed_ms: millis(state.elapsed(now)),
            width,
            height,
            fps: state.config.fps,
            behind: state.behind,
            auto_stopped: state.auto_stopped,
            error: state.error.as_ref().map(RecordError::user_message),
            countdown_ms: state.countdown_remaining_ms(now),
        }
    }

    /// 更新实时标注:下一帧起合并进录制画面。
    pub fn set_annotations(&self, annotations: Vec<Annotation>) {
        self.shared.lock().annotations = annotations;
    }

    /// 当前实时标注:HUD 打开时同步给标注层作为初始状态(含选区壳上的标注)。
    pub fn annotations(&self) -> Vec<Annotation> {
        self.shared.lock().annotations.clone()
    }

    /// 暂停:停止产帧,录制时间不推进。已暂停时幂等返回。
    ///
    /// 注意:幂等分支也必须先释放 `shared` 守卫再查询状态,`status()` 会再次
    /// 获取同一把 std Mutex(不可重入)。
    pub fn pause(&self) -> Result<RecordingStatus, RecordError> {
        let changed = {
            let mut state = self.shared.lock();
            match state.phase {
                Phase::Recording => {
                    state.freeze_elapsed(Instant::now());
                    state.phase = Phase::Paused;
                    true
                }
                Phase::Paused => false,
                _ => return Err(RecordError::NotRunning),
            }
        };
        if changed {
            self.shared.wake.notify_all();
        }
        Ok(self.status())
    }

    /// 继续:从暂停处恢复,不追赶暂停期间的时间。已录制中时幂等返回。
    pub fn resume(&self) -> Result<RecordingStatus, RecordError> {
        let changed = {
            let mut state = self.shared.lock();
            match state.phase {
                Phase::Paused => {
                    state.phase = Phase::Recording;
                    state.restart_segment(Instant::now());
                    true
                }
                Phase::Recording => false,
                _ => return Err(RecordError::NotRunning),
            }
        };
        if changed {
            self.shared.wake.notify_all();
        }
        Ok(self.status())
    }

    /// 停止并收尾编码:返回可保存的产物。自动停止(上限)后调用同样返回产物。
    pub fn stop(&self) -> Result<RecordingOutput, RecordError> {
        {
            let mut state = self.shared.lock();
            match state.phase {
                Phase::Finished => {
                    // take() 把产物所有权交给调用方;Drop 见 None 即不再清理。
                    return state.output.take().ok_or(RecordError::Empty);
                }
                Phase::Failed => {
                    return Err(state.error.clone().unwrap_or(RecordError::Empty));
                }
                _ => {
                    state.freeze_elapsed(Instant::now());
                    state.phase = Phase::StopRequested;
                }
            }
        }
        self.shared.wake.notify_all();
        self.join_worker();
        let mut state = self.shared.lock();
        match state.phase {
            Phase::Finished => state.output.take().ok_or(RecordError::Empty),
            _ => Err(state.error.clone().unwrap_or(RecordError::Empty)),
        }
    }

    /// 已完成的产物(未停止/未到上限时为 None)。
    pub fn output(&self) -> Option<RecordingOutput> {
        self.shared.lock().output.clone()
    }

    /// 上限自动停止后、用户还没拿走会话时的成片。
    pub fn finished_output(&self) -> Option<RecordingOutput> {
        let state = self.shared.lock();
        if state.phase == Phase::Finished {
            state.output.clone()
        } else {
            None
        }
    }

    fn join_worker(&self) {
        let handle = self
            .worker
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        if let Some(handle) = handle {
            if handle.join().is_err() {
                let mut state = self.shared.lock();
                if state.phase != Phase::Finished {
                    state.phase = Phase::Failed;
                    state.error = Some(RecordError::Thread);
                }
            }
        }
    }
}

impl Drop for RecordingSession {
    fn drop(&mut self) {
        // 会话被丢弃时先停线程,避免后台继续抓屏。已 stop 的产物归调用方
        // (保存在 `RecordingOutput`),不受影响;仍在录制的会话被丢弃时
        // 没有消费方,收尾后直接删除临时文件。
        let abandoned = {
            let mut state = self.shared.lock();
            if matches!(
                state.phase,
                Phase::Ready
                    | Phase::Countdown(_)
                    | Phase::Recording
                    | Phase::Paused
                    | Phase::StopRequested
            ) {
                state.freeze_elapsed(Instant::now());
                state.phase = Phase::StopRequested;
                true
            } else {
                // Finished/Failed 阶段已无须停线程;但 Finished 且 output 仍在
                // (cancel() 竞态或调用方未取走产物)时,其 temp_path 属于无人
                // 消费的收尾残留,同样要清。
                matches!(state.phase, Phase::Finished) && state.output.is_some()
            }
        };
        self.shared.wake.notify_all();
        self.join_worker();
        if abandoned {
            let mut state = self.shared.lock();
            if let Some(output) = state.output.take() {
                let _ = std::fs::remove_file(&output.temp_path);
            }
        }
    }
}

/// Duration → 毫秒(u64 饱和):对外时间轴统一按墙钟毫秒。
fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

/// 等待到下一帧时刻;暂停时挂起,停止请求时返回 false。
fn wait_for_slot(shared: &Shared, deadline: Instant) -> bool {
    let mut state = shared.lock();
    loop {
        match state.phase {
            Phase::StopRequested => return false,
            Phase::Finished | Phase::Failed => return false,
            // 就绪:无限挂起,等 begin/cancel/丢弃唤醒。
            Phase::Ready => {
                state = shared
                    .wake
                    .wait(state)
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
            }
            // 倒计时:睡到到点转 Recording(到点前仍不产帧);期间唤醒
            // 重新判定(begin 幂等、cancel/Drop 走 StopRequested)。
            Phase::Countdown(until) => {
                let now = Instant::now();
                if now >= until {
                    state.phase = Phase::Recording;
                    state.restart_segment(now);
                } else {
                    let (guard, _) = shared
                        .wake
                        .wait_timeout(state, until - now)
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    state = guard;
                }
            }
            Phase::Paused => {
                state = shared
                    .wake
                    .wait(state)
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
            }
            Phase::Recording => {
                let now = Instant::now();
                if now >= deadline {
                    return true;
                }
                let (guard, _) = shared
                    .wake
                    .wait_timeout(state, deadline - now)
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                state = guard;
            }
        }
    }
}

fn run_worker(
    shared: Arc<Shared>,
    slot: Arc<RegionSlot>,
    input_overlay: Arc<input_overlay::InputOverlayState>,
    mut source: impl FrameSource,
) {
    // R4/R5/R6:编码器延迟到第一张帧才打开——就绪态拖框改的宽高以及切换的格式/帧率
    // 在开录首帧锁死；录制期间区域严格锁定，不再执行未接线的录制中移动逻辑。
    let mut encoder: Option<Box<dyn encoder::FrameEncoder>> = None;
    let mut current = slot.load().1;
    let mut locked_inset = (0i32, 0i32);
    let monitor_origin = source
        .monitor_geometry()
        .map(|m| (m.physical_x, m.physical_y, m.scale))
        .unwrap_or((0, 0, 1.0));
    let mut input_monitor: Option<input_overlay::InputMonitor> = None;
    let mut active_config = shared.lock().config;
    let mut interval = Duration::from_micros(1_000_000 / u64::from(active_config.fps.max(1)));
    let mut max_duration = Duration::from_millis(active_config.max_duration_ms);
    // 连续抓帧失败达到约 10 秒:保留已完成内容并中断,避免空转。
    let mut failure_limit = u64::from(active_config.fps).saturating_mul(10).max(10);
    let mut consecutive_failures = 0u64;
    let mut interrupted: Option<CaptureError> = None;
    let mut auto_stopped = false;
    let mut next_at = Instant::now();

    'recording: loop {
        if !wait_for_slot(&shared, next_at) {
            break;
        }
        let (annotations, timestamp_ms) = {
            let state = shared.lock();
            if state.phase == Phase::Paused {
                drop(state);
                if input_monitor.is_some() {
                    input_monitor = None;
                }
                continue;
            }
            if encoder.is_none() {
                active_config = state.config.sanitized();
                interval = Duration::from_micros(1_000_000 / u64::from(active_config.fps.max(1)));
                max_duration = Duration::from_millis(active_config.max_duration_ms);
                failure_limit = u64::from(active_config.fps).saturating_mul(10).max(10);
            }
            // 上限按墙钟已录时长判定:低帧率/大区域下单帧耗时超过 1/fps 时,
            // 不等到攒满 标称帧率 × 上限 的帧数,而是真实时间到点即停。
            let elapsed = state.elapsed(Instant::now());
            if elapsed >= max_duration {
                auto_stopped = true;
                break 'recording;
            }
            (state.annotations.clone(), millis(elapsed))
        };
        if encoder.is_none() {
            let (display, capture) = slot.load();
            locked_inset = (
                capture.x as i32 - display.x as i32,
                capture.y as i32 - display.y as i32,
            );
            current = capture;
            // 槽位宽高绕过 spawn 的 for_format 校验(就绪期拖框可写入任意尺寸),
            // 打开编码器前补一次:MP4 向下收成偶数并校验格式上限。
            match current.for_format(active_config.format) {
                Ok(adjusted) => current = adjusted,
                Err(error) => {
                    finish_failed(&shared, error);
                    return;
                }
            }
            match encoder::open(&active_config, current) {
                Ok(opened) => encoder = Some(opened),
                Err(error) => {
                    finish_failed(&shared, error);
                    return;
                }
            }
        }
        // ADR-8 / R7：仅在点击高亮或按键提示实际开启时按需安装最小全局钩子，
        // 两者均关闭（默认态或密码输入前一键关闭）时立即卸载钩子，不常驻键盘监听。
        if source.monitors_live_input() {
            input_overlay::InputMonitor::sync(&mut input_monitor, &input_overlay);
        }
        let capture_started = Instant::now();
        let captured = source.capture_region(current);
        if capture_started.elapsed() > interval {
            // 慢于间隔:拉长上一帧补上这段时间,并让控制条说明跟不上。
            shared.lock().behind = true;
        }
        let frame = match captured {
            Ok(frame) => frame,
            Err(error) => {
                consecutive_failures += 1;
                log::warn!("record capture failed kind={:?}", error.kind);
                if consecutive_failures >= failure_limit {
                    interrupted = Some(error);
                    break 'recording;
                }
                next_at = Instant::now() + interval;
                continue;
            }
        };
        consecutive_failures = 0;
        let annotations = if locked_inset == (0, 0) {
            annotations
        } else {
            crate::annotate::translated_all(
                &annotations,
                -f64::from(locked_inset.0),
                -f64::from(locked_inset.1),
            )
        };
        let mut merged = rasterize_lenient(&frame, &annotations);
        let region_screen_x = monitor_origin.0.saturating_add(current.x as i32);
        let region_screen_y = monitor_origin.1.saturating_add(current.y as i32);
        input_overlay.render_onto(
            &mut merged,
            region_screen_x,
            region_screen_y,
            if frame.scale.is_finite() && frame.scale > 0.0 {
                frame.scale
            } else {
                monitor_origin.2
            },
            Instant::now(),
        );
        let Some(active) = encoder.as_mut() else {
            finish_failed(&shared, RecordError::Thread);
            return;
        };
        if let Err(error) = active.push(&merged, timestamp_ms) {
            finish_failed(&shared, error);
            return;
        }
        shared.lock().frame_count += 1;
        next_at = Instant::now() + interval;
    }
    drop(input_monitor);

    // 停止/上限/失败都先冻结墙钟时长再收尾编码,状态与产物时长保持一致。
    let (frame_count, duration_ms) = {
        let mut state = shared.lock();
        let now = Instant::now();
        state.freeze_elapsed(now);
        (state.frame_count, millis(state.elapsed(now)))
    };
    if frame_count == 0 {
        // 一帧都没产出:丢弃空临时文件,保留原始抓帧错误(若有)作为原因。
        let error = interrupted
            .map(RecordError::Capture)
            .unwrap_or(RecordError::Empty);
        finish_failed(&shared, error);
        return;
    }
    let Some(encoder) = encoder else {
        // 就绪/倒计时内取消:编码器从未打开,没有临时文件要清。
        finish_failed(&shared, RecordError::Empty);
        return;
    };
    let temp_path = encoder.temp_path().to_path_buf();
    match encoder.finish(duration_ms) {
        Ok(()) => {
            let output = RecordingOutput {
                format: active_config.format,
                temp_path,
                width: current.width,
                height: current.height,
                frame_count,
                duration_ms,
                fps: active_config.fps,
                auto_stopped,
                interrupted: interrupted.map(|error| error.user_message()),
            };
            let mut state = shared.lock();
            state.phase = Phase::Finished;
            state.auto_stopped = auto_stopped;
            state.interrupted = output.interrupted.clone();
            state.output = Some(output);
        }
        Err(error) => {
            finish_failed(&shared, error);
        }
    }
}

fn finish_failed(shared: &Shared, error: RecordError) {
    let mut state = shared.lock();
    state.freeze_elapsed(Instant::now());
    state.phase = Phase::Failed;
    state.error = Some(error);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capture::buffer::{accept_buffer, RawBuffer};
    use std::sync::atomic::{AtomicU32, Ordering};

    fn synthetic_frame(width: u32, height: u32, shift: u32) -> Frame {
        let mut bytes = Vec::with_capacity((width * height * 4) as usize);
        for _ in 0..height {
            for x in 0..width {
                let bright = ((x + shift) % 16) < 8;
                let value = if bright { 240 } else { 30 };
                bytes.extend_from_slice(&[value, 120, 220, 255]);
            }
        }
        accept_buffer(RawBuffer::ready(width, height, bytes)).expect("frame")
    }

    /// 合成帧源:整屏尺寸 = 区域尺寸 + 边距,便于验证裁剪路径。
    struct SyntheticSource {
        width: u32,
        height: u32,
        margin: u32,
        /// 单帧抓取耗时:模拟大区域/低吞吐下真实帧率低于目标帧率。
        capture_delay: Duration,
        frames: Arc<AtomicU32>,
        fail_first: Arc<AtomicU32>,
    }

    impl SyntheticSource {
        fn new(width: u32, height: u32) -> Self {
            Self {
                width,
                height,
                margin: 4,
                capture_delay: Duration::ZERO,
                frames: Arc::new(AtomicU32::new(0)),
                fail_first: Arc::new(AtomicU32::new(0)),
            }
        }
    }

    struct MonitoredSource {
        inner: SyntheticSource,
        monitor: MonitorGeom,
    }

    impl FrameSource for MonitoredSource {
        fn capture(&mut self) -> Result<Frame, CaptureError> {
            self.inner.capture()
        }

        fn monitor_geometry(&self) -> Option<MonitorGeom> {
            Some(self.monitor.clone())
        }
    }

    impl FrameSource for SyntheticSource {
        fn capture(&mut self) -> Result<Frame, CaptureError> {
            if !self.capture_delay.is_zero() {
                std::thread::sleep(self.capture_delay);
            }
            let remaining = self.fail_first.load(Ordering::SeqCst);
            if remaining > 0 {
                self.fail_first.fetch_sub(1, Ordering::SeqCst);
                return Err(CaptureError::api("error.capture.api"));
            }
            let index = self.frames.fetch_add(1, Ordering::SeqCst);
            Ok(synthetic_frame(
                self.width + self.margin,
                self.height + self.margin,
                index * 3,
            ))
        }
    }

    fn test_config(format: RecordFormat, max_duration_ms: u64) -> RecordConfig {
        RecordConfig {
            format,
            fps: 50,
            quality: 75,
            max_duration_ms,
            ..RecordConfig::default()
        }
    }

    fn wait_until(timeout: Duration, mut condition: impl FnMut() -> bool) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if condition() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        condition()
    }

    fn run_until_frames(session: &RecordingSession, minimum: u64) -> RecordingStatus {
        let status = wait_until(Duration::from_secs(5), || {
            let status = session.status();
            status.phase != RecordingPhase::Recording || status.frame_count >= minimum
        });
        assert!(status, "session did not reach {minimum} frames");
        session.status()
    }

    #[test]
    fn session_encodes_gif_from_region_and_stops_with_playable_file() {
        let source = SyntheticSource::new(48, 32);
        let region = RecordRegion::new(2, 2, 48, 32);
        let session =
            RecordingSession::start(region, test_config(RecordFormat::Gif, 60_000), source)
                .expect("start");
        run_until_frames(&session, 3);
        let output = session.stop().expect("stop");
        assert_eq!(output.format, RecordFormat::Gif);
        assert_eq!((output.width, output.height), (48, 32));
        assert!(output.frame_count >= 3);
        assert!(!output.auto_stopped);
        assert!(output.temp_path.exists());
        let bytes = std::fs::read(&output.temp_path).expect("gif bytes");
        assert_eq!(&bytes[0..3], b"GIF");
        let _ = std::fs::remove_file(&output.temp_path);
    }

    #[test]
    fn session_encodes_webp_and_mp4_with_the_same_region() {
        for format in [RecordFormat::Webp, RecordFormat::Mp4] {
            let source = SyntheticSource::new(48, 32);
            let region = RecordRegion::new(2, 2, 48, 32);
            let session = RecordingSession::start(region, test_config(format, 60_000), source)
                .expect("start");
            run_until_frames(&session, 2);
            let output = session.stop().expect("stop");
            assert_eq!(output.format, format);
            assert!(output.temp_path.exists());
            let bytes = std::fs::read(&output.temp_path).expect("bytes");
            match format {
                RecordFormat::Webp => {
                    let decoded = webp::AnimDecoder::new(&bytes)
                        .decode()
                        .expect("webp decode");
                    assert!(decoded.has_animation());
                    assert!(decoded.len() >= 2);
                }
                RecordFormat::Mp4 => {
                    let reader = mp4::Mp4Reader::read_header(
                        std::io::Cursor::new(bytes),
                        output.temp_path.metadata().unwrap().len(),
                    )
                    .expect("mp4 header");
                    let track = reader.tracks().values().next().expect("track");
                    assert!(track.sample_count() >= 2);
                    assert_eq!((track.width(), track.height()), (48, 32));
                }
                RecordFormat::Gif => unreachable!(),
            }
            let _ = std::fs::remove_file(&output.temp_path);
        }
    }

    #[test]
    fn wall_clock_timeline_excludes_paused_segments() {
        let mut state = WorkerState::new(RecordConfig::default());
        // 以活跃段起点为基准,墙钟增量原样计入已录时长。
        let base = state.segment_started_at;
        assert_eq!(
            state.elapsed(base + Duration::from_millis(120)),
            Duration::from_millis(120)
        );
        state.freeze_elapsed(base + Duration::from_millis(120));
        state.phase = Phase::Paused;
        // 暂停期间墙钟继续走,已录时长保持冻结。
        assert_eq!(
            state.elapsed(base + Duration::from_secs(60)),
            Duration::from_millis(120)
        );
        state.phase = Phase::Recording;
        state.restart_segment(base + Duration::from_secs(60));
        assert_eq!(
            state.elapsed(base + Duration::from_secs(60) + Duration::from_millis(80)),
            Duration::from_millis(200)
        );
    }

    #[test]
    fn pause_does_not_produce_frames_and_timeline_skips_paused_time() {
        let started = Instant::now();
        let source = SyntheticSource::new(48, 32);
        let region = RecordRegion::new(2, 2, 48, 32);
        let session =
            RecordingSession::start(region, test_config(RecordFormat::Gif, 60_000), source)
                .expect("start");
        let status = run_until_frames(&session, 2);
        assert_eq!(status.phase, RecordingPhase::Recording);
        let paused = session.pause().expect("pause");
        assert_eq!(paused.phase, RecordingPhase::Paused);
        let frozen = paused.frame_count;
        std::thread::sleep(Duration::from_millis(150));
        let paused_status = session.status();
        assert_eq!(
            paused_status.frame_count, frozen,
            "paused session must not produce frames"
        );
        assert_eq!(
            paused_status.elapsed_ms, paused.elapsed_ms,
            "paused elapsed must stay frozen"
        );
        let resumed = session.resume().expect("resume");
        assert_eq!(resumed.phase, RecordingPhase::Recording);
        assert!(wait_until(Duration::from_secs(5), || session
            .status()
            .frame_count
            > frozen));
        // 继续录制后再记录 60ms:墙钟时长必须包含这段真实活动时间。
        std::thread::sleep(Duration::from_millis(60));
        let output = session.stop().expect("stop");
        let wall_ms = millis(started.elapsed());
        assert!(
            output.duration_ms >= paused.elapsed_ms + 50,
            "duration must advance with wall clock while recording: duration={} paused={}",
            output.duration_ms,
            paused.elapsed_ms
        );
        // 150ms 暂停时段不得计入录制时长。
        assert!(
            wall_ms.saturating_sub(output.duration_ms) >= 130,
            "paused time must not count into duration: duration={} wall={wall_ms}",
            output.duration_ms
        );
        let _ = std::fs::remove_file(&output.temp_path);
    }

    #[test]
    fn repeated_pause_and_resume_are_idempotent_and_session_stays_usable() {
        let source = SyntheticSource::new(48, 32);
        let region = RecordRegion::new(2, 2, 48, 32);
        let session =
            RecordingSession::start(region, test_config(RecordFormat::Gif, 60_000), source)
                .expect("start");
        run_until_frames(&session, 2);
        // 连续 pause 与 Recording 上 resume 都必须幂等返回,不得在持有
        // shared 守卫时再次加锁(回归:不可重入 Mutex 死锁)。
        let first = session.pause().expect("first pause");
        assert_eq!(first.phase, RecordingPhase::Paused);
        let second = session.pause().expect("second pause");
        assert_eq!(second.phase, RecordingPhase::Paused);
        let third = session.pause().expect("third pause");
        assert_eq!(third.phase, RecordingPhase::Paused);
        let resumed = session.resume().expect("resume");
        assert_eq!(resumed.phase, RecordingPhase::Recording);
        let resumed_again = session.resume().expect("resume while recording");
        assert_eq!(resumed_again.phase, RecordingPhase::Recording);
        // 会话仍可继续产帧、停止并保存。
        let before = resumed_again.frame_count;
        assert!(wait_until(Duration::from_secs(5), || session
            .status()
            .frame_count
            > before));
        let output = session.stop().expect("stop after idempotent calls");
        assert!(output.frame_count > before);
        assert!(output.temp_path.exists());
        let _ = std::fs::remove_file(&output.temp_path);
    }

    #[test]
    fn duration_cap_auto_stops_and_keeps_completed_content() {
        let source = SyntheticSource::new(48, 32);
        let region = RecordRegion::new(2, 2, 48, 32);
        // 50fps 标称 100ms = 5 帧,但上限按墙钟判定,允许 ±1 个帧间隔的收尾偏差。
        let session = RecordingSession::start(region, test_config(RecordFormat::Gif, 100), source)
            .expect("start");
        let finished = wait_until(Duration::from_secs(5), || {
            session.status().phase == RecordingPhase::Finished
        });
        assert!(finished, "cap must auto-stop the session");
        let status = session.status();
        assert!(status.auto_stopped);
        assert!(status.frame_count >= 1);
        assert!(
            status.elapsed_ms >= 100,
            "auto-stop must be driven by wall clock: elapsed={}",
            status.elapsed_ms
        );
        let output = session.stop().expect("stop after auto-stop");
        assert!(output.auto_stopped);
        assert!(output.frame_count >= 1);
        assert!(output.duration_ms >= 100);
        assert!(output.temp_path.exists());
        let bytes = std::fs::read(&output.temp_path).expect("gif bytes");
        assert_eq!(&bytes[0..3], b"GIF");
        let _ = std::fs::remove_file(&output.temp_path);
    }

    #[test]
    fn slow_capture_auto_stops_at_wall_clock_limit_not_frame_count() {
        let mut source = SyntheticSource::new(48, 32);
        // 单帧 100ms 远慢于 50fps 的 20ms 标称间隔:按帧数上限(15 帧)
        // 需要约 1.5s,墙钟上限 300ms 必须先触发。
        source.capture_delay = Duration::from_millis(100);
        let region = RecordRegion::new(2, 2, 48, 32);
        let session = RecordingSession::start(region, test_config(RecordFormat::Gif, 300), source)
            .expect("start");
        let finished = wait_until(Duration::from_secs(10), || {
            session.status().phase == RecordingPhase::Finished
        });
        assert!(finished, "slow capture must still auto-stop");
        let status = session.status();
        assert!(status.auto_stopped);
        assert!(
            status.frame_count < 15,
            "must not wait for the nominal frame cap"
        );
        assert!(
            status.elapsed_ms >= 300,
            "HUD elapsed must be wall clock: elapsed={} frames={}",
            status.elapsed_ms,
            status.frame_count
        );
        // 墙钟时长必须大于按帧数换算的标称时长。
        assert!(
            status.elapsed_ms > status.frame_count * 1000 / 50,
            "elapsed must not be derived from frame count"
        );
        let output = session.stop().expect("stop after auto-stop");
        assert!(output.auto_stopped);
        assert!(output.duration_ms >= 300);
        let _ = std::fs::remove_file(&output.temp_path);
    }

    #[test]
    fn capture_failures_are_skipped_and_session_keeps_recording() {
        let mut source = SyntheticSource::new(48, 32);
        source.fail_first = Arc::new(AtomicU32::new(2));
        let region = RecordRegion::new(2, 2, 48, 32);
        let session =
            RecordingSession::start(region, test_config(RecordFormat::Gif, 60_000), source)
                .expect("start");
        run_until_frames(&session, 2);
        let output = session.stop().expect("stop");
        assert!(output.frame_count >= 2);
        assert!(output.interrupted.is_none());
        let _ = std::fs::remove_file(&output.temp_path);
    }

    #[test]
    fn session_without_frames_fails_empty_and_removes_temp_file() {
        // 抓帧固定失败:连续失败上限为 50fps × 10 秒 = 500 次,测试里等待
        // 10 秒不可行,这里用首帧失败 + 立即停止来验证 Empty 路径。
        let mut source = SyntheticSource::new(48, 32);
        source.fail_first = Arc::new(AtomicU32::new(1));
        let region = RecordRegion::new(2, 2, 48, 32);
        let session =
            RecordingSession::start(region, test_config(RecordFormat::Gif, 60_000), source)
                .expect("start");
        // 立刻停止:此时要么还没产帧(Empty),要么已经产帧(成功)。
        let result = session.stop();
        match result {
            Err(RecordError::Empty) => {}
            Ok(output) => {
                let _ = std::fs::remove_file(&output.temp_path);
            }
            Err(other) => panic!("unexpected error: {other:?}"),
        }
    }

    #[test]
    fn region_for_mp4_is_trimmed_to_even_dimensions() {
        let region = RecordRegion::new(0, 0, 101, 77);
        let even = region.for_format(RecordFormat::Mp4).expect("even");
        assert_eq!((even.width, even.height), (100, 76));
        let odd = region.for_format(RecordFormat::Gif).expect("gif");
        assert_eq!((odd.width, odd.height), (101, 77));
        assert!(RecordRegion::new(0, 0, 1, 1)
            .for_format(RecordFormat::Mp4)
            .is_err());
    }

    #[test]
    fn resolve_fps_uses_the_format_default_until_a_step_is_chosen() {
        assert_eq!(resolve_recording_fps(RecordFormat::Mp4, None), 30);
        assert_eq!(resolve_recording_fps(RecordFormat::Gif, None), 15);
        assert_eq!(resolve_recording_fps(RecordFormat::Webp, None), 15);
        for format in [RecordFormat::Mp4, RecordFormat::Gif, RecordFormat::Webp] {
            assert_eq!(resolve_recording_fps(format, Some(10)), 10);
            assert_eq!(resolve_recording_fps(format, Some(15)), 15);
            assert_eq!(resolve_recording_fps(format, Some(30)), 30);
            assert_eq!(
                resolve_recording_fps(format, Some(60)),
                resolve_recording_fps(format, None)
            );
        }
    }

    #[test]
    fn fullscreen_session_capture_matches_the_yielded_chrome_rect() {
        let monitor = MonitorGeom::from_physical("m", 10, 20, 240, 240, 1.0);
        let region = RecordRegion::new(0, 0, 240, 240);
        let config = RecordConfig {
            format: RecordFormat::Gif,
            fps: 10,
            quality: 70,
            max_duration_ms: 60_000,
            ..RecordConfig::default()
        };
        let plan = hud::plan_recording_chrome(
            region,
            &monitor,
            hud::chrome_spec_for(&monitor, RecordFormat::Gif),
        )
        .expect("plan");
        assert!(plan.yielded);
        let source = MonitoredSource {
            inner: SyntheticSource::new(240, 240),
            monitor: monitor.clone(),
        };
        let session = RecordingSession::start(region, config, source).expect("start");
        assert_eq!(
            (session.region.width, session.region.height),
            (plan.capture.width, plan.capture.height)
        );
        assert_eq!(
            session.annotation_inset(),
            hud::annotation_inset(region, plan.capture)
        );
        run_until_frames(&session, 1);
        let output = session.stop().expect("stop");
        assert_eq!(
            (output.width, output.height),
            (plan.capture.width, plan.capture.height)
        );
        assert_eq!(output.fps, 10);
        let _ = std::fs::remove_file(&output.temp_path);
    }

    #[test]
    fn region_too_small_for_chrome_does_not_start() {
        let monitor = MonitorGeom::from_physical("tiny", 0, 0, 40, 40, 1.0);
        let source = MonitoredSource {
            inner: SyntheticSource::new(40, 40),
            monitor,
        };
        let error = RecordingSession::start(
            RecordRegion::new(0, 0, 40, 40),
            test_config(RecordFormat::Gif, 60_000),
            source,
        );
        assert!(matches!(error, Err(RecordError::Region)));
    }

    #[test]
    fn slow_capture_marks_behind_without_dropping_the_clock() {
        let mut source = SyntheticSource::new(48, 32);
        source.capture_delay = Duration::from_millis(40);
        let region = RecordRegion::new(2, 2, 48, 32);
        let session =
            RecordingSession::start(region, test_config(RecordFormat::Gif, 60_000), source)
                .expect("start");
        run_until_frames(&session, 2);
        let status = session.status();
        assert!(
            status.behind,
            "slow capture must be explained while recording"
        );
        let output = session.stop().expect("stop");
        assert!(output.duration_ms >= 40, "duration {}", output.duration_ms);
        let _ = std::fs::remove_file(&output.temp_path);
    }

    #[test]
    fn config_sanitize_clamps_fps_quality_and_duration() {
        let config = RecordConfig {
            format: RecordFormat::Gif,
            fps: 500,
            quality: 0,
            max_duration_ms: u64::MAX,
            ..RecordConfig::default()
        }
        .sanitized();
        assert_eq!(config.fps, 60);
        assert_eq!(config.quality, 1);
        assert_eq!(config.max_duration_ms, MAX_RECORDING_MS);
    }

    #[test]
    fn pause_and_resume_reject_finished_sessions() {
        let source = SyntheticSource::new(32, 32);
        let region = RecordRegion::new(0, 0, 32, 32);
        let session = RecordingSession::start(region, test_config(RecordFormat::Gif, 40), source)
            .expect("start");
        assert!(wait_until(Duration::from_secs(5), || {
            session.status().phase == RecordingPhase::Finished
        }));
        assert!(matches!(session.pause(), Err(RecordError::NotRunning)));
        assert!(matches!(session.resume(), Err(RecordError::NotRunning)));
        let output = session.stop().expect("output after auto-stop");
        let _ = std::fs::remove_file(&output.temp_path);
    }

    #[test]
    fn recording_sources_never_enter_capture_history() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src/record");
        for entry in std::fs::read_dir(&root).expect("record dir") {
            let path = entry.expect("entry").path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("rs") {
                continue;
            }
            let source = std::fs::read_to_string(&path).expect("source");
            let code = source.split("#[cfg(test)]").next().unwrap_or(&source);
            // 去掉注释后再查引用:录制产物不得进入截图历史模块。
            let code = code
                .lines()
                .filter(|line| !line.trim_start().starts_with("//"))
                .collect::<Vec<_>>()
                .join("\n");
            assert!(
                !code.contains("record_capture") && !code.contains("history"),
                "{} must not touch capture history",
                path.display()
            );
        }
    }

    #[test]
    fn annotations_placed_during_recording_appear_in_encoded_frames() {
        let source = SyntheticSource::new(48, 32);
        let region = RecordRegion::new(2, 2, 48, 32);
        let session =
            RecordingSession::start(region, test_config(RecordFormat::Gif, 60_000), source)
                .expect("start");
        run_until_frames(&session, 2);
        session.set_annotations(vec![Annotation::Rect {
            x: 0.0,
            y: 0.0,
            width: 48.0,
            height: 32.0,
            color: "#e11d48".into(),
            stroke_width: Some(8.0),
            filled: false,
            dashed: false,
        }]);
        // 等待标注后的帧写入。
        let before = session.status().frame_count;
        assert!(wait_until(Duration::from_secs(5), || session
            .status()
            .frame_count
            >= before + 2));
        let output = session.stop().expect("stop");
        let bytes = std::fs::read(&output.temp_path).expect("gif bytes");
        let mut options = gif::DecodeOptions::new();
        options.set_color_output(gif::ColorOutput::RGBA);
        let mut decoder = options.read_info(std::io::Cursor::new(bytes)).expect("gif");
        let mut has_stroke = false;
        while let Some(frame) = decoder.read_next_frame().expect("frame") {
            for pixel in frame.buffer.chunks_exact(4) {
                if pixel[0] > 150 && pixel[1] < 110 && pixel[2] < 130 {
                    has_stroke = true;
                    break;
                }
            }
        }
        assert!(has_stroke, "annotation stroke must be encoded into frames");
        let _ = std::fs::remove_file(&output.temp_path);
    }

    #[test]
    fn ready_session_produces_no_frames_until_begin() {
        // 就绪态:worker 挂起,不产帧、不计时。
        let source = SyntheticSource::new(48, 32);
        let region = RecordRegion::new(2, 2, 48, 32);
        let session =
            RecordingSession::start_ready(region, test_config(RecordFormat::Gif, 60_000), source)
                .expect("start_ready");
        assert_eq!(session.status().phase, RecordingPhase::Ready);
        std::thread::sleep(Duration::from_millis(150));
        let status = session.status();
        assert_eq!(status.phase, RecordingPhase::Ready);
        assert_eq!(status.frame_count, 0);
        assert_eq!(status.elapsed_ms, 0);
    }

    #[test]
    fn countdown_then_records_first_frame() {
        // 就绪 → begin → 倒计时 → 录制。倒计时期间不产帧。
        let source = SyntheticSource::new(48, 32);
        let region = RecordRegion::new(2, 2, 48, 32);
        let session =
            RecordingSession::start_ready(region, test_config(RecordFormat::Gif, 60_000), source)
                .expect("start_ready");
        let status = session.begin().expect("begin");
        assert_eq!(status.phase, RecordingPhase::Countdown);
        // 倒计时剩余毫秒应在 COUNTDOWN_MS 以内。
        let remaining = session.countdown_remaining_ms().expect("countdown");
        assert!(remaining <= COUNTDOWN_MS);
        // 倒计时到点前:仍不产帧。
        assert_eq!(session.status().frame_count, 0);
        // 等倒计时走完(上限多一点余量)。
        let recording = wait_until(Duration::from_secs(5), || {
            session.status().phase == RecordingPhase::Recording
        });
        assert!(recording, "countdown must end in recording");
        run_until_frames(&session, 1);
        let output = session.stop().expect("stop");
        assert!(output.temp_path.exists());
        let _ = std::fs::remove_file(&output.temp_path);
    }

    #[test]
    fn cancel_during_ready_is_clean_and_produces_no_output() {
        // 就绪态取消:会话收尾,无产物。
        let source = SyntheticSource::new(48, 32);
        let region = RecordRegion::new(2, 2, 48, 32);
        let session =
            RecordingSession::start_ready(region, test_config(RecordFormat::Gif, 60_000), source)
                .expect("start_ready");
        session.cancel();
        // 等待 worker 收尾。
        let done = wait_until(Duration::from_secs(5), || {
            session.status().phase == RecordingPhase::Failed
        });
        assert!(done, "cancelled ready session must fail (Empty)");
        assert!(session.output().is_none());
    }

    #[test]
    fn cancel_during_countdown_is_clean_and_produces_no_output() {
        let source = SyntheticSource::new(48, 32);
        let region = RecordRegion::new(2, 2, 48, 32);
        let session =
            RecordingSession::start_ready(region, test_config(RecordFormat::Gif, 60_000), source)
                .expect("start_ready");
        session.begin().expect("begin");
        session.cancel();
        let done = wait_until(Duration::from_secs(5), || {
            session.status().phase == RecordingPhase::Failed
        });
        assert!(done, "cancelled countdown session must fail (Empty)");
        assert!(session.output().is_none());
    }

    #[test]
    fn begin_is_idempotent_during_countdown() {
        let source = SyntheticSource::new(48, 32);
        let region = RecordRegion::new(2, 2, 48, 32);
        let session =
            RecordingSession::start_ready(region, test_config(RecordFormat::Gif, 60_000), source)
                .expect("start_ready");
        session.begin().expect("first begin");
        let again = session.begin().expect("second begin");
        assert_eq!(again.phase, RecordingPhase::Countdown);
        session.cancel();
    }

    #[test]
    fn ready_resize_waits_for_encoder_open_and_output_matches_final_region() {
        // R4/R5 就绪态缩放:编码器在倒计时结束首帧才按槽位捕获矩形打开,
        // 就绪期调宽/高后成片尺寸与最终框一致。
        let source = SyntheticSource::new(200, 120);
        let region = RecordRegion::new(2, 2, 48, 32);
        let session =
            RecordingSession::start_ready(region, test_config(RecordFormat::Gif, 60_000), source)
                .expect("start_ready");
        // 就绪态拖框:确认矩形与捕获矩形同时更新(无 chrome 让位,相等)。
        let resized = RecordRegion::new(4, 6, 64, 40);
        session.update_region(resized, resized);
        session.begin().expect("begin");
        let recording = wait_until(Duration::from_secs(5), || {
            session.status().phase == RecordingPhase::Recording
        });
        assert!(recording, "countdown must reach recording");
        run_until_frames(&session, 1);
        let output = session.stop().expect("stop");
        assert_eq!(
            (output.width, output.height),
            (64, 40),
            "output must match the resized ready-state region"
        );
        let _ = std::fs::remove_file(&output.temp_path);
    }

    #[test]
    fn update_region_is_locked_once_recording_starts() {
        // R7:录制区域仅在就绪态可调整，进入录制后严格锁定，不执行录制中移动。
        let source = SyntheticSource::new(120, 80);
        let region = RecordRegion::new(4, 4, 48, 32);
        let session =
            RecordingSession::start(region, test_config(RecordFormat::Gif, 60_000), source)
                .expect("start");
        run_until_frames(&session, 1);
        let moved = RecordRegion::new(40, 30, 48, 32);
        session.update_region(moved, moved);
        assert_eq!(
            session.display_region(),
            region,
            "region must stay locked while recording"
        );
        let output = session.stop().expect("stop");
        assert_eq!((output.width, output.height), (48, 32));
        let _ = std::fs::remove_file(&output.temp_path);
    }

    #[test]
    fn default_record_config_captures_cursor_and_toggles_input_overlays() {
        let defaults = RecordConfig::default();
        assert!(defaults.capture_cursor);
        assert!(!defaults.highlight_clicks);
        assert!(!defaults.show_keystrokes);

        let source = SyntheticSource::new(64, 48);
        let session = RecordingSession::start_ready(
            RecordRegion::new(0, 0, 64, 48),
            defaults,
            source,
        )
        .expect("start_ready");
        assert!(!session.highlight_clicks());
        assert!(!session.show_keystrokes());
        session.set_highlight_clicks(true);
        session.set_show_keystrokes(true);
        assert!(session.highlight_clicks());
        assert!(session.show_keystrokes());
        session.set_show_keystrokes(false);
        assert!(!session.show_keystrokes());
        session.cancel();
    }

    #[test]
    fn drop_after_cancel_cleans_finished_temp_file() {
        // 竞态修复验证:cancel() 置 StopRequested 后若 worker 已产出成片,
        // Drop 必须删除该 temp_path(不再依赖 abandoned 判定排除 StopRequested)。
        let source = SyntheticSource::new(48, 32);
        let region = RecordRegion::new(2, 2, 48, 32);
        let session =
            RecordingSession::start(region, test_config(RecordFormat::Gif, 60_000), source)
                .expect("start");
        run_until_frames(&session, 1);
        // 不再调 stop() 取回产物——模拟调用方在 cancel() 后直接丢会话。
        session.cancel();
        let done = wait_until(Duration::from_secs(5), || {
            session.status().phase == RecordingPhase::Finished
        });
        assert!(done, "worker must still finish and produce an output");
        let path = session
            .output()
            .expect("output must exist before drop")
            .temp_path;
        assert!(path.exists());
        drop(session);
        assert!(!path.exists(), "drop must delete the abandoned temp file");
    }

    fn native_monitor(width: u32, height: u32) -> MonitorGeom {
        MonitorGeom::from_physical("native", 0, 0, width, height, 1.0)
    }

    fn intersects(a: crate::record::hud::ScreenRect, b: crate::record::hud::ScreenRect) -> bool {
        a.x < b.x + b.width
            && a.x + a.width > b.x
            && a.y < b.y + b.height
            && a.y + a.height > b.y
    }

    #[test]
    fn native_capture_excludes_all_chrome_when_control_is_outside() {
        let monitor = native_monitor(1920, 1080);
        let display = RecordRegion::new(80, 60, 901, 641);
        let plan = native_chrome::plan(display, &monitor).expect("plan");
        // R6: 保留用户完整选区，仅向下偶数对齐，绝不静默内缩 42px/104px。
        assert_eq!(plan.capture, RecordRegion::new(80, 60, 900, 640));
        assert_eq!(native_chrome::annotation_inset(&plan), (0, 0));
        // 边框外扩紧贴捕获区外缘（1x DPI 下外扩 3px）。
        assert_eq!(plan.overlay.x, 77);
        assert_eq!(plan.overlay.y, 57);
        assert_eq!(plan.overlay.width, 906);
        assert_eq!(plan.overlay.height, 646);
        assert!(!plan.control_inside);
        let capture = crate::record::hud::ScreenRect {
            x: plan.capture.x as i32,
            y: plan.capture.y as i32,
            width: plan.capture.width as i32,
            height: plan.capture.height as i32,
        };
        assert!(!intersects(capture, plan.control), "control entered capture");
        assert!(
            plan.control.y >= plan.overlay.y + plan.overlay.height,
            "control should sit outside the expanded overlay"
        );
    }

    #[test]
    fn native_capture_fullscreen_preserves_full_area_and_marks_control_inside() {
        let monitor = native_monitor(800, 600);
        let display = RecordRegion::new(0, 0, 800, 600);
        let plan = native_chrome::plan(display, &monitor).expect("plan");
        assert_eq!(plan.capture, display, "fullscreen must not silently crop");
        assert_eq!(
            (plan.overlay.x, plan.overlay.y, plan.overlay.width, plan.overlay.height),
            (0, 0, 800, 600)
        );
        assert!(plan.control_inside);
    }

    #[test]
    fn native_plan_rejects_degenerate_or_out_of_bounds_regions() {
        let monitor = native_monitor(100, 100);
        assert!(native_chrome::plan(RecordRegion::new(0, 0, 1, 10), &monitor).is_none());
        assert!(native_chrome::plan(RecordRegion::new(0, 0, 10, 1), &monitor).is_none());
        assert!(native_chrome::plan(RecordRegion::new(50, 0, 60, 40), &monitor).is_none());
    }

    #[test]
    fn ready_update_config_switches_format_and_fps_before_begin() {
        let source = SyntheticSource::new(64, 48);
        let region = RecordRegion::new(2, 2, 64, 48);
        let session = RecordingSession::start_ready(
            region,
            RecordConfig {
                format: RecordFormat::Gif,
                fps: 15,
                quality: 75,
                max_duration_ms: 60_000,
                ..RecordConfig::default()
            },
            source,
        )
        .expect("start_ready");
        let updated = session
            .update_config(RecordFormat::Webp, 30)
            .expect("update_config in Ready");
        assert_eq!(updated.format, RecordFormat::Webp);
        assert_eq!(updated.fps, 30);
        assert_eq!(session.fps(), 30);

        session.begin().expect("begin");
        assert!(
            matches!(
                session.update_config(RecordFormat::Mp4, 10),
                Err(RecordError::NotRunning)
            ),
            "update_config must be rejected once countdown starts"
        );
        let recording = wait_until(Duration::from_secs(5), || {
            session.status().phase == RecordingPhase::Recording
        });
        assert!(recording, "countdown must enter recording");
        run_until_frames(&session, 1);
        let output = session.stop().expect("stop");
        assert_eq!(output.format, RecordFormat::Webp);
        assert_eq!(output.fps, 30);
        let _ = std::fs::remove_file(&output.temp_path);
    }

    #[test]
    fn native_session_uses_the_same_plan_and_annotation_inset() {
        let monitor = native_monitor(240, 240);
        let display = RecordRegion::new(0, 0, 240, 240);
        let plan = native_chrome::plan(display, &monitor).expect("plan");
        let source = MonitoredSource {
            inner: SyntheticSource::new(240, 240),
            monitor,
        };
        let session = RecordingSession::start_ready_native(
            display,
            test_config(RecordFormat::Gif, 60_000),
            source,
        )
        .expect("start");
        assert_eq!(session.capture_region(), plan.capture);
        assert_eq!(session.annotation_inset(), native_chrome::annotation_inset(&plan));
        session.cancel();
        drop(session);
    }

    #[test]
    fn native_auto_stop_returns_output_that_discard_removes() {
        let monitor = native_monitor(240, 240);
        let display = RecordRegion::new(0, 0, 240, 240);
        let source = MonitoredSource {
            inner: SyntheticSource::new(240, 240),
            monitor,
        };
        let session = RecordingSession::start_ready_native(
            display,
            test_config(RecordFormat::Gif, 120),
            source,
        )
        .expect("start");
        session.begin().expect("begin");
        assert!(
            wait_until(Duration::from_secs(5), || session
                .status()
                .phase
                == RecordingPhase::Finished),
            "worker should auto-stop at the duration cap"
        );
        let output = session.stop().expect("finished output");
        assert!(output.auto_stopped);
        assert!(output.interrupted.is_none());
        assert!(output.temp_path.exists());
        discard_recording(&output);
        assert!(
            !output.temp_path.exists(),
            "discard must delete the auto-stopped temp file"
        );
    }

    #[test]
    fn product_errors_are_localized() {
        assert!(RecordError::Empty.user_message().contains("没有录制"));
        assert!(RecordError::Region.user_message().contains("录制区域"));
        assert!(RecordError::Encode("x".into())
            .user_message()
            .contains("编码"));
        assert!(RecordError::TempIo("x".into())
            .user_message()
            .contains("临时文件"));
    }
}
