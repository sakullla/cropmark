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

pub(crate) use cropmark_media::encoder;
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
use crate::settings;

pub use cropmark_core::record::{
    native_chrome, RecordConfig, RecordError, RecordFormat, RecordRegion, DEFAULT_FPS,
    MAX_RECORDING_MS,
};
pub use save::{
    discard_recording, estimate_export_bytes, export_trimmed_recording, keep_pending_recording,
    move_output_atomic, pending_recordings, remove_pending_recording, resolve_recording_target,
    sweep_stale_temp_files_on_startup, take_pending_recordings, ExportScale, RecordExportError,
    RecordExportOptions, RecordExportOutcome, RecordSaveResult,
};

/// 从当前设置快照读取质量记忆、帧率与键鼠可视化开关。没选过帧率时按格式取默认档。
pub fn config_from_settings<H: ?Sized>(_host: &H, format: RecordFormat) -> RecordConfig {
    let (quality, recording) = match crate::context::get() {
        Some(ctx) => {
            let stored = ctx.settings();
            (stored.export.quality, stored.recording)
        }
        None => (
            settings::ExportQuality::High,
            settings::RecordingSettings::default(),
        ),
    };
    RecordConfig {
        format,
        fps: resolve_recording_fps(format, recording.fps),
        quality: quality.value(),
        max_duration_ms: MAX_RECORDING_MS,
        capture_cursor: recording.capture_cursor,
        highlight_clicks: recording.highlight_clicks,
        show_keystrokes: recording.show_keystrokes,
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
                let value = if ((x + shift) % 16) < 8 { 240 } else { 30 };
                bytes.extend_from_slice(&[value, 120, 220, 255]);
            }
        }
        accept_buffer(RawBuffer::ready(width, height, bytes)).expect("frame")
    }

    struct SyntheticSource {
        width: u32,
        height: u32,
        frames: Arc<AtomicU32>,
    }

    impl FrameSource for SyntheticSource {
        fn capture(&mut self) -> Result<Frame, CaptureError> {
            let index = self.frames.fetch_add(1, Ordering::SeqCst);
            Ok(synthetic_frame(self.width + 4, self.height + 4, index * 3))
        }
    }

    fn wait_until(timeout: Duration, mut cond: impl FnMut() -> bool) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if cond() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        cond()
    }

    #[test]
    fn record_session_lifecycle_pause_even_dims_and_config_sanitize() {
        let sanitized = RecordConfig {
            format: RecordFormat::Mp4,
            fps: 999,
            quality: 0,
            max_duration_ms: 999_999_999,
            ..RecordConfig::default()
        }
        .sanitized();
        assert!(sanitized.fps <= 60 && sanitized.quality >= 1 && sanitized.max_duration_ms <= MAX_RECORDING_MS);

        // MP4 奇数宽高自动裁剪为偶数；暂停/恢复幂等且不阻塞正常停止输出
        let source = SyntheticSource { width: 49, height: 33, frames: Arc::new(AtomicU32::new(0)) };
        let cfg = RecordConfig {
            format: RecordFormat::Mp4,
            fps: 50,
            quality: 75,
            max_duration_ms: 60_000,
            ..RecordConfig::default()
        };
        let session = RecordingSession::start(RecordRegion::new(2, 2, 49, 33), cfg, source).expect("start");
        assert!(wait_until(Duration::from_secs(5), || session.status().frame_count >= 2));
        session.pause().expect("pause");
        assert_eq!(session.status().phase, RecordingPhase::Paused);
        session.resume().expect("resume");
        assert_eq!(session.status().phase, RecordingPhase::Recording);
        let output = session.stop().expect("stop");
        assert_eq!(output.format, RecordFormat::Mp4);
        assert_eq!((output.width, output.height), (48, 32));
        assert!(output.frame_count >= 2 && output.temp_path.is_file());
        assert!(session.pause().is_err(), "finished session must reject pause");

        // 原子保存到目标路径并清理临时文件
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("clip.mp4");
        save::move_output_atomic(&output, &target).expect("atomic move");
        assert!(target.is_file() && !output.temp_path.exists());
    }
}
