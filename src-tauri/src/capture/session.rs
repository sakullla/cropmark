use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use super::{CaptureHost, HostArg};
use crate::host;
use serde::{Deserialize, Serialize};

use super::buffer::{
    crop_rgba, encode_png, rotate_frame_ccw, rotate_frame_cw, validate_frame, Frame,
};
use super::error::CaptureError;
use super::geometry::{
    crop_from_logical, monitor_at_physical, monitor_dest, monitor_key, stitch_views,
    virtual_canvas, CanvasFault, LogicalRect, MonitorGeom, RgbaView, VirtualCanvas,
    STITCH_BACKGROUND,
};
use super::hide::{
    grab_allowed, hide_not_presented_error, plan_delay, wait_compositor_presented,
    wait_until_hidden, HideWait, RecordedSurface, SurfaceKind,
};
use super::platform;
use super::ui::{self, DelayPayload, OverlayPayload, PreviewPayload};
use super::windows_list::ListedWindow;
use crate::annotate::{rasterize_lenient, transformed_all, Annotation, FrameTransform};
use crate::clipboard::{self, ClipboardGuard};
use crate::hotkeys::CaptureMode;
use crate::ocr::OcrDocument;

pub use cropmark_core::error::FullscreenTarget;

pub fn effective_fullscreen_target(
    multi_monitor: bool,
    target: FullscreenTarget,
) -> FullscreenTarget {
    if multi_monitor {
        target
    } else {
        FullscreenTarget::Pointer
    }
}

pub struct CaptureRuntime {
    inner: Mutex<Option<ActiveSession>>,
    last_error: Mutex<Option<CaptureError>>,
    /// R8: 最近一次失败抓取是否来自「直接区域 OCR」，供错误窗重试精确恢复 `direct_ocr`。
    last_error_direct_ocr: AtomicBool,
    /// R3:活动录制会话。选区入口启动;托盘(停止/保存)与后续录制 HUD 消费,
    /// 同一时间最多一个。
    recording: Mutex<Option<crate::record::RecordingSession>>,
}

static CAPTURE_RUNTIME: OnceLock<CaptureRuntime> = OnceLock::new();

/// 进程级抓取运行时。原 `app.manage(CaptureRuntime)` 的状态迁到进程级槽位，
/// 抓取、预览与录制共用同一份。
pub(crate) fn capture_runtime() -> &'static CaptureRuntime {
    CAPTURE_RUNTIME.get_or_init(CaptureRuntime::default)
}

impl Default for CaptureRuntime {
    fn default() -> Self {
        Self {
            inner: Mutex::new(None),
            last_error: Mutex::new(None),
            last_error_direct_ocr: AtomicBool::new(false),
            recording: Mutex::new(None),
        }
    }
}

// 原生预览直接读取 freeze。只在请求二进制载荷时才把画面编码为 PNG。
#[derive(Clone)]
struct PreviewMetadata {
    annotations: Vec<Annotation>,
    copy: ui::PreviewCopyState,
}

impl PreviewMetadata {
    fn clean() -> Self {
        Self {
            annotations: Vec::new(),
            copy: ui::PreviewCopyState::Disabled,
        }
    }

    fn payload(&self, frame: &Frame) -> Result<PreviewPayload, CaptureError> {
        let png = encode_png(frame)?;
        Ok(ui::preview_payload(
            frame,
            &png,
            self.copy,
            &self.annotations,
        ))
    }
}

struct ActiveSession {
    mode: CaptureMode,
    busy: bool,
    delay_ms: u64,
    hide: HideWait,
    freeze: Option<Frame>,
    overlay: Option<OverlayPayload>,
    preview: Option<PreviewMetadata>,
    monitor: Option<MonitorGeom>,
    windows: Vec<ListedWindow>,
    clipboard: ClipboardGuard,
    preview_opened: bool,
    file_written: bool,
    cancelled: bool,
    frame_deadline: Option<Instant>,
    started_at: Instant,
    /// 会话代际(ADR-16):旧壳结果携带自己的代际,不符则丢弃,不作用于新会话。
    generation: u64,
    /// 取消受理时刻(Cancelling 阶段计时;看门狗与超时提示用)。
    cancel_requested_at: Option<Instant>,
    /// 贴图再标注(R9):预览会话的回写目标 label;普通截取预览为 None,
    /// 会话被替换/关闭时随之失效。
    writeback: Option<String>,
    /// 选区「取字」打开预览后由前端消费一次,自动进入取字而不是静默退出。
    pending_ocr: bool,
    /// 选区「识别二维码」打开工作区后由前端消费一次,自动开始识别。
    pending_qr: bool,
    /// R8: 通过「直接区域 OCR」热键/入口启动时，选区确认后自动进入预览离线 OCR。
    direct_ocr: bool,
    /// R6:预览会话级旋转/裁剪快照(帧由基准帧重放,标注与取字随步保存)。
    preview_transforms: PreviewTransforms,
    /// 全屏目标;非全屏会话保持指针屏。
    fullscreen_target: FullscreenTarget,
    /// 本次抓取是否来自「重复上次区域」，供失败弹窗重试精确还原入口。
    is_last_region: bool,
    /// 本次采集请求了指针但平台拿不到图像。完成时提示,不阻断输出。
    cursor_unavailable: bool,
}

impl ActiveSession {
    fn new(mode: CaptureMode, delay_ms: u64, now: Instant) -> Self {
        Self {
            mode,
            busy: true,
            delay_ms,
            hide: HideWait::record(Vec::new()),
            freeze: None,
            overlay: None,
            preview: None,
            monitor: None,
            windows: Vec::new(),
            clipboard: ClipboardGuard::default(),
            preview_opened: false,
            file_written: false,
            cancelled: false,
            frame_deadline: None,
            started_at: now,
            generation: next_session_generation(),
            cancel_requested_at: None,
            writeback: None,
            pending_ocr: false,
            pending_qr: false,
            direct_ocr: false,
            preview_transforms: PreviewTransforms::default(),
            fullscreen_target: FullscreenTarget::Pointer,
            is_last_region: false,
            cursor_unavailable: false,
        }
    }

    fn retry_request(&self) -> super::error::RetryRequest {
        if self.is_last_region {
            super::error::RetryRequest::LastRegion {
                delay_ms: self.delay_ms,
            }
        } else {
            super::error::RetryRequest::Capture {
                mode: self.mode,
                delay_ms: self.delay_ms,
                target: self.fullscreen_target.clone(),
            }
        }
    }

    /// Cancelling 阶段:取消请求已受理、清理尚未完成(会话仍占槽位)。
    /// 期间不可完成,新触发等待清理完成而不是被静默吞掉(ADR-16)。
    fn is_cancelling(&self) -> bool {
        self.cancelled
    }
}

/// 会话代际计数器:每次 `ActiveSession::new` 自增,用于丢弃旧壳/旧会话结果。
static SESSION_GENERATION: AtomicU64 = AtomicU64::new(1);

fn next_session_generation() -> u64 {
    SESSION_GENERATION.fetch_add(1, Ordering::SeqCst)
}

/// 看门狗:正常截取远小于 30s;busy 超时说明壳消息泵/线程卡死,
/// 强制重置旧会话,避免"取消一次后再也无法截取"的静默死锁。
const STALE_SESSION_TIMEOUT: Duration = Duration::from_secs(30);

/// Cancelling 清理等待上限:触发落在取消清理窗口内时,等待这段时间让清理
/// 完成后开始新截取;超时给"正在取消"提示,不静默丢弃(ADR-16)。
const CANCEL_CLEARANCE_TIMEOUT: Duration = Duration::from_millis(1500);
/// Cancelling 等待期间的轮询间隔(清理是本进程内的短操作)。
const CANCEL_CLEARANCE_POLL: Duration = Duration::from_millis(20);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BeginDecision {
    IgnoreBusy,
    /// 会话正在取消清理:短时等待后重试,而不是静默忽略。
    WaitForCancelClearance,
    ResetStaleThenBegin,
    Begin,
}

fn begin_decision(session: Option<&ActiveSession>, now: Instant) -> BeginDecision {
    match session {
        Some(current) if current.busy && current.is_cancelling() => {
            let cancelling_for = current
                .cancel_requested_at
                .map(|at| now.saturating_duration_since(at))
                .unwrap_or_default();
            if cancelling_for > STALE_SESSION_TIMEOUT {
                BeginDecision::ResetStaleThenBegin
            } else {
                BeginDecision::WaitForCancelClearance
            }
        }
        Some(current)
            if current.busy
                && now.saturating_duration_since(current.started_at) > STALE_SESSION_TIMEOUT =>
        {
            BeginDecision::ResetStaleThenBegin
        }
        Some(current) if current.busy => BeginDecision::IgnoreBusy,
        _ => BeginDecision::Begin,
    }
}

/// Occupies the session slot unless a live busy capture is still in flight.
/// Returns false when the overlapping request must be ignored.
#[cfg(test)]
fn occupy_session(
    slot: &mut Option<ActiveSession>,
    mode: CaptureMode,
    delay_ms: u64,
    now: Instant,
) -> bool {
    match begin_decision(slot.as_ref(), now) {
        BeginDecision::IgnoreBusy | BeginDecision::WaitForCancelClearance => false,
        BeginDecision::ResetStaleThenBegin | BeginDecision::Begin => {
            *slot = Some(ActiveSession::new(mode, delay_ms, now));
            true
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CancelOutcome {
    pub clipboard_written: bool,
    pub file_written: bool,
    pub preview_opened: bool,
}

impl CancelOutcome {
    pub fn clean() -> Self {
        Self {
            clipboard_written: false,
            file_written: false,
            preview_opened: false,
        }
    }
}

pub use cropmark_capture::{QuietAction, RegionSelection};

/// How a finished capture is presented: `Preview` keeps today's behavior
/// (clipboard + preview window), `Quiet` stays silent and keeps the frame
/// in an idle session for a short TTL (ADR-002).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FinishDisposition {
    Preview,
    Quiet,
}

/// Retention window for the frame kept after a quiet finish.
pub const DEFAULT_FRAME_TTL: Duration = Duration::from_secs(30);

pub fn begin(app: &CaptureHost, mode: CaptureMode, delay_ms: u64, target: FullscreenTarget) {
    begin_inner(app, mode, delay_ms, target, false);
}

/// R8: 直接区域 OCR 入口：框选确认后自动直达预览离线 OCR 检视器。
pub fn begin_direct_ocr(app: &CaptureHost, delay_ms: u64) {
    begin_inner(
        app,
        CaptureMode::Region,
        delay_ms,
        FullscreenTarget::Pointer,
        true,
    );
}

fn begin_inner(
    app: &CaptureHost,
    mode: CaptureMode,
    delay_ms: u64,
    target: FullscreenTarget,
    direct_ocr: bool,
) {
    let app = app.clone();
    let fallback_retry = super::error::RetryRequest::Capture {
        mode,
        delay_ms,
        target: target.clone(),
    };
    host::spawn(async move {
        if let Err(mut error) = run(app.clone(), mode, delay_ms, target, direct_ocr).await {
            if !error.is_cancelled() {
                if error.retry.is_none() {
                    error.retry = Some(fallback_retry);
                }
                let _ = finish_error_with_direct_ocr(&app, error, direct_ocr);
            }
        }
    });
}

/// 托盘"上次区域"直取(R6):先按当前显示环境校验并钳制记录,再走与常规
/// 截取一致的隐藏前置与延时链路;无效记录给 toast 并让菜单回到禁用态,
/// 不打开交互选区。
pub fn begin_last_region(app: &CaptureHost, delay_ms: u64) {
    let app = app.clone();
    let fallback_retry = super::error::RetryRequest::LastRegion { delay_ms };
    host::spawn(async move {
        if let Err(mut error) = run_last_region(app.clone(), delay_ms).await {
            if !error.is_cancelled() {
                if error.retry.is_none() {
                    error.retry = Some(fallback_retry);
                }
                let _ = finish_error(&app, error);
            }
        }
    });
}

fn retry_should_use_direct_ocr(request: &super::error::RetryRequest, direct_ocr: bool) -> bool {
    direct_ocr
        && matches!(
            request,
            super::error::RetryRequest::Capture {
                mode: CaptureMode::Region,
                target: FullscreenTarget::Pointer,
                ..
            }
        )
}

/// 按失败前保留的上下文重新发起抓取（R9 错误恢复闭环，保留 Direct OCR 语义）。
pub fn retry(app: &CaptureHost, request: super::error::RetryRequest) {
    let direct_ocr = take_last_error_direct_ocr(app);
    if retry_should_use_direct_ocr(&request, direct_ocr) {
        if let super::error::RetryRequest::Capture { delay_ms, .. } = request {
            begin_direct_ocr(app, delay_ms);
            return;
        }
    }
    match request {
        super::error::RetryRequest::Capture {
            mode,
            delay_ms,
            target,
        } => begin(app, mode, delay_ms, target),
        super::error::RetryRequest::LastRegion { delay_ms } => begin_last_region(app, delay_ms),
    }
}

/// R23 阶段日志门控(与壳/平台侧同源):触发→hide→抓屏→壳→错误窗,
/// 足以区分"未进壳/挂起/阻塞/错误未显示"。
fn capture_timing_enabled() -> bool {
    std::env::var_os("CROPMARK_CAPTURE_TIMING").is_some()
}

async fn run(
    app: CaptureHost,
    mode: CaptureMode,
    delay_ms: u64,
    target: FullscreenTarget,
    direct_ocr: bool,
) -> Result<(), CaptureError> {
    let Some(generation) = try_begin_with_delay(&app, mode, delay_ms, target).await else {
        return Ok(());
    };
    if direct_ocr {
        with_session_mut(&app, |session| {
            if let Some(current) = session.as_mut().filter(|s| s.generation == generation) {
                current.direct_ocr = true;
            }
        });
    }
    if capture_timing_enabled() {
        eprintln!(
            "Cropmark capture: trigger mode={mode:?} delay_ms={delay_ms} generation={generation}"
        );
    }
    let result = run_capture(&app, mode, delay_ms, generation).await;
    if result.as_ref().is_err_and(|error| error.is_cancelled()) {
        cleanup_cancelled_generation(&app, generation);
        return Ok(());
    }
    result
}

async fn run_capture(
    app: &CaptureHost,
    mode: CaptureMode,
    delay_ms: u64,
    generation: u64,
) -> Result<(), CaptureError> {
    // R1:长截图需要平台连续抓取能力;Wayland/portal 在隐藏产品界面之前
    // 明确失败并给出文案,不产生剪贴板/历史/磁盘输出。
    if mode == CaptureMode::LongCapture && !super::capture_settings().long_capture {
        return Err(CaptureError::unavailable("error.capture.scroll_disabled"));
    }
    if mode == CaptureMode::LongCapture && !platform::scroll_capture_supported() {
        return Err(CaptureError::unavailable(
            "error.capture.scroll_unsupported",
        ));
    }
    let hide_started = Instant::now();
    hide_product_surfaces(app, generation)?;
    if capture_timing_enabled() {
        eprintln!(
            "Cropmark capture: hide done generation={generation} elapsed={:?}",
            hide_started.elapsed()
        );
    }
    wait_delay_before_capture(app, delay_ms, mode, generation).await?;
    match mode {
        CaptureMode::Region => capture_region(app, generation).await,
        CaptureMode::Window => capture_window_mode(app, generation).await,
        CaptureMode::Fullscreen => capture_fullscreen(app, generation).await,
        // R1:长截图复用区域选区壳选一个固定区域,确认后进入滚动会话。
        CaptureMode::LongCapture => capture_long_capture(app, generation).await,
        // R3:录屏复用区域选区壳;原生壳经「录屏」动作确认,Web 覆盖层
        // (Wayland)确认后由 `confirm_region` 分流进录制。
        CaptureMode::Recording => capture_region(app, generation).await,
    }
}

/// 隐藏前置完成后按延时计划展示并等待倒计时(可取消,代际不符即中止);
/// 0 秒立即返回。
async fn wait_delay_before_capture(
    app: &CaptureHost,
    delay_ms: u64,
    mode: CaptureMode,
    generation: u64,
) -> Result<(), CaptureError> {
    // 录屏的倒计时发生在确认之后,矩形保持可见;截图仍按原计划先倒计时。
    if mode == CaptureMode::Recording {
        return Ok(());
    }
    let plan = plan_delay(delay_ms);
    if plan.delay_ms > 0 && !plan.overlay_during_delay {
        show_delay(app, plan.delay_ms, mode)?;
        if wait_delay(app, plan.delay_ms, generation).await? {
            hide_session_surface(app, ui::DELAY)?;
            hide_product_surfaces(app, generation)?;
        }
    }
    Ok(())
}

async fn run_last_region(app: CaptureHost, delay_ms: u64) -> Result<(), CaptureError> {
    let plan = match plan_last_region(&app).await {
        Ok(plan) => plan,
        Err(reason) => {
            // 记录缺失或与当前显示环境无交集:清除记录并提示,菜单变为
            // "暂无记录"禁用态;不隐藏任何产品界面。
            host::forget_last_region();
            ui::show_toast_key(&app, reason.key());
            return Ok(());
        }
    };
    let Some(generation) = try_begin_with_delay(
        &app,
        CaptureMode::Region,
        delay_ms,
        FullscreenTarget::Pointer,
    )
    .await
    else {
        return Ok(());
    };
    with_session_mut(&app, |session| {
        if let Some(current) = session.as_mut().filter(|s| s.generation == generation) {
            current.is_last_region = true;
        }
    });
    hide_product_surfaces(&app, generation)?;
    wait_delay_before_capture(&app, delay_ms, CaptureMode::Region, generation).await?;
    capture_last_region(&app, plan, generation).await
}

/// 上次区域使用前的校验失败:两种都意味着该项当前不可用。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LastRegionPlanError {
    Missing,
    OutOfRange,
}

impl LastRegionPlanError {
    fn key(self) -> &'static str {
        match self {
            Self::Missing => "toast.last_region_missing",
            Self::OutOfRange => "toast.last_region_out_of_range",
        }
    }

    #[cfg(test)]
    fn toast(self) -> String {
        crate::i18n::t(self.key())
    }
}

/// 上次区域直取的执行计划:目标显示器 + 已钳制进该显示器的全局物理区域。
#[derive(Debug, Clone, PartialEq)]
struct FixedRegionPlan {
    monitor: MonitorGeom,
    region: crate::settings::LastRegion,
}

/// 读取记录并按当前显示器列表校验/钳制;记录不存在或与所有显示器都无
/// 交集时返回错误,调用方提示且不进入抓取。读取与显示器枚举都在阻塞线程。
async fn plan_last_region(app: &CaptureHost) -> Result<FixedRegionPlan, LastRegionPlanError> {
    let handle = app.clone();
    host::spawn_blocking(move || {
        let region = super::last_region().ok_or(LastRegionPlanError::Missing)?;
        let monitors = host_monitors(&handle);
        let rects: Vec<crate::settings::LastRegion> = monitors
            .iter()
            .map(|monitor| crate::settings::LastRegion {
                x: monitor.physical_x,
                y: monitor.physical_y,
                width: monitor.physical_width,
                height: monitor.physical_height,
            })
            .collect();
        let (index, clamped) = region
            .clamp_to_monitors(&rects)
            .ok_or(LastRegionPlanError::OutOfRange)?;
        Ok(FixedRegionPlan {
            monitor: monitors[index].clone(),
            region: clamped,
        })
    })
    .await
    .map_err(|_| LastRegionPlanError::OutOfRange)?
}

/// 抓取目标显示器并按钳制后的区域裁剪,把已定画面送进编辑页。
async fn capture_last_region(
    app: &CaptureHost,
    plan: FixedRegionPlan,
    generation: u64,
) -> Result<(), CaptureError> {
    let handle = app.clone();
    host::spawn_blocking(move || {
        require_capture_ready(&handle)?;
        let cursor = cursor_mode(&handle);
        let (frame, outcome) = platform::capture_monitor_with_cursor(&plan.monitor, cursor)?;
        note_cursor(&handle, outcome);
        let (x, y, width, height) = local_crop(&plan.monitor, &plan.region)
            .ok_or_else(|| CaptureError::api("error.capture.last_region_out_of_range"))?;
        let cropped = crop_rgba(&frame, x, y, width, height)?;
        if !session_matches_generation(&handle, generation) {
            return Ok(());
        }
        deliver_fixed_frame(
            &handle,
            cropped,
            Vec::new(),
            Some(plan.monitor),
            Some(generation),
        )
    })
    .await
    .map_err(|_| CaptureError::api("error.capture.thread_failed"))?
}

/// 全局物理区域 → 显示器帧内局部裁剪坐标;计划已钳制,正常必成功,
/// 仍做边界检查保证任何异常数据都不越界。
fn local_crop(
    monitor: &MonitorGeom,
    region: &crate::settings::LastRegion,
) -> Option<(u32, u32, u32, u32)> {
    let x = i64::from(region.x) - i64::from(monitor.physical_x);
    let y = i64::from(region.y) - i64::from(monitor.physical_y);
    if x < 0 || y < 0 {
        return None;
    }
    let x = u32::try_from(x).ok()?;
    let y = u32::try_from(y).ok()?;
    if x.checked_add(region.width)? > monitor.physical_width
        || y.checked_add(region.height)? > monitor.physical_height
    {
        return None;
    }
    Some((x, y, region.width, region.height))
}

/// 触发入口的决策结果(在取消清理窗口内区分"等待重试"与"开始")。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BeginStep {
    /// 已占用会话并分配代际,可以继续 hide/截取。
    Begun(u64),
    /// 另有活跃截取:本触发丢弃;若原生壳仍在,顺手发关闭让它自行取消。
    Ignored,
    /// 会话处于 Cancelling:等待清理完成后重试。
    WaitingForCancel,
}

/// 单次触发尝试:在同一把锁内决策并占用槽位。stale/取消看门狗重置时,
/// 旧会话被取出并在锁外收尾(关闭旧壳、恢复旧产品表面,ADR-16)。
fn place_session(
    slot: &mut Option<ActiveSession>,
    mode: CaptureMode,
    delay_ms: u64,
    now: Instant,
    target: FullscreenTarget,
) {
    let mut session = ActiveSession::new(mode, delay_ms, now);
    session.fullscreen_target = if mode == CaptureMode::Fullscreen {
        target
    } else {
        FullscreenTarget::Pointer
    };
    *slot = Some(session);
}

fn begin_capture(
    app: &CaptureHost,
    mode: CaptureMode,
    delay_ms: u64,
    target: FullscreenTarget,
) -> BeginStep {
    let now = Instant::now();
    let mut stale: Option<ActiveSession> = None;
    let overlay_alive = overlay_still_open(app);
    let step = with_session_mut(app, |slot| match begin_decision(slot.as_ref(), now) {
        BeginDecision::IgnoreBusy | BeginDecision::WaitForCancelClearance if !overlay_alive => {
            // 实测:Esc 后原生壳窗口已销毁,但取消清理若卡在窗口隐藏/派发,
            // 会话仍 busy/cancelling,下一次热键被丢掉。壳已不在就强制开新截取。
            stale = slot.take();
            place_session(slot, mode, delay_ms, now, target.clone());
            BeginStep::Begun(current_generation(slot))
        }
        BeginDecision::IgnoreBusy => BeginStep::Ignored,
        BeginDecision::WaitForCancelClearance => BeginStep::WaitingForCancel,
        BeginDecision::ResetStaleThenBegin => {
            stale = slot.take();
            place_session(slot, mode, delay_ms, now, target.clone());
            BeginStep::Begun(current_generation(slot))
        }
        BeginDecision::Begin => {
            place_session(slot, mode, delay_ms, now, target.clone());
            BeginStep::Begun(current_generation(slot))
        }
    });
    match step {
        BeginStep::Begun(generation) => {
            if let Some(stale) = stale {
                log::warn!("capture reset kind=stale id={generation}");
                eprintln!("Cropmark: stale busy session reset after {STALE_SESSION_TIMEOUT:?}");
                reset_stale_session(app, &stale);
            }
            log::info!(
                "capture start id={generation} mode={mode:?} delay_ms={delay_ms} target={}",
                fullscreen_target_kind(&target)
            );
            // A lingering toast or QuickAccess overlay must not leak into the next capture
            // (hide-before-capture); QuickAccess 通过关闭销毁释放渲染器与过期卡片。
            ui::hide_window(app, ui::TOAST);
            ui::close_window(app, ui::QUICK_ACCESS);
            // 上一轮延时窗的取消不得跨会话误取消本次抓取。
            let _ = crate::ui::delay::take_cancel();
            set_last_error(app, None);
            BeginStep::Begun(generation)
        }
        BeginStep::WaitingForCancel => {
            close_active_native_shell();
            BeginStep::WaitingForCancel
        }
        BeginStep::Ignored => {
            log::debug!("capture ignored mode={mode:?}");
            close_active_native_shell();
            BeginStep::Ignored
        }
    }
}

fn fullscreen_target_kind(target: &FullscreenTarget) -> &'static str {
    match target {
        FullscreenTarget::Pointer => "pointer",
        FullscreenTarget::Monitor(_) => "monitor",
        FullscreenTarget::All => "all",
    }
}

/// 槽位内当前会话的代际(调用方保证刚占用)。
fn current_generation(slot: &Option<ActiveSession>) -> u64 {
    slot.as_ref()
        .map(|current| current.generation)
        .unwrap_or_default()
}

/// 看门狗重置:关闭旧会话记录的原生壳、隐藏会话窗、恢复旧会话隐藏前的
/// 产品表面并广播取消,保证被替换的会话不残留窗口、旧壳结果不落到新会话。
fn reset_stale_session(app: &CaptureHost, stale: &ActiveSession) {
    close_active_native_shell();
    for label in ui::session_window_labels() {
        ui::hide_window(app, label);
    }
    for surface in stale.hide.restore_on_cancel() {
        ui::show_window(app, &surface.label);
    }
    host::notify_capture_cancelled();
    host::restore_pins();
}

/// 关闭当前原生选区壳(若有):stale 重置时让旧壳退出,其随后返回的结果
/// 因代际不符被丢弃。非原生平台为空实现。
#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
fn close_active_native_shell() {
    super::native_overlay::request_shell_close();
}

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
fn close_active_native_shell() {}

#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
fn native_shell_active() -> bool {
    super::native_overlay::shell_is_active()
}

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
fn native_shell_active() -> bool {
    false
}

fn overlay_still_open(app: &CaptureHost) -> bool {
    if native_shell_active() {
        return true;
    }
    // Windows/macOS 区域截取走原生壳;预创建的 Web overlay 若仍报可见,
    // 会把「壳已关、会话还忙」误判成还在截取,第二次热键就被丢掉。
    if region_native_shell() {
        return false;
    }
    ui::is_visible(app, ui::OVERLAY)
}

/// 占用会话槽位或短时等待取消清理完成;超时 toast 提示"正在取消"(ADR-16)。
async fn try_begin_with_delay(
    app: &CaptureHost,
    mode: CaptureMode,
    delay_ms: u64,
    target: FullscreenTarget,
) -> Option<u64> {
    let deadline = Instant::now() + CANCEL_CLEARANCE_TIMEOUT;
    loop {
        match begin_capture(app, mode, delay_ms, target.clone()) {
            BeginStep::Begun(generation) => return Some(generation),
            BeginStep::Ignored => return None,
            BeginStep::WaitingForCancel => {
                if Instant::now() >= deadline {
                    ui::show_toast_key(app, "toast.cancel_in_progress");
                    return None;
                }
                let _ = host::spawn_blocking(|| {
                    std::thread::sleep(CANCEL_CLEARANCE_POLL);
                })
                .await;
            }
        }
    }
}

fn hide_product_surfaces(app: &CaptureHost, generation: u64) -> Result<(), CaptureError> {
    let mut recorded = Vec::new();
    for label in ui::product_window_labels() {
        let visible = ui::is_visible(app, label);
        if visible {
            ui::hide_window(app, label);
        }
        if let Some(kind) = SurfaceKind::from_label(label) {
            recorded.push(RecordedSurface {
                label: label.to_string(),
                kind,
                was_visible: visible,
            });
        }
    }
    let tray_open = platform::tray_popup_visible();
    if tray_open {
        recorded.push(RecordedSurface {
            label: "tray-popup".into(),
            kind: SurfaceKind::TrayPopup,
            was_visible: true,
        });
    }
    platform::dismiss_tray_popup();
    let pins_were_visible = host::any_pin_visible();
    host::lower_pins();
    let quick_access_was_visible = ui::is_visible(app, ui::QUICK_ACCESS);
    if quick_access_was_visible {
        ui::close_window(app, ui::QUICK_ACCESS);
    }
    for label in ui::session_window_labels() {
        if label != ui::DELAY && ui::is_visible(app, label) {
            ui::hide_window(app, label);
        }
    }
    // 先落盘已隐藏记录再等待:即使随后等待超时返回错误,取消/错误路径也能
    // 按记录恢复旧产品表面(ADR-16)。代际不符(旧会话已被替换)立即中止,
    // 旧运行不得写入新会话的 hide 记录。
    with_session_mut(app, |session| {
        let Some(session) = session.as_mut() else {
            return Err(CaptureError::cancelled());
        };
        if session.generation != generation || session.cancelled {
            return Err(CaptureError::cancelled());
        }
        if session.hide.recorded.is_empty() {
            session.hide = HideWait::record(recorded.clone());
        }
        session.hide.request_hide();
        Ok(())
    })?;
    let visible_labels: Vec<&str> = recorded
        .iter()
        .filter(|surface| surface.was_visible && surface.label != "tray-popup")
        .map(|surface| surface.label.as_str())
        .collect();
    if !visible_labels.is_empty() || pins_were_visible || quick_access_was_visible {
        let hidden = wait_until_hidden(
            || {
                (!visible_labels.is_empty() && ui::any_visible(app, &visible_labels))
                    || (pins_were_visible && host::any_pin_visible())
                    || (quick_access_was_visible && ui::is_visible(app, ui::QUICK_ACCESS))
            },
            Duration::from_millis(160),
        );
        if !hidden {
            return Err(hide_not_presented_error());
        }
    }
    wait_compositor_presented();
    with_session_mut(app, |session| {
        let Some(session) = session.as_mut() else {
            return Err(CaptureError::cancelled());
        };
        if session.generation != generation || session.cancelled {
            return Err(CaptureError::cancelled());
        }
        session.hide.commit_presented(true, true)
    })
}

fn hide_session_surface(app: &CaptureHost, label: &str) -> Result<(), CaptureError> {
    ui::hide_window(app, label);
    let hidden = wait_until_hidden(|| ui::is_visible(app, label), Duration::from_millis(400));
    if !hidden {
        return Err(hide_not_presented_error());
    }
    wait_compositor_presented();
    Ok(())
}

fn show_delay(_app: &CaptureHost, delay_ms: u64, mode: CaptureMode) -> Result<(), CaptureError> {
    ui::open_delay(delay_ms, mode)
}

async fn wait_delay(
    app: &CaptureHost,
    delay_ms: u64,
    generation: u64,
) -> Result<bool, CaptureError> {
    let steps = (delay_ms / 100).max(1);
    for _ in 0..steps {
        if crate::ui::delay::take_cancel() {
            cancel_internal(app, Some(generation))?;
            return Err(CaptureError::cancelled());
        }
        if is_cancelled(app) {
            cancel_internal(app, Some(generation))?;
            return Err(CaptureError::cancelled());
        }
        // 旧会话被看门狗替换后立即中止倒计时,不再触碰新会话(ADR-16)。
        if !session_matches_generation(app, generation) {
            return Err(CaptureError::cancelled());
        }
        let _ = host::spawn_blocking(|| {
            std::thread::sleep(Duration::from_millis(100));
        })
        .await;
    }
    Ok(true)
}

/// C 键取色回调:复制 HEX+RGB 文本并 toast 反馈;剪贴板失败提示失败。
#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
fn copy_color_feedback(text: &str, hex: &str) {
    if capture_timing_enabled() {
        eprintln!("Cropmark color copy: hook ran, hex={hex}");
    }
    let toast = |key: &str, params: &[(&str, &str)]| {
        ui::show_toast_key_params(&CaptureHost, key, params);
    };
    match clipboard::copy_text(text) {
        Ok(()) => toast("toast.color_copied", &[("hex", hex)]),
        Err(_) => toast("toast.color_copy_failed", &[]),
    }
}

/// 选区壳还开着时的说明(录屏区域放不进格式)。不取消会话。
#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
fn shell_notice(message: &str) {
    ui::show_toast_with_tone(&CaptureHost, message, ui::ToastTone::Warning);
}

/// R6: Space 懒加载写回当前会话的窗口列表与 `CaptureMode::Window`（代际校验）。
#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
fn apply_lazy_windows_to_slot(
    session: &mut Option<ActiveSession>,
    generation: u64,
    listed: Vec<ListedWindow>,
) -> bool {
    let Some(current) = session.as_mut() else {
        return false;
    };
    if current.cancelled || current.generation != generation {
        return false;
    }
    current.windows = listed;
    current.mode = CaptureMode::Window;
    true
}

/// R6:区域空闲态按 Space 切入窗口模式时懒加载全显示器窗口候选，
/// 同步写回当前会话的 `windows` 与 `CaptureMode::Window`。
#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
fn load_windows_for_shell() -> Vec<super::selection::WorkspaceWindow> {
    let target = with_session(&CaptureHost, |session| {
        let current = session.as_ref()?;
        let monitor = current.monitor.clone()?;
        let frame = current.freeze.as_ref()?;
        Some((monitor, (frame.width, frame.height), current.generation))
    });
    let Some((monitor, frame_size, generation)) = target else {
        return Vec::new();
    };
    let listed = platform::list_windows(platform::self_pid())
        .map(|windows| super::windows_list::selectable_windows(&windows, platform::self_pid()))
        .unwrap_or_default();
    let _ = with_session_mut(&CaptureHost, |session| {
        apply_lazy_windows_to_slot(session, generation, listed.clone())
    });
    super::selection::WorkspaceRequest::from_listed_on_monitor(
        super::selection::WorkspaceMode::Window,
        &listed,
        &monitor,
        frame_size,
    )
    .windows
}

/// R2:读取系统剪贴板纯文本（供覆盖层内联文本编辑 Ctrl/Cmd+V 粘贴）。
#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
fn read_clipboard_text_for_shell() -> Option<String> {
    arboard::Clipboard::new()
        .ok()
        .and_then(|mut clipboard| clipboard.get_text().ok())
        .filter(|text| !text.is_empty())
}

/// R4:窗口阴影开关（`S` 快捷键或动作条按钮）切换时即时持久化到用户设置。
#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
fn set_window_shadow_from_shell(enabled: bool) {
    let Some(context) = crate::context::get() else {
        return;
    };
    let mut settings = context.settings();
    if settings.capture.window_shadow == enabled {
        return;
    }
    settings.capture.window_shadow = enabled;
    context.replace_settings(settings.clone());
    let _ = crate::settings::save_to_path(&context.paths.settings_file(), &settings);
    context
        .events
        .emit(crate::events::AppEvent::SettingsChanged);
}

/// R21:选区即时标注的样式与文本输入能力。样式沿用 `AnnotationDefaults`
/// (R8 记忆);三平台原生壳都具备文本输入通道(Windows WM_CHAR/IME、
/// macOS NSTextInputClient、Linux X11 XIM+直输回退),工具条含文字工具。
#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
fn annotation_options_from(_app: &CaptureHost) -> super::selection::AnnotationOptions {
    let defaults = super::annotation_defaults();
    super::selection::AnnotationOptions {
        color: defaults.color,
        stroke_width: defaults.width,
        text_size: defaults.text_size,
        number_start: defaults.number_start,
        text_input: true,
    }
}

/// 原生覆盖层的一次会话形态。区域/录屏/长截图共用区域框选；窗口模式在
/// 冻结帧上按平台窗口列表高亮。全屏截取直接打开预览，不需要选区壳。
#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
#[derive(Debug, Clone)]
enum NativeWorkspaceMode {
    Region,
    Recording,
    Window(Vec<ListedWindow>),
}

/// 把会话形态换算成一次工作区请求。窗口模式把平台窗口矩形裁进冻结帧；
/// 录屏与区域共用可框选的区域工作区。
#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
fn workspace_request_for(
    kind: &NativeWorkspaceMode,
    monitor: &MonitorGeom,
    frame: &Frame,
) -> super::selection::WorkspaceRequest {
    match kind {
        NativeWorkspaceMode::Region => super::selection::WorkspaceRequest::region(),
        NativeWorkspaceMode::Recording => super::selection::WorkspaceRequest::recording(),
        NativeWorkspaceMode::Window(windows) => {
            super::selection::WorkspaceRequest::from_listed_on_monitor(
                super::selection::WorkspaceMode::Window,
                windows,
                monitor,
                (frame.width, frame.height),
            )
        }
    }
}

/// 原生壳路径(Windows/macOS/Linux X11 与 layer-shell):冻结像素并交给
/// 平台壳,按壳结果走 Preview/Quiet/取消分发(三平台同构,ADR-008)。
/// 结果分发前校验会话代际:被 stale 重置替换后,旧壳结果直接丢弃(ADR-16)。
#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
async fn capture_region_native(
    app: &CaptureHost,
    generation: u64,
    kind: NativeWorkspaceMode,
) -> Result<(), CaptureError> {
    capture_region_native_with(app, generation, kind, None).await
}

#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
async fn capture_region_native_with(
    app: &CaptureHost,
    generation: u64,
    kind: NativeWorkspaceMode,
    pregrabbed: Option<(Frame, MonitorGeom)>,
) -> Result<(), CaptureError> {
    use super::native_overlay::{RegionOutcome, WindowExit, WorkspaceOutcome};

    let handle = app.clone();
    let (picked, defer_window_only_notice) = host::spawn_blocking(move || {
        // 延时窗取消可能恰好在进入原生壳前到达:先取像素前再消费一次。
        if crate::ui::delay::take_cancel() {
            return Err(CaptureError::cancelled());
        }
        let (frame, monitor) = match pregrabbed {
            Some(grabbed) => grabbed,
            None => grab_pointer_screen(&handle)?,
        };
        let windows = match &kind {
            NativeWorkspaceMode::Window(windows) => windows.clone(),
            _ => Vec::new(),
        };
        store_freeze(&handle, frame.clone(), monitor.clone(), windows, generation)?;
        let request = workspace_request_for(&kind, &monitor, &frame);
        // R19:旧入口开关(取字/贴图/复制/保存/放大镜/光标提示/即时标注)已按
        // 常开语义移除;R9:长截图与全部标注工具去门控常开,普通区域选区固定
        // 传入全开的能力集;R3:录屏动作由设置开关门控,录屏模式只保留「录屏」
        // 确认路径(与长截图同构,避免选区内标注的屏幕坐标与录制区域错位)。
        let mode = with_session(&handle, |session| {
            session.as_ref().map(|current| current.mode)
        })
        .unwrap_or(CaptureMode::Region);
        let mut flags = recording_selection_flags(
            mode,
            super::recording_settings().enabled,
            super::capture_settings().long_capture,
        );
        let region_tools = super::region_tools();
        flags.tools = region_tools_from_settings(region_tools);
        flags.ocr_entry = region_tools.ocr;
        flags.qr_entry = region_tools.qr;
        flags.toolbar_quick_save = flags.toolbar_save && region_tools.quick_save;
        // 贴图固定出现(录屏/长截图壳自己关掉 toolbar_pin)。直线跟随箭头,模糊跟随马赛克。
        if flags.toolbar_pin {
            flags.pin_entry = true;
        }
        flags.mode_line = flags.tools.arrow;
        flags.mode_blur = flags.tools.mosaic;
        flags.window_shadow = super::capture_settings().window_shadow;
        flags.allow_window_switch = matches!(mode, CaptureMode::Region | CaptureMode::Window);
        let recording_format = super::recording_settings().format;
        if mode == CaptureMode::Recording {
            flags.record_even = recording_format == crate::record::RecordFormat::Mp4;
            flags.confirm_delay_ms = super::capture_settings().delay_ms();
            flags.recording_entry = true;
        }
        if flags.recording || mode == CaptureMode::Recording {
            flags.record_format = Some(recording_format);
            flags.record_fps =
                crate::record::config_from_settings(&handle, recording_format).fps;
        }
        // 区域选区:Unavailable 仍在壳前走自由框选提示。WindowOnly 只记下,
        // 等壳关掉再提示——原生壳盖住原生 toast,提前显示会自隐并吃掉名额。
        // 确认进全屏工作区时不在壳后弹 toast:覆盖层 load 后的 setFocus 会把
        // 同级置顶 toast 盖住,那一次改画在工作区表面上。
        // LongCapture/Recording 复用本壳但不需要该说明。
        let snap_notice = if mode == CaptureMode::Region {
            plan_snap_notice(super::snap::platform_capability())
        } else {
            SnapNoticePlan::none()
        };
        if let Some(key) = snap_notice.immediate {
            ui::show_toast_key(&handle, key);
        }
        let annotation_options = annotation_options_from(&handle);
        let picked = super::native_overlay::pick_workspace(
            &frame,
            &monitor,
            request,
            flags,
            annotation_options,
            super::native_overlay::ShellHooks {
                copy_color: copy_color_feedback,
                notify: shell_notice,
                load_windows: load_windows_for_shell,
                set_window_shadow: set_window_shadow_from_shell,
                read_clipboard_text: read_clipboard_text_for_shell,
                palette: crate::ui::theme::Theme::from_settings(&super::stored_settings())
                    .core_palette(
                        super::selection::composer::system_prefers_dark().unwrap_or(false),
                    ),
            },
        );
        Ok((picked, snap_notice.after_shell))
    })
    .await
    .map_err(|_| CaptureError::api("error.capture.thread_failed"))??;
    if capture_timing_enabled() {
        eprintln!("Cropmark capture: region shell outcome={picked:?} generation={generation}");
    }
    if !session_matches_generation(app, generation) {
        if capture_timing_enabled() {
            eprintln!("Cropmark capture: region shell result discarded (stale generation)");
        }
        // 新会话可能已经在开壳。这次不提示、也不占名额。
        cleanup_cancelled_generation(app, generation);
        return Ok(());
    }
    // 以长截图模式进入时,Enter/「标注」确认都转为开始滚动会话。
    let long_mode = with_session(app, |session| {
        session
            .as_ref()
            .is_some_and(|current| current.mode == CaptureMode::LongCapture)
    });
    // R3:以录屏模式进入时,Enter/「标注」确认都转为开始录制会话。
    let recording_mode = with_session(app, |session| {
        session
            .as_ref()
            .is_some_and(|current| current.mode == CaptureMode::Recording)
    });
    // R8:以「直接区域 OCR」热键/入口进入时，确认选区自动进入预览离线 OCR。
    let direct_ocr = with_session(app, |session| {
        session
            .as_ref()
            .is_some_and(|current| current.generation == generation && current.direct_ocr)
    });
    let shell_returned = picked.is_ok();
    let mut quiet_result = false;
    let dispatched = match picked {
        Err(error) => Err(error),
        Ok(WorkspaceOutcome::Window(request)) => {
            quiet_result = matches!(
                request.exit,
                WindowExit::Copy | WindowExit::Save | WindowExit::QuickSave | WindowExit::Pin
            );
            confirm_window_with(app, request, Some(generation)).await
        }
        Ok(WorkspaceOutcome::Region(outcome)) => {
            // R6: 从窗口模式按 Space 切回区域框选并确认时，将历史/文件名模式同步回 Region。
            if !long_mode && !recording_mode && !matches!(outcome, RegionOutcome::Cancelled) {
                with_session_mut(app, |session| {
                    if let Some(current) = session.as_mut() {
                        if current.generation == generation
                            && !current.cancelled
                            && current.mode == CaptureMode::Window
                        {
                            current.mode = CaptureMode::Region;
                        }
                    }
                });
            }
            match outcome {
            RegionOutcome::Recording(rect, annotations) => {
                start_recording_from_shell(app, rect, annotations, generation)
            }
            RegionOutcome::Preview(rect, annotations)
            | RegionOutcome::Annotate(rect, annotations)
                if recording_mode =>
            {
                start_recording_from_shell(app, rect, annotations, generation)
            }
            RegionOutcome::LongCapture(rect, annotations, axis) => {
                start_scroll_session(app, rect, annotations, axis, generation)
            }
            RegionOutcome::Preview(rect, annotations)
            | RegionOutcome::Annotate(rect, annotations)
                if long_mode =>
            {
                start_scroll_session(
                    app,
                    rect,
                    annotations,
                    super::scroll::CaptureAxis::default(),
                    generation,
                )
            }
            RegionOutcome::Preview(rect, annotations)
            | RegionOutcome::Annotate(rect, annotations) => {
                commit_region_to_workspace(app, rect, annotations, direct_ocr, false, generation)
                    .await
            }
            // R2:壳上的「取字」不再静默复制;提交区域并置 `pending_ocr`,工作区
            // 覆盖层打开后自动进入取字。取字前不写剪贴板(含不再先写 PNG)。
            RegionOutcome::Ocr(rect, annotations) => {
                commit_region_to_workspace(app, rect, annotations, true, false, generation).await
            }
            // R4:壳上的「识别二维码」提交区域并置 `pending_qr`。二维码打开按图片
            // 大小的预览并自动识别,不进入全屏冻结层;不写剪贴板、不打开链接。
            RegionOutcome::Qr(rect, annotations) => {
                commit_region_to_workspace(app, rect, annotations, false, true, generation).await
            }
            // 复制/保存/快存/贴图在选区上直接完成,不打开工作区。
            RegionOutcome::Quiet(rect, action, annotations) => {
                quiet_result = true;
                finish_region_with(
                    app,
                    RegionSelection {
                        x: rect.x,
                        y: rect.y,
                        width: rect.width,
                        height: rect.height,
                    },
                    annotations,
                    action,
                    Some(generation),
                )
                .await
            }
            RegionOutcome::Cancelled => {
                // 壳已经退出,不要再 PostMessage(WM_CLOSE):否则会关掉紧接着
                // 第二次热键建起来的新选区窗(实测 Esc 后再截覆盖层出不来)。
                if let Some((generation, restore)) = accept_cancel(app, Some(generation)) {
                    finish_cancel(app, generation, restore, false);
                }
                Ok(())
            }
            }
        }
    };
    // 壳正常返回后的提示。全屏工作区在打开成功时占名额,并把说明画进覆盖层,
    // 避免随后 setFocus 盖住 toast。复制/保存/贴图先留结果 toast,结束后再提示;
    // 期间若新壳或覆盖层已经挡住,不占名额。建壳失败或结果失败都不占名额。
    if defer_window_only_notice && shell_returned && dispatched.is_ok() {
        if quiet_result {
            present_window_only_notice_after_result(app.clone());
        } else if let Some(key) = claim_window_only_notice(&SNAP_WINDOW_ONLY_NOTICE_SHOWN) {
            ui::show_toast_key(app, key);
        }
    }
    dispatched
}

/// R2/R4:原生壳把已确认区域交给工作区覆盖层。`pending_ocr` / `pending_qr`
/// 为 true 时覆盖层打开后自动进入取字/二维码识别;不写剪贴板、不打开预览。
#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
async fn commit_region_to_workspace(
    app: &CaptureHost,
    rect: super::geometry::PhysicalRect,
    annotations: Vec<Annotation>,
    pending_ocr: bool,
    pending_qr: bool,
    generation: u64,
) -> Result<(), CaptureError> {
    let handle = app.clone();
    host::spawn_blocking(move || {
        commit_shell_region(
            &handle,
            RegionSelection {
                x: rect.x,
                y: rect.y,
                width: rect.width,
                height: rect.height,
            },
            annotations,
            pending_ocr,
            pending_qr,
            generation,
        )
    })
    .await
    .map_err(|_| CaptureError::api("error.capture.thread_failed"))??;
    Ok(())
}

/// R1:选区确认后交给滚动会话(固定区域周期抓取 + 按轴拼接 + 控制窗)。
#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
fn start_scroll_session(
    app: &CaptureHost,
    rect: super::geometry::PhysicalRect,
    annotations: Vec<Annotation>,
    axis: super::scroll::CaptureAxis,
    generation: u64,
) -> Result<(), CaptureError> {
    super::scroll::start(
        app,
        generation,
        RegionSelection {
            x: rect.x,
            y: rect.y,
            width: rect.width,
            height: rect.height,
        },
        annotations,
        axis,
    )
}

/// R1 长截图模式:与区域截取共用原生选区壳;壳确认后进入滚动会话。
#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
async fn capture_long_capture(app: &CaptureHost, generation: u64) -> Result<(), CaptureError> {
    capture_region_native(app, generation, NativeWorkspaceMode::Region).await
}

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
async fn capture_long_capture(_app: &CaptureHost, _generation: u64) -> Result<(), CaptureError> {
    Err(CaptureError::unavailable(
        "error.capture.scroll_unsupported",
    ))
}

/// R3:原生选区壳确认(「录屏」动作或 Enter/「标注」)→ 会话层启动录制。
#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
fn start_recording_from_shell(
    app: &CaptureHost,
    rect: super::geometry::PhysicalRect,
    annotations: Vec<Annotation>,
    generation: u64,
) -> Result<(), CaptureError> {
    start_recording_from_selection(
        app,
        RegionSelection {
            x: rect.x,
            y: rect.y,
            width: rect.width,
            height: rect.height,
        },
        annotations,
        Some(generation),
    )
}

/// R3:录屏入口的选区确认 → 启动录制会话。开关关闭、已有录制或启动失败时
/// 不产生录制行为,并按取消收尾(恢复产品表面并释放选区槽位)。
fn start_recording_from_selection(
    app: &CaptureHost,
    selection: RegionSelection,
    annotations: Vec<Annotation>,
    expected: Option<u64>,
) -> Result<(), CaptureError> {
    let recording_settings = super::recording_settings();
    if !recording_settings.enabled {
        return cancel_recording_entry(app, expected);
    }
    if recording_active(app) {
        ui::show_toast_key(app, "toast.recording_busy");
        return cancel_recording_entry(app, expected);
    }
    let monitor = with_session(app, |session| {
        session.as_ref().and_then(|current| current.monitor.clone())
    });
    let Some(monitor) = monitor else {
        return cancel_recording_entry(app, expected);
    };
    let config = crate::record::config_from_settings(app, recording_settings.format);
    let display = crate::record::RecordRegion::new(
        selection.x,
        selection.y,
        selection.width,
        selection.height,
    );
    // 壳关闭前(Web 覆盖层则是收起前)按格式校验。放不下就说明原因并留在选区,
    // 不走取消把壳关掉。返回的捕获矩形只用于校验；native 会话会按同一套
    // native chrome 布局重新规划，HUD 仍按用户确认矩形摆放。
    if let Err(message) = prepare_recording_region(&selection, config.format, &monitor) {
        ui::show_toast_with_tone(app, &message, ui::ToastTone::Danger);
        return Err(CaptureError::api("error.record.region"));
    }
    // 壳上已确认的标注跟着选区平移到录制区域坐标系,开始后首次抓帧即合并进画面;
    // 录制中的实时标注由 HUD 经 `with_recording` 同步。
    let translated =
        crate::annotate::translated_all(&annotations, -(selection.x as f64), -(selection.y as f64));
    // ADR-4 就绪态:确认后不直接开录,session 就绪启动(worker 挂起不产帧),
    // HUD 按确认矩形展示格式/fps/开始/取消;开始或空格才进倒计时。
    let recording = match crate::record::RecordingSession::start_ready_native(
        display,
        config,
        crate::record::MonitorSource::with_cursor(monitor.clone(), config.capture_cursor),
    ) {
        Ok(recording) => recording,
        Err(error) => {
            ui::show_toast_with_tone(app, &error.user_message(), ui::ToastTone::Danger);
            if matches!(error, crate::record::RecordError::Region) {
                return Err(CaptureError::api("error.record.region"));
            }
            return cancel_recording_entry(app, expected);
        }
    };
    recording.set_annotations(translated);
    // HUD 边框与 overlay 按用户确认的原始矩形摆放(不是让出后的捕获矩形):
    // 就绪态显示的是将要录制的区域,不是内部让位后的裁剪。
    let display_region = recording.confirmed_region();
    {
        let runtime = capture_runtime();
        *lock(&runtime.recording) = Some(recording);
    }
    // 选区会话正常结束(不是取消):隐藏会话窗、恢复产品表面并释放槽位,
    // 录制会话进入就绪态由 HUD 接管;不广播 capture-cancelled。
    release_capture_for_recording(app, expected);
    host::open_recording_hud(display_region, monitor);
    refresh_tray_menu(app);
    Ok(())
}

/// 格式校验与 `RecordingSession::start_ready_native` 共用 `native_chrome::plan` 与 `for_format`。
/// 失败返回说明,调用方留在选区,不取消会话。
fn prepare_recording_region(
    selection: &RegionSelection,
    format: crate::record::RecordFormat,
    monitor: &super::geometry::MonitorGeom,
) -> Result<crate::record::RecordRegion, String> {
    let region = crate::record::RecordRegion::new(
        selection.x,
        selection.y,
        selection.width,
        selection.height,
    );
    let planned = crate::record::native_chrome::plan(region, monitor)
        .ok_or_else(|| crate::i18n::t("error.record.region"))?;
    planned
        .capture
        .for_format(format)
        .map_err(|error| error.user_message())
}

/// 不进入录制时的收尾(开关关闭/已有录制/启动失败):按取消语义释放选区
/// 会话并恢复产品表面。格式放不下不走这里。
fn cancel_recording_entry(app: &CaptureHost, expected: Option<u64>) -> Result<(), CaptureError> {
    if let Some((generation, restore)) = accept_cancel(app, expected) {
        finish_cancel(app, generation, restore, false);
    }
    Ok(())
}

/// 录制已启动:选区会话正常结束,隐藏会话窗并恢复此前隐藏的产品表面,
/// 释放槽位等待后续截图。代际不符(旧壳)时不触碰新会话。
fn release_capture_for_recording(app: &CaptureHost, expected: Option<u64>) {
    let restore = with_session(app, |session| {
        session
            .as_ref()
            .filter(|current| !generation_mismatch(current, expected))
            .map(|current| current.hide.restore_on_cancel())
            .unwrap_or_default()
    });
    for label in ui::session_window_labels() {
        ui::hide_window(app, label);
    }
    for surface in restore {
        ui::show_window(app, &surface.label);
    }
    host::restore_pins();
    with_session_mut(app, |session| {
        if session
            .as_ref()
            .is_some_and(|current| !generation_mismatch(current, expected))
        {
            *session = None;
        }
    });
}

/// R3:是否存在活动录制会话(托盘在「录屏」与「停止录屏并保存」之间切换)。
pub fn recording_active(host: &impl HostArg) -> bool {
    recording_active_core(&host.capture_host())
}

fn recording_active_core(app: &CaptureHost) -> bool {
    with_recording_core(app, |_| ()).is_some()
}

/// 只读:截图或长截图会话是否仍占着运行时槽位。不改会话、录屏或贴图。
pub(crate) fn capture_session_present(host: &impl HostArg) -> bool {
    let _ = host.capture_host();
    capture_runtime().has_capture_session()
}

impl CaptureRuntime {
    pub(crate) fn has_capture_session(&self) -> bool {
        lock(&self.inner).is_some()
    }
}

/// R3:取出活动录制会话(停止/保存路径消费);同一时间最多一个。
/// 会话一离开运行时即复位 HUD 绘制交互,避免标注层继续挡鼠标。
pub fn take_recording_session(host: &impl HostArg) -> Option<crate::record::RecordingSession> {
    take_recording_session_core(&host.capture_host())
}

fn take_recording_session_core(_app: &CaptureHost) -> Option<crate::record::RecordingSession> {
    let runtime = capture_runtime();
    let taken = lock(&runtime.recording).take();
    if taken.is_some() {
        host::reset_recording_hud();
    }
    taken
}

/// R3 recording-hud:把 HUD 在无活动会话时新启动的录制装入运行时。
/// 已有会话时不覆盖,返回 false(新会话由调用方丢弃,其 Drop 会停止线程)。
pub fn install_recording(host: &impl HostArg, recording: crate::record::RecordingSession) -> bool {
    install_recording_core(&host.capture_host(), recording)
}

fn install_recording_core(_app: &CaptureHost, recording: crate::record::RecordingSession) -> bool {
    let runtime = capture_runtime();
    let mut slot = lock(&runtime.recording);
    if slot.is_some() {
        return false;
    }
    *slot = Some(recording);
    true
}

/// R3:录制会话的 HUD 面(后续 recording-hud 消费):状态查询、暂停/继续与
/// 实时标注同步都经这里拿到会话引用;入口任务先定义,避免跨 scope 修改本文件。
pub fn with_recording<R>(
    host: &impl HostArg,
    f: impl FnOnce(&crate::record::RecordingSession) -> R,
) -> Option<R> {
    with_recording_core(&host.capture_host(), f)
}

fn with_recording_core<R>(
    _app: &CaptureHost,
    f: impl FnOnce(&crate::record::RecordingSession) -> R,
) -> Option<R> {
    let runtime = capture_runtime();
    let guard = lock(&runtime.recording);
    guard.as_ref().map(f)
}

/// 录制开始/结束后托盘入口需要切换(菜单 API 需在主线程执行)。
pub fn refresh_tray_menu(host: &impl HostArg) {
    let _ = host.capture_host();
    host::refresh_tray();
}

#[cfg(any(windows, target_os = "macos"))]
async fn capture_region(app: &CaptureHost, generation: u64) -> Result<(), CaptureError> {
    capture_region_native(app, generation, native_region_mode(app)).await
}

/// 录屏模式复用区域框选,但请求类型保持 Recording,壳按录制入口校验格式。
#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
fn native_region_mode(app: &CaptureHost) -> NativeWorkspaceMode {
    let recording = with_session(app, |session| {
        session
            .as_ref()
            .is_some_and(|current| current.mode == CaptureMode::Recording)
    });
    if recording {
        NativeWorkspaceMode::Recording
    } else {
        NativeWorkspaceMode::Region
    }
}

/// Linux portal 只能做一次性抓取：区域走交互截图；录屏与其它误入模式必须
/// 返回可读错误，不能退化成一张静止预览。全屏有独立的非交互路径。
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
#[derive(Debug, Clone, PartialEq, Eq)]
enum PortalCapturePlan {
    InteractiveRegion,
    Unsupported(&'static str),
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn plan_portal_region(mode: Option<CaptureMode>) -> PortalCapturePlan {
    match mode {
        Some(CaptureMode::Region) => PortalCapturePlan::InteractiveRegion,
        Some(CaptureMode::Recording) => {
            PortalCapturePlan::Unsupported("error.capture.no_interface")
        }
        Some(_) | None => PortalCapturePlan::Unsupported("error.capture.platform_no_interface"),
    }
}

/// portal 全屏的目标落法。Pointer 在 Wayland/portal 下没有可信来源：平台
/// 探测不到指针屏，而 `monitors[0]` 只是枚举顺序（多屏下默认全屏热键会抓错
/// 屏并显示成功），因此必须报可读错误，不得回退到第一块屏。
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
#[derive(Debug, Clone, PartialEq, Eq)]
enum PortalFullscreenGrab {
    PointerUnavailable,
    Monitor(String),
    All,
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn plan_portal_fullscreen_grab(target: FullscreenTarget) -> PortalFullscreenGrab {
    match target {
        FullscreenTarget::Pointer => PortalFullscreenGrab::PointerUnavailable,
        FullscreenTarget::Monitor(key) => PortalFullscreenGrab::Monitor(key),
        FullscreenTarget::All => PortalFullscreenGrab::All,
    }
}

/// Pointer 在 portal 会话不可用的可读错误（与平台 `pointer_monitor` 同键）。
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn portal_pointer_unavailable() -> CaptureError {
    CaptureError::unavailable("error.linux.wayland_pointer")
}

/// Linux 区域路径按会话类型分派:判定复用 `platform::linux_capture_backend`
/// (WAYLAND_DISPLAY 非空 → portal/Wayland),并额外要求 `$DISPLAY` 可用
/// (含 XWayland);其余情况与既有行为一致走 Web 覆盖层(portal 抓屏不变)。
#[cfg(target_os = "linux")]
async fn capture_region(app: &CaptureHost, generation: u64) -> Result<(), CaptureError> {
    match super::native_overlay::linux_workspace_shell() {
        super::native_overlay::LinuxWorkspaceShell::X11
        | super::native_overlay::LinuxWorkspaceShell::LayerShell => {
            capture_region_native(app, generation, native_region_mode(app)).await
        }
        super::native_overlay::LinuxWorkspaceShell::Portal => {
            match plan_portal_region(current_capture_mode_core(app)) {
                PortalCapturePlan::InteractiveRegion => {
                    capture_portal_region(app, generation).await
                }
                PortalCapturePlan::Unsupported(key) => Err(CaptureError::unavailable(key)),
            }
        }
    }
}

/// portal 区域/全屏抓取结束后可写入的「上次区域」。
///
/// 门户响应既没有桌面原点，也没有显示器身份：交互区选的帧坐标从 (0,0) 起，
/// 全屏帧也不保证是哪个屏。任何由 portal 帧伪造的几何都会让下次「上次区域」
/// 裁到错误位置（例如多屏下静默裁左上角），这与原生壳只记录用户确认区域
/// （全屏不记录）的行为也不一致。因此 portal 路径统一不写 last_region；
/// 两条 portal 抓取路径都必须经本函数决定，不得直接调用
/// `host::remember_last_region`。
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PortalCaptureKind {
    InteractiveRegion,
    Fullscreen,
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn portal_last_region(
    _kind: PortalCaptureKind,
    _monitor: &MonitorGeom,
) -> Option<crate::settings::LastRegion> {
    None
}

/// GNOME 等无 layer-shell 的 Wayland 会话:portal 交互截图拿到帧后直接进入
/// Cropmark 预览,不再打开 WebView 覆盖层。门户不提供桌面原点,结果不写
/// 「上次区域」(见 `portal_last_region`)。
#[cfg(target_os = "linux")]
async fn capture_portal_region(app: &CaptureHost, generation: u64) -> Result<(), CaptureError> {
    let handle = app.clone();
    host::spawn_blocking(move || {
        let frame = super::native_overlay::portal_interactive_screenshot()?;
        if !session_matches_generation(&handle, generation) {
            return Ok(());
        }
        let monitor = MonitorGeom::from_physical("portal", 0, 0, frame.width, frame.height, 1.0);
        with_session_mut(&handle, |session| {
            if let Some(current) = session.as_mut() {
                current.freeze = Some(frame.clone());
                current.monitor = Some(monitor.clone());
            }
        });
        if let Some(region) = portal_last_region(PortalCaptureKind::InteractiveRegion, &monitor) {
            host::remember_last_region(region);
        }
        open_workspace_preview(&handle, frame, Vec::new(), Some(generation))
    })
    .await
    .map_err(|_| CaptureError::api("error.capture.thread_failed"))??;
    Ok(())
}

/// portal 全屏使用非交互抓取:指定屏裁切或整桌面拼接后直接进入预览,保留
/// Monitor/All 目标。Pointer 没有可信的指针屏来源,返回可读错误而不是抓
/// `monitors[0]`(见 `plan_portal_fullscreen_grab`),也不写「上次区域」。
#[cfg(target_os = "linux")]
async fn capture_portal_fullscreen(
    app: &CaptureHost,
    generation: u64,
    target: FullscreenTarget,
) -> Result<(), CaptureError> {
    let handle = app.clone();
    host::spawn_blocking(move || {
        let (frame, monitor) = match plan_portal_fullscreen_grab(target) {
            PortalFullscreenGrab::PointerUnavailable => return Err(portal_pointer_unavailable()),
            PortalFullscreenGrab::Monitor(key) => capture_keyed_monitor(&handle, &key)?,
            PortalFullscreenGrab::All => capture_all_monitors(&handle)?,
        };
        if !session_matches_generation(&handle, generation) {
            return Ok(());
        }
        if let Some(region) = portal_last_region(PortalCaptureKind::Fullscreen, &monitor) {
            host::remember_last_region(region);
        }
        deliver_fixed_frame(&handle, frame, Vec::new(), Some(monitor), Some(generation))
    })
    .await
    .map_err(|_| CaptureError::api("error.capture.thread_failed"))??;
    Ok(())
}

/// 原生选区壳能力:Windows/macOS 恒有;Linux X11/layer-shell 有,portal 回退
/// 没有自绘选区能力但仍能进入预览。
fn linux_uses_native_selection() -> bool {
    #[cfg(target_os = "linux")]
    {
        !matches!(
            super::native_overlay::linux_workspace_shell(),
            super::native_overlay::LinuxWorkspaceShell::Portal
        )
    }
    #[cfg(not(target_os = "linux"))]
    {
        false
    }
}

/// 区域截取是否有原生选区壳(操作条/放大镜/取色/微调):Windows/macOS 恒有,
/// Linux 仅 X11 会话有;其余平台只有 Web 覆盖层。
fn region_native_shell() -> bool {
    #[cfg(any(windows, target_os = "macos"))]
    {
        true
    }
    #[cfg(target_os = "linux")]
    {
        linux_uses_native_selection()
    }
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    {
        false
    }
}

/// R13:Web 覆盖层区域路径是否缺少原生能力,需要向用户说明不可用能力与
/// 替代方式。区域模式且无原生壳(即 Wayland/Linux 网页路径)时为 true;
/// 窗口模式的 Web 覆盖层不提供原生壳能力也不展示该说明,避免误导。
fn overlay_reduced_capabilities(mode: CaptureMode, native_shell: bool) -> bool {
    mode == CaptureMode::Region && !native_shell
}

/// 仅窗口级能力提示的词条。不新增文案或设置项。
const SNAP_WINDOW_ONLY_NOTICE_KEY: &str = "error.capture.snap_control_unavailable";

/// WindowOnly 提示每进程只展示一次。只在用户能看见的那一次置位:
/// 全屏工作区打开成功,或壳后 toast 真正显示时。被盖住的显示不占名额。
static SNAP_WINDOW_ONLY_NOTICE_SHOWN: AtomicBool = AtomicBool::new(false);

/// 原生区域选区的检测能力说明,不含「已经提示过」的状态。
/// - `Full`:不提示。
/// - `WindowOnly`:`after_shell`,文案在显示时固定复用控件级不可用词条。
/// - `Unavailable`:`immediate`,沿用现有自由框选提示(每次都给)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SnapNoticePlan {
    immediate: Option<&'static str>,
    after_shell: bool,
}

impl SnapNoticePlan {
    fn none() -> Self {
        Self {
            immediate: None,
            after_shell: false,
        }
    }
}

fn plan_snap_notice(capability: super::snap::SnapCapability) -> SnapNoticePlan {
    match capability {
        super::snap::SnapCapability::Full => SnapNoticePlan::none(),
        super::snap::SnapCapability::WindowOnly { .. } => SnapNoticePlan {
            immediate: None,
            after_shell: true,
        },
        super::snap::SnapCapability::Unavailable { reason_key } => SnapNoticePlan {
            immediate: Some(reason_key),
            after_shell: false,
        },
    }
}

/// 壳已关闭且后续界面已打开后调用。第一次返回词条并占名额,之后返回 None。
fn claim_window_only_notice(window_only_shown: &AtomicBool) -> Option<&'static str> {
    if window_only_shown.swap(true, Ordering::SeqCst) {
        None
    } else {
        Some(SNAP_WINDOW_ONLY_NOTICE_KEY)
    }
}

/// 原生区域选区进入全屏工作区时,是否把 WindowOnly 说明放进覆盖层。
/// 只查看名额,不占用;打开失败时调用方不得 claim。
fn window_only_workspace_notice(
    mode: CaptureMode,
    native_shell: bool,
    capability: super::snap::SnapCapability,
    window_only_shown: &AtomicBool,
) -> Option<&'static str> {
    if mode != CaptureMode::Region || !native_shell {
        return None;
    }
    if !matches!(capability, super::snap::SnapCapability::WindowOnly { .. }) {
        return None;
    }
    if window_only_shown.load(Ordering::SeqCst) {
        return None;
    }
    Some(SNAP_WINDOW_ONLY_NOTICE_KEY)
}

/// 结果 toast 结束之后,壳或全屏覆盖层还在时不该再弹会被盖住的说明。
fn window_only_toast_visible(shell_active: bool, overlay_visible: bool) -> bool {
    !shell_active && !overlay_visible
}

/// 等结果 toast 自己隐掉再显示 WindowOnly 说明,避免两条共用同一个 toast 窗时互相替换。
#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
fn present_window_only_notice_after_result(app: CaptureHost) {
    host::spawn(async move {
        let _ = host::spawn_blocking(|| {
            std::thread::sleep(ui::TOAST_DURATION);
        })
        .await;
        if !window_only_toast_visible(native_shell_active(), ui::is_visible(&app, ui::OVERLAY)) {
            return;
        }
        if let Some(key) = claim_window_only_notice(&SNAP_WINDOW_ONLY_NOTICE_SHOWN) {
            ui::show_toast_key(&app, key);
        }
    });
}

fn clear_workspace_snap_notice(app: &CaptureHost, expected: Option<u64>) {
    with_session_mut(app, |session| {
        let Some(current) = session.as_mut() else {
            return;
        };
        if generation_mismatch(current, expected) {
            return;
        }
        if let Some(overlay) = current.overlay.as_mut() {
            overlay.snap_notice_key = None;
        }
    });
}

/// R3/R9:选区壳能力集。
/// - 长截图模式:只保留「开始长截图」确认路径(壳动作同现状);
/// - 录屏模式:只保留「录屏」确认路径,避免选区内标注的屏幕坐标与录制区域
///   错位(与长截图同构);
/// - 普通区域模式:长截图和录屏都由设置开关门控,默认关闭。
pub(crate) fn region_tools_from_settings(
    tools: crate::settings::RegionTools,
) -> super::selection::ToolToggles {
    super::selection::ToolToggles {
        arrow: tools.arrow,
        rect: tools.rect,
        ellipse: tools.ellipse,
        highlighter: tools.highlighter,
        mosaic: tools.mosaic,
        text: tools.text,
        number: tools.number,
        spotlight: tools.spotlight,
        magnifier: tools.magnifier,
        bubble: tools.bubble,
        sticker: tools.sticker,
        erase: tools.erase,
    }
}

fn recording_selection_flags(
    mode: CaptureMode,
    recording_enabled: bool,
    long_capture_enabled: bool,
) -> super::selection::FeatureFlags {
    match mode {
        CaptureMode::LongCapture => super::selection::FeatureFlags {
            long_capture: true,
            inline_annotation: false,
            ocr_entry: false,
            pin_entry: false,
            toolbar_copy: false,
            toolbar_save: false,
            toolbar_quick_save: false,
            toolbar_pin: false,
            ..super::selection::FeatureFlags::default()
        },
        CaptureMode::Recording => super::selection::FeatureFlags {
            recording: true,
            inline_annotation: false,
            ocr_entry: false,
            pin_entry: false,
            toolbar_copy: false,
            toolbar_save: false,
            toolbar_quick_save: false,
            toolbar_pin: false,
            ..super::selection::FeatureFlags::default()
        },
        _ => super::selection::FeatureFlags {
            long_capture: long_capture_enabled,
            recording: recording_enabled,
            ..super::selection::FeatureFlags::default()
        },
    }
}

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
async fn capture_region(app: &CaptureHost, generation: u64) -> Result<(), CaptureError> {
    let monitor = freeze_screen(app, Vec::new(), generation).await?;
    ui::open_overlay(app, &monitor)?;
    Ok(())
}

/// 空/不可用窗口列表的错误词条键(R13:提示必须给出替代路径)。
const EMPTY_WINDOW_LIST_KEY: &str = "error.capture.empty_window_list";

/// Wayland/portal 列窗失败与空列表都走错误说明,不打开空白预览。
fn windows_for_window_mode(
    listed: Result<Vec<ListedWindow>, CaptureError>,
) -> Result<Vec<ListedWindow>, CaptureError> {
    let windows = listed?;
    if windows.is_empty() {
        return Err(CaptureError::unavailable(EMPTY_WINDOW_LIST_KEY));
    }
    Ok(windows)
}

/// macOS 窗口模式单次 `SCShareableContent` 合并抓取冻结帧与全显示器窗口列表（R6）。
#[cfg(target_os = "macos")]
fn grab_pointer_screen_and_windows(
    app: &CaptureHost,
) -> Result<(Frame, MonitorGeom, Vec<ListedWindow>), CaptureError> {
    require_capture_ready(app)?;
    if crate::ui::delay::take_cancel() {
        return Err(CaptureError::cancelled());
    }
    announce_screen_permission_wait(app);
    if capture_timing_enabled() {
        eprintln!("Cropmark capture: combined window grab start");
    }
    let started = Instant::now();
    let self_pid = platform::self_pid();
    let cursor = cursor_mode(app);
    let (frame, monitor, outcome, listed) =
        platform::capture_pointer_screen_and_windows(self_pid, cursor)?;
    note_cursor(app, outcome);
    let windows = windows_for_window_mode(Ok(super::windows_list::selectable_windows(
        &listed, self_pid,
    )))?;
    if capture_timing_enabled() {
        eprintln!(
            "Cropmark capture: combined window grab done {}x{} windows={} elapsed={:?}",
            frame.width,
            frame.height,
            windows.len(),
            started.elapsed()
        );
    }
    Ok((frame, monitor, windows))
}

async fn capture_window_mode(app: &CaptureHost, generation: u64) -> Result<(), CaptureError> {
    #[cfg(target_os = "macos")]
    {
        let handle = *app;
        let (frame, monitor, windows) =
            host::spawn_blocking(move || grab_pointer_screen_and_windows(&handle))
                .await
                .map_err(|_| CaptureError::api("error.capture.thread_failed"))??;
        capture_region_native_with(
            app,
            generation,
            NativeWorkspaceMode::Window(windows),
            Some((frame, monitor)),
        )
        .await
    }
    #[cfg(all(any(windows, target_os = "linux"), not(target_os = "macos")))]
    {
        let windows = host::spawn_blocking(move || {
            platform::list_windows(platform::self_pid()).map(|windows| {
                super::windows_list::selectable_windows(&windows, platform::self_pid())
            })
        })
        .await
        .map_err(|_| CaptureError::api("error.capture.window_list"))?;
        let windows = windows_for_window_mode(windows)?;
        capture_region_native(app, generation, NativeWorkspaceMode::Window(windows)).await
    }
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    {
        let windows = host::spawn_blocking(move || {
            platform::list_windows(platform::self_pid()).map(|windows| {
                super::windows_list::selectable_windows(&windows, platform::self_pid())
            })
        })
        .await
        .map_err(|_| CaptureError::api("error.capture.window_list"))?;
        let windows = windows_for_window_mode(windows)?;
        let monitor = freeze_screen(app, windows, generation).await?;
        ui::open_overlay(app, &monitor)?;
        Ok(())
    }
}

fn fullscreen_target_for_session(
    session: Option<&ActiveSession>,
    generation: u64,
) -> Result<FullscreenTarget, CaptureError> {
    session
        .filter(|current| {
            current.mode == CaptureMode::Fullscreen
                && current.generation == generation
                && !current.cancelled
        })
        .map(|current| current.fullscreen_target.clone())
        .ok_or_else(CaptureError::cancelled)
}

// 全屏已经确定了取景范围。直接交给预览，避免再用一张铺满桌面的冻结帧等待确认。
async fn capture_fullscreen(app: &CaptureHost, generation: u64) -> Result<(), CaptureError> {
    let requested = with_session(app, |session| {
        fullscreen_target_for_session(session.as_ref(), generation)
    })?;
    let target = effective_fullscreen_target(super::capture_settings().multi_monitor, requested);
    #[cfg(target_os = "linux")]
    if matches!(
        super::native_overlay::linux_workspace_shell(),
        super::native_overlay::LinuxWorkspaceShell::Portal
    ) {
        return capture_portal_fullscreen(app, generation, target).await;
    }

    let handle = app.clone();
    host::spawn_blocking(move || {
        if crate::ui::delay::take_cancel() || !session_matches_generation(&handle, generation) {
            return Err(CaptureError::cancelled());
        }
        let (frame, monitor) = match target {
            FullscreenTarget::Pointer => grab_pointer_screen(&handle)?,
            FullscreenTarget::Monitor(key) => capture_keyed_monitor(&handle, &key)?,
            FullscreenTarget::All => capture_all_monitors(&handle)?,
        };
        open_workspace_preview_on(&handle, frame, Vec::new(), Some(monitor), Some(generation))
    })
    .await
    .map_err(|_| CaptureError::api("error.capture.thread_failed"))?
}

async fn freeze_screen(
    app: &CaptureHost,
    windows: Vec<ListedWindow>,
    generation: u64,
) -> Result<MonitorGeom, CaptureError> {
    let handle = app.clone();
    host::spawn_blocking(move || {
        let (frame, monitor) = grab_pointer_screen(&handle)?;
        store_freeze(&handle, frame, monitor.clone(), windows, generation)?;
        Ok(monitor)
    })
    .await
    .map_err(|_| CaptureError::api("error.capture.thread_failed"))?
}

fn grab_pointer_screen(app: &CaptureHost) -> Result<(Frame, MonitorGeom), CaptureError> {
    require_capture_ready(app)?;
    // 延时窗取消与抓屏之间可能只差一帧:在真正取像素前再消费一次。
    if crate::ui::delay::take_cancel() {
        return Err(CaptureError::cancelled());
    }
    announce_screen_permission_wait(app);
    if capture_timing_enabled() {
        eprintln!("Cropmark capture: grab start");
    }
    let started = Instant::now();
    let monitor = match host_pointer_monitor(app) {
        Some(monitor) => monitor,
        None => platform::pointer_monitor()?,
    };
    let cursor = cursor_mode(app);
    let (frame, outcome) = platform::capture_monitor_with_cursor(&monitor, cursor)?;
    note_cursor(app, outcome);
    if capture_timing_enabled() {
        eprintln!(
            "Cropmark capture: grab done {}x{} scale={} elapsed={:?}",
            frame.width,
            frame.height,
            monitor.scale,
            started.elapsed()
        );
    }
    Ok((frame, monitor))
}

fn cursor_mode(app: &CaptureHost) -> platform::CursorMode {
    if !super::capture_settings().capture_cursor {
        return platform::CursorMode::Off;
    }
    let long = with_session(app, |session| {
        session
            .as_ref()
            .is_some_and(|current| current.mode == CaptureMode::LongCapture)
    });
    if long {
        platform::CursorMode::Off
    } else {
        platform::CursorMode::WhenInside
    }
}

fn note_cursor(app: &CaptureHost, outcome: platform::CursorOutcome) {
    let unavailable = outcome == platform::CursorOutcome::Unavailable;
    with_session_mut(app, |session| {
        if let Some(current) = session.as_mut() {
            current.cursor_unavailable = unavailable;
        }
    });
    if unavailable {
        eprintln!("Cropmark capture: cursor unavailable");
    }
}

fn take_cursor_unavailable(app: &CaptureHost) -> bool {
    with_session_mut(app, |session| {
        session.as_mut().is_some_and(|current| {
            let unavailable = current.cursor_unavailable;
            current.cursor_unavailable = false;
            unavailable
        })
    })
}

fn capture_keyed_monitor(
    app: &CaptureHost,
    key: &str,
) -> Result<(Frame, MonitorGeom), CaptureError> {
    let monitors = host_monitors(app);
    let monitor = monitors
        .iter()
        .find(|monitor| monitor_key(monitor) == key)
        .cloned()
        .ok_or_else(|| CaptureError::unavailable("error.capture.monitor_unavailable"))?;
    let (frame, outcome) = platform::capture_display(&monitor, &monitors, cursor_mode(app))?;
    note_cursor(app, outcome);
    Ok((frame, monitor))
}

fn capture_all_monitors(app: &CaptureHost) -> Result<(Frame, MonitorGeom), CaptureError> {
    let monitors = host_monitors(app);
    if monitors.is_empty() {
        return Err(CaptureError::unavailable(
            "error.capture.monitor_unavailable",
        ));
    }
    #[cfg(target_os = "linux")]
    {
        let wayland = std::env::var("WAYLAND_DISPLAY")
            .ok()
            .filter(|value| !value.is_empty());
        if platform::linux_capture_backend(wayland.as_deref())
            == platform::LinuxCaptureBackend::Portal
        {
            return capture_all_from_portal(app, &monitors);
        }
    }
    capture_all_per_display(app, &monitors)
}

/// 拼接虚拟画布对应的落点几何:工作区覆盖层按它定位与定尺寸。
fn virtual_monitor(canvas: &VirtualCanvas) -> MonitorGeom {
    MonitorGeom::from_physical(
        "virtual",
        canvas.origin_x,
        canvas.origin_y,
        canvas.width,
        canvas.height,
        1.0,
    )
}

fn capture_all_per_display(
    app: &CaptureHost,
    monitors: &[MonitorGeom],
) -> Result<(Frame, MonitorGeom), CaptureError> {
    let canvas = virtual_canvas(monitors).map_err(canvas_error)?;
    let mode = cursor_mode(app);
    let mut frames = Vec::with_capacity(monitors.len());
    let mut outcome = platform::CursorOutcome::NotRequested;
    for monitor in monitors {
        let (frame, next) = platform::capture_display(monitor, monitors, mode)?;
        if frame.width != monitor.physical_width || frame.height != monitor.physical_height {
            return Err(CaptureError::unavailable("error.capture.stitch_failed"));
        }
        outcome = platform::merge_cursor_outcome(outcome, next);
        frames.push((monitor_dest(&canvas, monitor), frame));
    }
    let layers: Vec<(i32, i32, RgbaView<'_>)> = frames
        .iter()
        .map(|((x, y), frame)| {
            (
                *x,
                *y,
                RgbaView {
                    width: frame.width,
                    height: frame.height,
                    rgba: frame.rgba.as_slice(),
                },
            )
        })
        .collect();
    let rgba = stitch_views(&canvas, &layers, STITCH_BACKGROUND)
        .ok_or_else(|| CaptureError::unavailable("error.capture.stitch_failed"))?;
    note_cursor(app, outcome);
    Ok((
        Frame {
            width: canvas.width,
            height: canvas.height,
            rgba,
            scale: 1.0,
        },
        virtual_monitor(&canvas),
    ))
}

#[cfg(target_os = "linux")]
fn capture_all_from_portal(
    app: &CaptureHost,
    monitors: &[MonitorGeom],
) -> Result<(Frame, MonitorGeom), CaptureError> {
    let canvas = virtual_canvas(monitors).map_err(canvas_error)?;
    let desktop = platform::capture_portal_desktop()?;
    let outcome = match cursor_mode(app) {
        platform::CursorMode::Off => platform::CursorOutcome::NotRequested,
        platform::CursorMode::WhenInside => platform::CursorOutcome::Unavailable,
    };
    if desktop.width == canvas.width && desktop.height == canvas.height {
        note_cursor(app, outcome);
        return Ok((
            Frame {
                width: desktop.width,
                height: desktop.height,
                rgba: desktop.rgba,
                scale: 1.0,
            },
            virtual_monitor(&canvas),
        ));
    }
    let mut frames = Vec::with_capacity(monitors.len());
    for monitor in monitors {
        let x = i64::from(monitor.physical_x) - i64::from(canvas.origin_x);
        let y = i64::from(monitor.physical_y) - i64::from(canvas.origin_y);
        if x < 0 || y < 0 {
            return Err(CaptureError::unavailable(
                "error.capture.stitch_unsupported",
            ));
        }
        let cropped = crop_rgba(
            &desktop,
            x as u32,
            y as u32,
            monitor.physical_width,
            monitor.physical_height,
        )
        .map_err(|_| CaptureError::unavailable("error.capture.stitch_unsupported"))?;
        frames.push((monitor_dest(&canvas, monitor), cropped));
    }
    let layers: Vec<(i32, i32, RgbaView<'_>)> = frames
        .iter()
        .map(|((x, y), frame)| {
            (
                *x,
                *y,
                RgbaView {
                    width: frame.width,
                    height: frame.height,
                    rgba: frame.rgba.as_slice(),
                },
            )
        })
        .collect();
    let rgba = stitch_views(&canvas, &layers, STITCH_BACKGROUND)
        .ok_or_else(|| CaptureError::unavailable("error.capture.stitch_unsupported"))?;
    note_cursor(app, outcome);
    Ok((
        Frame {
            width: canvas.width,
            height: canvas.height,
            rgba,
            scale: 1.0,
        },
        virtual_monitor(&canvas),
    ))
}

fn canvas_error(fault: CanvasFault) -> CaptureError {
    match fault {
        CanvasFault::Empty => CaptureError::unavailable("error.capture.monitor_unavailable"),
        CanvasFault::TooLarge => CaptureError::unavailable("error.capture.desktop_too_large"),
    }
}

/// R23:macOS 首次触发且尚未授权时,在系统授权弹窗出现前后给出过渡反馈,
/// 避免"毫无反应";已授权或已请求过不打扰(错误窗/正常流程自会反馈)。
#[cfg(target_os = "macos")]
fn announce_screen_permission_wait(app: &CaptureHost) {
    use super::platform::{screen_permission_state, ScreenPermissionState};
    if screen_permission_state() == ScreenPermissionState::NotRequested {
        if capture_timing_enabled() {
            eprintln!("Cropmark capture: permission not requested; showing waiting toast");
        }
        ui::show_toast_key(app, "toast.screen_permission_waiting");
    }
}

#[cfg(not(target_os = "macos"))]
fn announce_screen_permission_wait(_app: &CaptureHost) {}

fn require_capture_ready(app: &CaptureHost) -> Result<(), CaptureError> {
    with_session(app, |session| {
        let wait = session
            .as_ref()
            .map(|current| &current.hide)
            .ok_or_else(hide_not_presented_error)?;
        grab_allowed(wait)
    })
}

/// 当前所有显示器(物理几何与缩放),供指针命中、"上次区域"钳制与长截图
/// 控制窗放置共用。原生宿主经显示器接口枚举。
pub(crate) fn host_monitors(host: &impl HostArg) -> Vec<MonitorGeom> {
    let _ = host.capture_host();
    host::monitors()
}

fn host_pointer_monitor(_app: &CaptureHost) -> Option<MonitorGeom> {
    host::pointer_monitor()
}

fn store_freeze(
    app: &CaptureHost,
    frame: Frame,
    monitor: MonitorGeom,
    windows: Vec<ListedWindow>,
    generation: u64,
) -> Result<(), CaptureError> {
    with_session_mut(app, |session| {
        let session = session.as_mut().ok_or_else(CaptureError::cancelled)?;
        if session.cancelled || session.generation != generation {
            return Err(CaptureError::cancelled());
        }
        // R10: 废弃的 WebView OverlayPayload（JPEG + Base64 编码）不再在生产
        // 截屏链路中分配与滞留内存，原生选区壳直接消费冻结 RGBA 帧。
        session.freeze = Some(frame);
        session.overlay = None;
        session.monitor = Some(monitor);
        session.windows = windows;
        Ok(())
    })
}

pub fn overlay_frame(app: &CaptureHost) -> Result<OverlayPayload, CaptureError> {
    with_session(app, |session| {
        session
            .as_ref()
            .and_then(|current| current.overlay.clone())
            // 覆盖层预创建/隐藏时无会话属正常路径:用 cancelled 让前端静默返回,
            // 不依赖文案文本(语言切换后仍稳定)。
            .ok_or_else(CaptureError::cancelled)
    })
}

pub fn preview_frame(app: &CaptureHost) -> Result<PreviewPayload, CaptureError> {
    let (frame, metadata) = with_session(app, |session| {
        let current = session.as_ref()?;
        Some((current.freeze.clone()?, current.preview.clone()?))
    })
    .ok_or_else(|| CaptureError::api("error.capture.preview_missing"))?;
    metadata.payload(&frame)
}

/// 原生预览窗口的只读会话快照：冻结帧、随帧携带的标注、复制状态、贴图
/// 回写目标与采集模式。视图初始化、OCR/二维码识别与保存/复制都从这里取
/// 同一代际的数据，避免多次读取之间会话被替换。
#[derive(Debug, Clone)]
pub struct PreviewSnapshot {
    pub frame: Frame,
    pub annotations: Vec<Annotation>,
    pub copy: ui::PreviewCopyState,
    pub writeback: Option<String>,
    pub mode: CaptureMode,
    pub long_capture_enabled: bool,
    pub generation: u64,
}

/// 当前预览帧尺寸；只读宽高，不复制整幅像素（变换前后的坐标映射用）。
pub fn preview_frame_size(host: &impl HostArg) -> Option<(u32, u32)> {
    with_session(&host.capture_host(), |session| {
        session
            .as_ref()
            .and_then(|current| current.freeze.as_ref())
            .map(|frame| (frame.width, frame.height))
    })
}

pub fn preview_snapshot(host: &impl HostArg) -> Result<PreviewSnapshot, CaptureError> {
    preview_snapshot_core(&host.capture_host())
}

fn preview_snapshot_core(app: &CaptureHost) -> Result<PreviewSnapshot, CaptureError> {
    let now = Instant::now();
    let (frame, annotations, copy, writeback, mode, generation) =
        with_session_mut(app, |session| {
            let current = session
                .as_mut()
                .ok_or_else(|| CaptureError::api("error.capture.preview_missing"))?;
            if current.cancelled {
                return Err(CaptureError::cancelled());
            }
            if frame_expired(current, now) {
                current.freeze = None;
                current.frame_deadline = None;
            }
            let frame = current
                .freeze
                .clone()
                .ok_or_else(|| CaptureError::api("error.capture.preview_missing"))?;
            let (annotations, copy) = current
                .preview
                .as_ref()
                .map(|metadata| (metadata.annotations.clone(), metadata.copy))
                .unwrap_or_else(|| (Vec::new(), ui::PreviewCopyState::Disabled));
            Ok((
                frame,
                annotations,
                copy,
                current.writeback.clone(),
                current.mode,
                current.generation,
            ))
        })?;
    Ok(PreviewSnapshot {
        frame,
        annotations,
        copy,
        writeback,
        mode,
        long_capture_enabled: super::capture_settings().long_capture,
        generation,
    })
}

/// 预览载荷头部（宽度/高度/缩放/复制状态/标注长度）之后是标注 JSON 与 PNG。
/// 头部不完整或越界时返回 `None`，由调用方按无标注处理，不伪造内容。
#[cfg(test)]
fn preview_carried(bytes: &[u8]) -> Option<(Vec<Annotation>, ui::PreviewCopyState)> {
    const HEADER: usize = 24;
    if bytes.len() < HEADER {
        return None;
    }
    let mut copy = [0u8; 4];
    copy.copy_from_slice(&bytes[16..20]);
    let copy = match u32::from_le_bytes(copy) {
        1 => ui::PreviewCopyState::Copied,
        2 => ui::PreviewCopyState::Failed,
        _ => ui::PreviewCopyState::Disabled,
    };
    let mut length = [0u8; 4];
    length.copy_from_slice(&bytes[20..24]);
    let length = u32::from_le_bytes(length) as usize;
    let end = HEADER.checked_add(length)?;
    if end > bytes.len() {
        return None;
    }
    let annotations = serde_json::from_slice(&bytes[HEADER..end]).unwrap_or_default();
    Some((annotations, copy))
}

/// 当前预览/静默会话的采集模式,供文件名模板 `{mode}` 使用。
pub fn current_capture_mode(host: &impl HostArg) -> Option<CaptureMode> {
    current_capture_mode_core(&host.capture_host())
}

fn current_capture_mode_core(app: &CaptureHost) -> Option<CaptureMode> {
    with_session(app, |session| session.as_ref().map(|current| current.mode))
}

/// R7:预览帧的前端镜像载荷:当前会话的采集模式 + 长截图功能开关。
/// 前端据此决定是否提供「再来一次」入口(功能关闭或本次不是长截图时隐藏)。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PreviewContext {
    pub mode: CaptureMode,
    pub long_capture_enabled: bool,
}

pub fn preview_context(app: &CaptureHost) -> PreviewContext {
    PreviewContext {
        mode: current_capture_mode(app).unwrap_or(CaptureMode::Region),
        long_capture_enabled: super::capture_settings().long_capture,
    }
}

pub fn current_preview_frame(host: &impl HostArg) -> Result<Frame, CaptureError> {
    current_preview_frame_core(&host.capture_host(), None)
}

/// 按会话代际读取当前预览帧：仅当当前活跃会话代际与 `generation` 一致时返回帧，
/// 防止异步保存/导出任务误读到新截屏替换后的帧。
pub fn current_preview_frame_for_generation(
    host: &impl HostArg,
    generation: u64,
) -> Result<Frame, CaptureError> {
    current_preview_frame_core(&host.capture_host(), Some(generation))
}

fn current_preview_frame_core(
    app: &CaptureHost,
    expected_generation: Option<u64>,
) -> Result<Frame, CaptureError> {
    let now = Instant::now();
    with_session_mut(app, |session| {
        preview_frame_from_slot(session, expected_generation, now)
    })
}

fn preview_frame_from_slot(
    session: &mut Option<ActiveSession>,
    expected_generation: Option<u64>,
    now: Instant,
) -> Result<Frame, CaptureError> {
    let Some(current) = session.as_mut() else {
        return Err(CaptureError::api("error.capture.preview_missing"));
    };
    if expected_generation.is_some_and(|expected| current.generation != expected) {
        return Err(CaptureError::api("error.capture.preview_missing"));
    }
    // A quiet-finish frame past its TTL is treated as gone, even before
    // the cleanup task runs.
    if frame_expired(current, now) {
        current.freeze = None;
        current.frame_deadline = None;
    }
    current
        .freeze
        .clone()
        .ok_or_else(|| CaptureError::api("error.capture.preview_missing"))
}

pub fn mark_preview_file_written(host: &impl HostArg) {
    mark_preview_file_written_core(&host.capture_host(), None);
}

/// 仅当当前活跃预览会话仍为指定代际时标记 `file_written`，
/// 避免旧异步保存任务误改新会话状态。
pub fn mark_preview_file_written_for_generation(host: &impl HostArg, generation: u64) -> bool {
    mark_preview_file_written_core(&host.capture_host(), Some(generation))
}

fn mark_preview_file_written_core(app: &CaptureHost, expected_generation: Option<u64>) -> bool {
    with_session_mut(app, |session| {
        mark_file_written_in_slot(session, expected_generation)
    })
}

fn mark_file_written_in_slot(
    session: &mut Option<ActiveSession>,
    expected_generation: Option<u64>,
) -> bool {
    let Some(current) = session.as_mut() else {
        return false;
    };
    if expected_generation.is_some_and(|expected| current.generation != expected) {
        return false;
    }
    current.file_written = true;
    true
}

/// 贴图再标注(R9):把外部帧装入预览会话并记录回写目标 label,复用全部
/// 预览命令(取帧/复制/保存/OCR)。会话被关闭或新截取覆盖时回写目标随之
/// 失效,取消不改动贴图源;进行中的截取会话不允许被覆盖。
pub fn adopt_external_frame(
    app: &CaptureHost,
    frame: Frame,
    writeback: String,
) -> Result<(), CaptureError> {
    adopt_frame(
        app,
        frame,
        Some(writeback),
        false,
        false,
        "error.capture.pin_busy",
    )
}

/// 贴图直接离线 OCR(R4):保留原贴图（无 writeback），直接打开预览并自动触发离线取字。
pub fn adopt_pin_ocr_frame(app: &CaptureHost, frame: Frame) -> Result<(), CaptureError> {
    adopt_frame(app, frame, None, true, false, "error.capture.pin_busy")
}

/// 历史再编辑:把该条图像装入预览会话,不记录贴图回写,预览仍可复制、保存和贴图。
/// 进行中的截取会话不允许被覆盖。
pub fn adopt_history_frame(host: &impl HostArg, frame: Frame) -> Result<(), CaptureError> {
    adopt_history_frame_with(host, frame, false, false)
}

/// 历史直达再编辑/OCR/QR（R7）：装载原图帧并按需预设 `pending_ocr` 或 `pending_qr`。
pub fn adopt_history_frame_with(
    host: &impl HostArg,
    frame: Frame,
    pending_ocr: bool,
    pending_qr: bool,
) -> Result<(), CaptureError> {
    adopt_frame(
        &host.capture_host(),
        frame,
        None,
        pending_ocr,
        pending_qr,
        "error.history.reedit_busy",
    )
}

fn adopt_frame(
    app: &CaptureHost,
    frame: Frame,
    writeback: Option<String>,
    pending_ocr: bool,
    pending_qr: bool,
    busy_key: &str,
) -> Result<(), CaptureError> {
    let busy = with_session(app, |session| {
        session.as_ref().is_some_and(|current| current.busy)
    });
    if busy {
        return Err(CaptureError::api(busy_key));
    }
    validate_frame(&frame)?;
    let preview = PreviewMetadata::clean();
    with_session_mut(app, |session| {
        let mut current = ActiveSession::new(CaptureMode::Region, 0, Instant::now());
        current.busy = false;
        current.preview_opened = true;
        current.freeze = Some(frame.clone());
        current.preview = Some(preview);
        current.writeback = writeback;
        current.pending_ocr = pending_ocr;
        current.pending_qr = pending_qr;
        *session = Some(current);
    });
    Ok(())
}

/// 当前预览会话的贴图回写目标;非再标注模式返回 None。
pub fn writeback_target(host: &impl HostArg) -> Option<String> {
    writeback_target_core(&host.capture_host())
}

fn writeback_target_core(app: &CaptureHost) -> Option<String> {
    with_session(app, |session| {
        session
            .as_ref()
            .and_then(|current| current.writeback.clone())
    })
}

/// MP4 在确认前把宽高向下收成偶数;其它格式保持调用方看到的矩形。
fn snap_recording_selection(
    selection: RegionSelection,
    format: crate::record::RecordFormat,
) -> RegionSelection {
    if format != crate::record::RecordFormat::Mp4 {
        return selection;
    }
    let width = selection.width & !1;
    let height = selection.height & !1;
    if width < 2 || height < 2 {
        return selection;
    }
    RegionSelection {
        width,
        height,
        ..selection
    }
}

/// 命令层区域确认:裁剪后把已定画面送进网页浮层,不打开预览、不写剪贴板。
/// R3:录屏模式下同一确认路径转为启动录制会话(Web 覆盖层路径)。
pub fn confirm_region(
    app: &CaptureHost,
    selection: RegionSelection,
    annotations: Vec<Annotation>,
) -> Result<(), CaptureError> {
    let (recording, direct_ocr) = with_session(app, |session| {
        session.as_ref().map_or((false, false), |current| {
            (current.mode == CaptureMode::Recording, current.direct_ocr)
        })
    });
    if recording {
        let format = super::recording_settings().format;
        let selection = snap_recording_selection(selection, format);
        let delay_ms = super::capture_settings().delay_ms();
        if delay_ms > 0 {
            // Web 覆盖层要等这个命令返回才收起,倒计时期间选区矩形还在。
            let steps = (delay_ms / 100).max(1);
            for _ in 0..steps {
                if is_cancelled(app) {
                    return Err(CaptureError::cancelled());
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
        }
        return start_recording_from_selection(app, selection, annotations, None);
    }
    if direct_ocr {
        with_session_mut(app, |session| {
            if let Some(current) = session.as_mut() {
                current.pending_ocr = true;
            }
        });
    }
    finish_selection(app, selection, annotations, None)
}

/// 原生壳提交选区:不在壳上结束截图或打开预览,画面交给网页浮层工作区。
/// `pending_ocr` / `pending_qr` 让浮层打开后自动进入取字/二维码识别;
/// 提交失败时回滚这些标记。
fn commit_shell_region(
    app: &CaptureHost,
    selection: RegionSelection,
    annotations: Vec<Annotation>,
    pending_ocr: bool,
    pending_qr: bool,
    generation: u64,
) -> Result<(), CaptureError> {
    if pending_ocr || pending_qr {
        with_session_mut(app, |session| {
            if let Some(current) = session.as_mut() {
                current.pending_ocr = pending_ocr;
                current.pending_qr = pending_qr;
            }
        });
    }
    let result = finish_selection(app, selection, annotations, Some(generation));
    if result.is_err() && (pending_ocr || pending_qr) {
        with_session_mut(app, |session| {
            if let Some(current) = session.as_mut() {
                current.pending_ocr = false;
                current.pending_qr = false;
            }
        });
    }
    result
}

/// 预览加载后消费一次「打开即取字」标记。
pub fn take_pending_preview_ocr(app: &CaptureHost) -> bool {
    with_session_mut(app, |session| {
        session.as_mut().is_some_and(|current| {
            let pending = current.pending_ocr;
            current.pending_ocr = false;
            pending
        })
    })
}

/// 预览加载后消费一次「打开即识别二维码」标记。
pub fn take_pending_preview_qr(app: &CaptureHost) -> bool {
    with_session_mut(app, |session| {
        session.as_mut().is_some_and(|current| {
            let pending = current.pending_qr;
            current.pending_qr = false;
            pending
        })
    })
}

fn finish_selection(
    app: &CaptureHost,
    selection: RegionSelection,
    annotations: Vec<Annotation>,
    expected: Option<u64>,
) -> Result<(), CaptureError> {
    let (frame, annotations) = with_session(app, |session| {
        let session = session.as_ref().ok_or_else(CaptureError::cancelled)?;
        if session.cancelled || generation_mismatch(session, expected) {
            return Err(CaptureError::cancelled());
        }
        let freeze = session
            .freeze
            .as_ref()
            .ok_or_else(|| CaptureError::invalid_buffer("error.capture.buffer_uninitialized"))?;
        crop_selection_with_annotations(freeze, &selection, &annotations)
    })?;
    remember_selection_region(app, &selection);
    deliver_fixed_frame(app, frame, annotations, None, expected)
}

/// 选区裁剪 + 即时标注整屏坐标 → 裁剪坐标系(R21)。
/// 静默完成在 `finish_with_ttl` 内把图元合并进像素;预览完成把图元列表
/// 随干净帧下发,供预览编辑器继续编辑/撤销。
fn crop_selection_with_annotations(
    freeze: &Frame,
    selection: &RegionSelection,
    annotations: &[Annotation],
) -> Result<(Frame, Vec<Annotation>), CaptureError> {
    let frame = crop_rgba(
        freeze,
        selection.x,
        selection.y,
        selection.width,
        selection.height,
    )?;
    let translated =
        crate::annotate::translated_all(annotations, -(selection.x as f64), -(selection.y as f64));
    Ok((frame, translated))
}

/// 显示器局部物理选区 → 全局桌面物理区域(R6 记录用);0 尺寸或坐标
/// 超出 i32 时视为无有效区域。
fn global_region(
    monitor: &MonitorGeom,
    selection: &RegionSelection,
) -> Option<crate::settings::LastRegion> {
    let x = i64::from(monitor.physical_x) + i64::from(selection.x);
    let y = i64::from(monitor.physical_y) + i64::from(selection.y);
    crate::settings::LastRegion {
        x: i32::try_from(x).ok()?,
        y: i32::try_from(y).ok()?,
        width: selection.width,
        height: selection.height,
    }
    .sanitized()
}

/// 从活动会话的显示器几何与本次选区得到全局区域并写入设置;
/// 无活动会话/显示器(理论上不会发生)时跳过记录。
fn remember_selection_region(app: &CaptureHost, selection: &RegionSelection) {
    let monitor = with_session(app, |session| {
        session.as_ref().and_then(|current| current.monitor.clone())
    });
    if let Some(region) = monitor
        .as_ref()
        .and_then(|monitor| global_region(monitor, selection))
    {
        host::remember_last_region(region);
    }
}

pub fn confirm_logical_region(app: &CaptureHost, rect: LogicalRect) -> Result<(), CaptureError> {
    let physical = with_session(app, |session| {
        let session = session.as_ref().ok_or_else(CaptureError::cancelled)?;
        let frame = session
            .freeze
            .as_ref()
            .ok_or_else(|| CaptureError::invalid_buffer("error.capture.buffer_uninitialized"))?;
        Ok(crop_from_logical(
            frame.scale,
            rect,
            frame.width,
            frame.height,
        ))
    })?;
    confirm_region(
        app,
        RegionSelection {
            x: physical.x,
            y: physical.y,
            width: physical.width,
            height: physical.height,
        },
        Vec::new(),
    )
}

pub fn confirm_window(app: &CaptureHost, window_id: String) -> Result<(), CaptureError> {
    ui::hide_window(app, ui::OVERLAY);
    require_capture_ready(app)?;
    if is_cancelled(app) {
        return Err(CaptureError::cancelled());
    }
    let cursor = cursor_mode(app);
    let include_shadow = super::capture_settings().window_shadow;
    let (frame, outcome) =
        platform::capture_window_with_options(&window_id, cursor, include_shadow)?;
    note_cursor(app, outcome);
    // 窗口截图的工作区覆盖层放在窗口所在显示器:落到指针屏会与用户刚选的
    // 窗口分屏错位。列表里找不到该窗口(理论外数据)时退回会话显示器。
    let monitor = window_monitor(app, &window_id);
    deliver_fixed_frame(app, frame, Vec::new(), monitor, None)
}

/// R4/R5: 窗口确认出口的会话路由计划。
#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WindowExitPlan {
    Preview { pending_ocr: bool, pending_qr: bool },
    Quiet(QuietAction),
}

#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
fn plan_window_exit(exit: super::native_overlay::WindowExit) -> WindowExitPlan {
    use super::native_overlay::WindowExit;
    match exit {
        WindowExit::Preview => WindowExitPlan::Preview {
            pending_ocr: false,
            pending_qr: false,
        },
        WindowExit::Ocr => WindowExitPlan::Preview {
            pending_ocr: true,
            pending_qr: false,
        },
        WindowExit::Qr => WindowExitPlan::Preview {
            pending_ocr: false,
            pending_qr: true,
        },
        WindowExit::Copy => WindowExitPlan::Quiet(QuietAction::Copy),
        WindowExit::Save => WindowExitPlan::Quiet(QuietAction::Save),
        WindowExit::QuickSave => WindowExitPlan::Quiet(QuietAction::QuickSave),
        WindowExit::Pin => WindowExitPlan::Quiet(QuietAction::Pin),
    }
}

/// 窗口抓取失败（例如目标窗口瞬间关闭）时清理匹配代际的会话并取出待恢复表面。
#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
fn take_window_abort_restore(
    slot: &mut Option<ActiveSession>,
    expected: Option<u64>,
) -> Option<Vec<RecordedSurface>> {
    let current = slot.as_ref()?;
    if generation_mismatch(current, expected) {
        return None;
    }
    let restore = current.hide.restore_on_cancel();
    *slot = None;
    Some(restore)
}

#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
fn abort_window_capture_with_toast(
    app: &CaptureHost,
    expected: Option<u64>,
    error: &CaptureError,
) {
    if error.is_cancelled() {
        return;
    }
    let Some(restore) = with_session_mut(app, |slot| take_window_abort_restore(slot, expected))
    else {
        return;
    };
    for label in ui::session_window_labels() {
        ui::hide_window(app, label);
    }
    for surface in restore {
        ui::show_window(app, &surface.label);
    }
    host::restore_pins();
    set_last_error(app, Some(error.clone()));
    ui::show_toast_with_tone(app, &error.user_message(), ui::ToastTone::Danger);
}

/// R4/R5: 窗口模式 6 出口完整闭环（Preview/Ocr/Qr/Copy/Save/Pin）+ 代际校验 + 失败恢复。
#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
pub async fn confirm_window_with(
    app: &CaptureHost,
    request: super::native_overlay::WindowCaptureRequest,
    expected: Option<u64>,
) -> Result<(), CaptureError> {
    confirm_window_with_grabber(
        app,
        request,
        expected,
        |window_id, cursor, include_shadow| {
            platform::capture_window_with_options(window_id, cursor, include_shadow)
        },
    )
    .await
}

#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
async fn confirm_window_with_grabber<F>(
    app: &CaptureHost,
    request: super::native_overlay::WindowCaptureRequest,
    expected: Option<u64>,
    grabber: F,
) -> Result<(), CaptureError>
where
    F: FnOnce(&str, platform::CursorMode, bool) -> Result<(Frame, platform::CursorOutcome), CaptureError>
        + Send
        + 'static,
{
    ui::hide_window(app, ui::OVERLAY);
    if is_cancelled(app) || finish_generation_stale(app, expected) {
        return Err(CaptureError::cancelled());
    }
    let plan = plan_window_exit(request.exit);
    let handle = *app;
    let window_id = request.window_id.clone();
    let include_shadow = request.include_shadow;
    let grabbed = host::spawn_blocking(move || {
        require_capture_ready(&handle)?;
        if is_cancelled(&handle) || finish_generation_stale(&handle, expected) {
            return Err(CaptureError::cancelled());
        }
        let cursor = cursor_mode(&handle);
        grabber(&window_id, cursor, include_shadow)
    })
    .await
    .map_err(|_| CaptureError::api("error.capture.thread_failed"))?;

    let (frame, outcome) = match grabbed {
        Ok(pair) => pair,
        Err(error) => {
            if error.is_cancelled() || finish_generation_stale(app, expected) {
                return Err(CaptureError::cancelled());
            }
            abort_window_capture_with_toast(app, expected, &error);
            return Ok(());
        }
    };

    if is_cancelled(app) || finish_generation_stale(app, expected) {
        return Err(CaptureError::cancelled());
    }
    note_cursor(app, outcome);
    with_session_mut(app, |session| {
        if let Some(current) = session.as_mut() {
            if !current.cancelled && !generation_mismatch(current, expected) {
                current.mode = CaptureMode::Window;
            }
        }
    });

    match plan {
        WindowExitPlan::Preview {
            pending_ocr,
            pending_qr,
        } => {
            if pending_ocr || pending_qr {
                with_session_mut(app, |session| {
                    if let Some(current) = session.as_mut() {
                        if !current.cancelled && !generation_mismatch(current, expected) {
                            current.pending_ocr = pending_ocr;
                            current.pending_qr = pending_qr;
                        }
                    }
                });
            }
            let monitor = window_monitor(app, &request.window_id);
            let handle = *app;
            let result = host::spawn_blocking(move || {
                deliver_fixed_frame(&handle, frame, Vec::new(), monitor, expected)
            })
            .await
            .map_err(|_| CaptureError::api("error.capture.thread_failed"))?;
            if let Err(error) = result {
                if pending_ocr || pending_qr {
                    with_session_mut(app, |session| {
                        if let Some(current) = session.as_mut() {
                            if !generation_mismatch(current, expected) {
                                current.pending_ocr = false;
                                current.pending_qr = false;
                            }
                        }
                    });
                }
                if error.is_cancelled() || finish_generation_stale(app, expected) {
                    return Err(CaptureError::cancelled());
                }
                abort_window_capture_with_toast(app, expected, &error);
            }
            Ok(())
        }
        WindowExitPlan::Quiet(action) => {
            let handle = *app;
            let auto_copy = quiet_action_copies_clipboard(action);
            let skip_auto_save = matches!(action, QuietAction::Save | QuietAction::QuickSave);
            let qa_frame = frame.clone();
            let finish = host::spawn_blocking(move || {
                finish_with_ttl_opts(
                    &handle,
                    frame,
                    Vec::new(),
                    FinishDisposition::Quiet,
                    DEFAULT_FRAME_TTL,
                    auto_copy,
                    skip_auto_save,
                    None,
                    expected,
                )
            })
            .await
            .map_err(|_| CaptureError::api("error.capture.thread_failed"))?;
            let finish = match finish {
                Ok(summary) => summary,
                Err(error) => {
                    if error.is_cancelled() || finish_generation_stale(app, expected) {
                        return Err(CaptureError::cancelled());
                    }
                    abort_window_capture_with_toast(app, expected, &error);
                    return Ok(());
                }
            };
            match action {
                QuietAction::Copy => {
                    if finish.clipboard_written {
                        ui::show_toast_key(app, "toast.copied");
                        host::push_quick_access(qa_frame, Some(CaptureMode::Window), None);
                    } else {
                        ui::show_toast_key(app, "toast.copy_failed");
                    }
                }
                other => {
                    host::run_quiet_action(other).await;
                    if matches!(other, QuietAction::Save | QuietAction::QuickSave) {
                        restore_product_surfaces(app);
                    }
                }
            }
            Ok(())
        }
    }
}

/// 当前会话已列举窗口 `window_id` 所在显示器(窗口模式冻结时记录过窗口矩形)。
fn window_monitor(app: &CaptureHost, window_id: &str) -> Option<MonitorGeom> {
    let listed = with_session(app, |session| {
        session.as_ref().and_then(|current| {
            current
                .windows
                .iter()
                .find(|window| window.id == window_id)
                .cloned()
        })
    })?;
    monitor_for_window(&listed, &host_monitors(app))
}

/// 窗口归属显示器：优先匹配 `monitor_id`，其次按顶原点逻辑中心（macOS 异构 DPI 安全），
/// 最后回退物理像素中心；不在任何屏上时不猜。
fn monitor_for_window(window: &ListedWindow, monitors: &[MonitorGeom]) -> Option<MonitorGeom> {
    if !window.monitor_id.is_empty() {
        if let Some(matched) = monitors
            .iter()
            .find(|monitor| monitor.id == window.monitor_id)
        {
            return Some(matched.clone());
        }
    }
    if let Some(bounds) = window.logical_bounds {
        let cx = bounds.x + bounds.width * 0.5;
        let cy = bounds.y + bounds.height * 0.5;
        if let Some(matched) = monitors.iter().find(|monitor| {
            let rect = monitor.top_origin_logical_rect();
            cx >= rect.x
                && cy >= rect.y
                && cx < rect.x + rect.width
                && cy < rect.y + rect.height
        }) {
            return Some(matched.clone());
        }
    }
    let center_x = window
        .x
        .saturating_add(i32::try_from(window.width / 2).unwrap_or(0));
    let center_y = window
        .y
        .saturating_add(i32::try_from(window.height / 2).unwrap_or(0));
    monitor_at_physical(monitors, center_x, center_y).cloned()
}

/// 完成路径的结果摘要(供动作反馈区分剪贴板成败)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FinishSummary {
    pub clipboard_written: bool,
}

/// 守卫:仅活动 overlay 会话(busy 且已持冻结帧、未取消)允许静默裁剪;
/// idle-with-frame(TTL 保留帧)期间重复 invoke 直接拒绝,防止误裁旧帧。
fn allows_quiet_finish(session: &ActiveSession) -> bool {
    session.busy && !session.cancelled && session.freeze.is_some()
}

fn quiet_finish_allowed(app: &CaptureHost) -> bool {
    with_session(app, |session| {
        session.as_ref().is_some_and(allows_quiet_finish)
    })
}

/// 代际校验:expected 为 None(命令层路径)时不做校验;不符即旧壳/旧会话结果。
fn generation_mismatch(session: &ActiveSession, expected: Option<u64>) -> bool {
    expected.is_some_and(|generation| session.generation != generation)
}

/// 当前会话仍是 `generation` 且未被取消:原生壳结果分发前的守卫。
fn session_matches_generation(app: &CaptureHost, generation: u64) -> bool {
    with_session(app, |session| {
        session
            .as_ref()
            .is_some_and(|current| current.generation == generation && !current.cancelled)
    })
}

/// 完成路径的代际校验:`expected` 为 None(命令层)恒为 false。
fn finish_generation_stale(app: &CaptureHost, expected: Option<u64>) -> bool {
    expected.is_some_and(|generation| !session_matches_generation(app, generation))
}

/// R1:滚动会话启动所需的冻结帧与显示器几何(仅同一代际的活动会话);
/// 会话已被取消/替换时返回取消错误,滚动会话不开始。
pub(crate) fn scroll_source(
    app: &CaptureHost,
    generation: u64,
) -> Result<(Frame, MonitorGeom), CaptureError> {
    with_session(app, |session| {
        let current = session.as_ref().ok_or_else(CaptureError::cancelled)?;
        if current.cancelled || current.generation != generation {
            return Err(CaptureError::cancelled());
        }
        let frame = current
            .freeze
            .clone()
            .ok_or_else(|| CaptureError::invalid_buffer("error.capture.buffer_uninitialized"))?;
        let monitor = current
            .monitor
            .clone()
            .ok_or_else(|| CaptureError::api("error.capture.no_monitor"))?;
        Ok((frame, monitor))
    })
}

/// R1:滚动会话是否仍属于当前代际(被替换/取消后立即停止抓取且不产出)。
pub(crate) fn scroll_session_alive(app: &CaptureHost, generation: u64) -> bool {
    session_matches_generation(app, generation)
}

/// 区域选区里启动的滚动完成仍挂在 `Region` 上。进入 `deliver_fixed_frame`
/// 之前把这一代改为 `LongCapture`，`record_capture` 才写成 `long`。
/// 代际不符或已取消不改；托盘直达的 `LongCapture` 重复设置无变化，
/// 普通区域完成不经过这里。
fn mark_scroll_capture_mode(session: &mut Option<ActiveSession>, generation: u64) {
    if let Some(current) = session.as_mut() {
        if current.generation == generation && !current.cancelled {
            current.mode = CaptureMode::LongCapture;
        }
    }
}

/// R1:滚动结果走现有预览完成路径(预览、历史与「上次区域」规则);选区
/// 标注先平移到拼接结果坐标系。代际不符时返回取消错误且不产生输出。
pub(crate) fn finish_scroll_frame(
    app: &CaptureHost,
    frame: Frame,
    annotations: Vec<Annotation>,
    selection: &RegionSelection,
    expected: u64,
) -> Result<(), CaptureError> {
    if !session_matches_generation(app, expected) {
        return Err(CaptureError::cancelled());
    }
    let translated =
        crate::annotate::translated_all(&annotations, -(selection.x as f64), -(selection.y as f64));
    with_session_mut(app, |session| mark_scroll_capture_mode(session, expected));
    deliver_fixed_frame(app, frame, translated, None, Some(expected))?;
    remember_selection_region(app, selection);
    Ok(())
}

/// R7:长截图控制卡直出（直接复制或一键快速保存），不经预览窗即可完成导出，
/// 仍遵循历史、自动美化、「上次区域」与角落快捷浮窗规则，完成后恢复产品窗口。
pub(crate) fn finish_scroll_frame_direct(
    app: &CaptureHost,
    frame: Frame,
    annotations: Vec<Annotation>,
    selection: &RegionSelection,
    expected: u64,
    action: super::scroll::ScrollFinishAction,
) -> Result<(), CaptureError> {
    if !session_matches_generation(app, expected) {
        return Err(CaptureError::cancelled());
    }
    let translated =
        crate::annotate::translated_all(&annotations, -(selection.x as f64), -(selection.y as f64));
    with_session_mut(app, |session| mark_scroll_capture_mode(session, expected));
    let export_cfg = super::export_settings();
    let is_copy = action == super::scroll::ScrollFinishAction::Copy;
    let is_quick_save = action == super::scroll::ScrollFinishAction::QuickSave;
    let quick_save_source = is_quick_save.then(|| {
        if translated.is_empty() {
            frame.clone()
        } else {
            rasterize_lenient(&frame, &translated)
        }
    });
    let outcome = finish_with_ttl_opts(
        app,
        frame,
        translated,
        FinishDisposition::Quiet,
        DEFAULT_FRAME_TTL,
        is_copy || export_cfg.auto_copy,
        is_quick_save,
        None,
        Some(expected),
    )?;
    remember_selection_region(app, selection);
    if is_copy {
        if outcome.clipboard_written {
            ui::show_toast_key(app, "toast.copied");
            if let Ok(preview) = current_preview_frame(app) {
                host::push_quick_access(preview, Some(CaptureMode::LongCapture), None);
            }
        } else {
            ui::show_toast_key(app, "toast.copy_failed");
        }
    } else if let Some(to_save) = quick_save_source {
        match crate::export::quick_save_frame(
            to_save.clone(),
            &export_cfg,
            Some(CaptureMode::LongCapture),
            export_cfg.apply_beautify,
        ) {
            Ok(saved) => {
                ui::show_saved_toast(app, &saved.name, saved.path.clone());
                host::push_quick_access(to_save, Some(CaptureMode::LongCapture), Some(saved.path));
            }
            Err(message) => {
                ui::show_toast_with_tone(app, &message, ui::ToastTone::Danger);
            }
        }
    }
    restore_product_surfaces(app);
    Ok(())
}

/// R1:滚动会话取消/内容未变化等不产出路径的统一收尾:释放槽位、恢复
/// 产品表面并广播取消;不写剪贴板、历史或磁盘。重复调用是 no-op。
pub(crate) fn cancel_scroll_session(app: &CaptureHost, expected: u64) {
    let _ = cancel_internal(app, Some(expected));
}

/// 带守卫的静默完成入口:命令层 `finish_region_with` 与原生选区壳的操作条/
/// 菜单动作共用;`expected` 为壳启动时的会话代际(命令层为 None)。
/// 完成后按动作给出反馈;复制在剪贴板写入失败时提示失败而非「已复制」。
pub async fn finish_region_with(
    app: &CaptureHost,
    selection: RegionSelection,
    annotations: Vec<Annotation>,
    action: QuietAction,
    expected: Option<u64>,
) -> Result<(), CaptureError> {
    let handle = app.clone();
    let auto_copy = quiet_action_copies_clipboard(action);
    let skip_auto_save = matches!(action, QuietAction::Save | QuietAction::QuickSave);
    let finish = host::spawn_blocking(move || {
        if !quiet_finish_allowed(&handle) {
            return Err(CaptureError::api("error.capture.region_missing"));
        }
        finish_region_quiet_opts(
            &handle,
            selection,
            annotations,
            DEFAULT_FRAME_TTL,
            auto_copy,
            skip_auto_save,
            expected,
        )
    })
    .await
    .map_err(|_| CaptureError::api("error.capture.thread_failed"))??;
    match action {
        QuietAction::Copy => {
            if finish.clipboard_written {
                ui::show_toast_key(app, "toast.copied");
                if let Ok(frame) = current_preview_frame(app) {
                    host::push_quick_access(frame, current_capture_mode(app), None);
                }
            } else {
                ui::show_toast_key(app, "toast.copy_failed");
            }
        }
        // 保存/快存/贴图沿用命令层的统一动作分发(保存对话框、一键快存、贴图、toast)。
        // 显式保存没有打开预览，完成后把抓取前隐藏的产品窗恢复回来。
        other => {
            host::run_quiet_action(other).await;
            if matches!(other, QuietAction::Save | QuietAction::QuickSave) {
                restore_product_surfaces(app);
            }
        }
    }
    Ok(())
}

/// 显式「保存 / 快速保存」只写目标文件，不再把截图偷偷写入剪贴板；复制/贴图
/// 仍沿用静默完成即复制的既有语义。
fn quiet_action_copies_clipboard(action: QuietAction) -> bool {
    !matches!(action, QuietAction::Save | QuietAction::QuickSave)
}

/// 恢复抓取前隐藏、抓取后没有预览接替的产品窗（设置/历史/帮助/托盘弹窗）。
/// 保留静默会话与 TTL 帧：调用方仍可在 TTL 内使用保存/贴图。
pub fn restore_product_surfaces(app: &CaptureHost) {
    let restore = with_session(app, |session| {
        session
            .as_ref()
            .map(|current| current.hide.restore_on_cancel())
            .unwrap_or_default()
    });
    for surface in restore {
        ui::show_window(app, &surface.label);
    }
    host::restore_pins();
}

/// Quiet completion of an explicit region: no preview opens, and the session
/// goes idle-with-frame for the configured TTL so save/copy/pin can reuse the
/// retained frame. `auto_copy` keeps explicit Save out of the clipboard while
/// copy/pin keep the historical quiet-copy behavior.
pub fn finish_region_quiet(
    app: &CaptureHost,
    selection: RegionSelection,
    annotations: Vec<Annotation>,
    ttl: Duration,
    auto_copy: bool,
    expected: Option<u64>,
) -> Result<FinishSummary, CaptureError> {
    finish_region_quiet_opts(app, selection, annotations, ttl, auto_copy, false, expected)
}

fn finish_region_quiet_opts(
    app: &CaptureHost,
    selection: RegionSelection,
    annotations: Vec<Annotation>,
    ttl: Duration,
    auto_copy: bool,
    skip_auto_save: bool,
    expected: Option<u64>,
) -> Result<FinishSummary, CaptureError> {
    let (frame, annotations) = with_session(app, |session| {
        let session = session.as_ref().ok_or_else(CaptureError::cancelled)?;
        if session.cancelled || generation_mismatch(session, expected) {
            return Err(CaptureError::cancelled());
        }
        let freeze = session
            .freeze
            .as_ref()
            .ok_or_else(|| CaptureError::invalid_buffer("error.capture.buffer_uninitialized"))?;
        crop_selection_with_annotations(freeze, &selection, &annotations)
    })?;
    ui::hide_window(app, ui::OVERLAY);
    // 复制/贴图属于显式动作，不受 autoCopy 设置影响；显式「保存/快存」由
    // `quiet_action_copies_clipboard` 传 false，只写目标文件。
    // 即时标注在 `finish_with_ttl_opts` 内先合并进像素再执行动作。
    let summary = finish_with_ttl_opts(
        app,
        frame,
        annotations,
        FinishDisposition::Quiet,
        ttl,
        auto_copy,
        skip_auto_save,
        None,
        expected,
    )?;
    // R6:静默完成同属成功完成的区域截图,同样刷新"上次区域"。
    remember_selection_region(app, &selection);
    Ok(summary)
}

pub fn cancel(app: &CaptureHost) -> Result<CancelOutcome, CaptureError> {
    cancel_internal(app, None)
}

/// 取消受理(纯状态迁移):标记 Cancelling 并返回 (generation, 待恢复表面)。
/// 已受理或代际不符(旧壳)返回 None,调用方不重复清理。
fn take_cancel_request(
    session: &mut Option<ActiveSession>,
    expected: Option<u64>,
) -> Option<(u64, Vec<RecordedSurface>)> {
    let current = session.as_mut()?;
    if current.cancelled || generation_mismatch(current, expected) {
        return None;
    }
    current.cancelled = true;
    current.cancel_requested_at = Some(Instant::now());
    Some((current.generation, current.hide.restore_on_cancel()))
}

/// 释放已取消会话:仅当槽位仍是同一 generation 的 Cancelling 会话时才移除,
/// 因此旧清理任务不会删除后来占位的新会话。
fn release_cancelled(session: &mut Option<ActiveSession>, generation: u64) -> bool {
    if session
        .as_ref()
        .is_some_and(|current| current.generation == generation && current.is_cancelling())
    {
        *session = None;
        true
    } else {
        false
    }
}

/// 取消受理(进入 Cancelling 阶段)的会话层入口。
fn accept_cancel(app: &CaptureHost, expected: Option<u64>) -> Option<(u64, Vec<RecordedSurface>)> {
    with_session_mut(app, |session| take_cancel_request(session, expected))
}

/// 取消清理完成:隐藏会话窗、恢复产品表面、广播取消并释放槽位。
/// `close_shell` 仅在壳可能仍在泵消息时为 true(托盘取消/看门狗);
/// 壳已经返回 Cancelled 后再关会误伤下一次热键新建的选区窗。
fn finish_cancel(
    app: &CaptureHost,
    generation: u64,
    restore: Vec<RecordedSurface>,
    close_shell: bool,
) {
    log::info!("capture cancel id={generation}");
    if close_shell {
        close_active_native_shell();
    }
    for label in ui::session_window_labels() {
        ui::hide_window(app, label);
    }
    for surface in restore {
        ui::show_window(app, &surface.label);
    }
    host::notify_capture_cancelled();
    let newer_capture = with_session(app, |session| {
        session
            .as_ref()
            .is_some_and(|current| current.generation != generation && current.busy)
    });
    if !newer_capture {
        host::restore_pins();
    }
    release_cancelled_session(app, generation);
}

/// 仅在槽位仍是同一 Cancelling 会话时释放它;新会话绝不被旧清理任务删除。
fn release_cancelled_session(app: &CaptureHost, generation: u64) -> bool {
    with_session_mut(app, |session| release_cancelled(session, generation))
}

/// 壳还在泵消息时再次热键会把本代际标成 Cancelling;壳返回后必须收尾,
/// 否则槽位一直占着,新截取只能等到 30s 看门狗。
fn cleanup_cancelled_generation(app: &CaptureHost, generation: u64) {
    let restore = with_session_mut(app, |session| {
        session.as_ref().and_then(|current| {
            if current.generation == generation && current.cancelled {
                Some(current.hide.restore_on_cancel())
            } else {
                None
            }
        })
    });
    if let Some(restore) = restore {
        finish_cancel(app, generation, restore, false);
    }
}

fn cancel_internal(
    app: &CaptureHost,
    expected: Option<u64>,
) -> Result<CancelOutcome, CaptureError> {
    if let Some((generation, restore)) = accept_cancel(app, expected) {
        finish_cancel(app, generation, restore, true);
    }
    // Cancel never writes the clipboard, a file, or a preview window.
    Ok(CancelOutcome::clean())
}

/// 已定画面的去向(R2):浮层能挂上工作区动作时停在冻结帧工作区覆盖层
/// (取字、复制、保存、贴图、进一步编辑都在这里);挂不上时退回预览。
/// 二维码单独走预览:结果是一段文本,按图片大小的窗口看,不铺满屏幕。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkspaceRoute {
    Overlay,
    Preview,
}

/// 取字和二维码都打开按图片大小的预览，不进入全屏冻结层。
pub fn recognition_surface(pending_ocr: bool, pending_qr: bool) -> WorkspaceRoute {
    if pending_ocr || pending_qr {
        WorkspaceRoute::Preview
    } else {
        WorkspaceRoute::Overlay
    }
}

pub fn workspace_route(hosted: bool) -> WorkspaceRoute {
    if hosted {
        WorkspaceRoute::Overlay
    } else {
        WorkspaceRoute::Preview
    }
}

/// 画面已经定下来:默认停在冻结帧工作区覆盖层,不再直接打开编辑页;不写
/// 剪贴板。覆盖层挂不上工作区动作(或没有落点显示器)时说明缺失并退回预览。
fn deliver_fixed_frame(
    app: &CaptureHost,
    frame: Frame,
    annotations: Vec<Annotation>,
    monitor: Option<MonitorGeom>,
    expected: Option<u64>,
) -> Result<(), CaptureError> {
    if is_cancelled(app) || finish_generation_stale(app, expected) {
        return Err(CaptureError::cancelled());
    }
    let (mode, session_monitor, pending_ocr, pending_qr) = with_session(app, |session| {
        let current = session.as_ref().ok_or_else(CaptureError::cancelled)?;
        if current.cancelled || generation_mismatch(current, expected) {
            return Err(CaptureError::cancelled());
        }
        Ok((
            current.mode,
            current.monitor.clone(),
            current.pending_ocr,
            current.pending_qr,
        ))
    })?;
    let monitor = monitor.or(session_monitor);
    // 取字和二维码不进全屏冻结层。标记留在会话里,预览打开后消费并开始识别。
    if recognition_surface(pending_ocr, pending_qr) == WorkspaceRoute::Preview {
        return open_workspace_preview_on(app, frame, annotations, monitor, expected);
    }
    let quick_access_enabled = crate::context::get()
        .map(|ctx| ctx.settings().quick_access.enabled)
        .unwrap_or(false);
    // 开启截后角落快捷浮窗时，全屏直出走静默完成并在角落弹出不抢焦点的缩略图浮窗；
    // 点击卡片即可随时进入预览标注。
    if quick_access_enabled && mode == CaptureMode::Fullscreen {
        let auto_copy = super::export_settings().auto_copy;
        let qa_frame = frame.clone();
        finish_with_ttl_opts(
            app,
            frame,
            annotations,
            FinishDisposition::Quiet,
            DEFAULT_FRAME_TTL,
            auto_copy,
            false,
            None,
            expected,
        )?;
        host::push_quick_access(qa_frame, Some(mode), None);
        return Ok(());
    }
    // 纯 native 宿主没有 Web 覆盖层窗口：工作区动作直接进入原生预览，并携带目标显示器锚点。
    open_workspace_preview_on(app, frame, annotations, monitor, expected)
}

fn open_workspace_preview(
    app: &CaptureHost,
    frame: Frame,
    annotations: Vec<Annotation>,
    expected: Option<u64>,
) -> Result<(), CaptureError> {
    open_workspace_preview_on(app, frame, annotations, None, expected)
}

/// 计算打开预览工作台时的自动复制与跳过自动保存标志：
/// 直接 OCR / QR 识别路径不污染剪贴板，也不触发自动落盘。
fn preview_auto_flags(
    recognize_mode: bool,
    export: &crate::settings::ExportSettings,
) -> (bool, bool) {
    let auto_copy = !recognize_mode && export.auto_copy;
    let skip_auto_save = recognize_mode;
    (auto_copy, skip_auto_save)
}

/// Preview 路径触发自动复制或自动保存时，若携带选区即时标注，则在独立输出副本上
/// 栅格化标注，确保外部成品与所见一致，同时保持预览底图无损可继续编辑。
fn preview_annotated_auto_output(
    frame: &Frame,
    annotations: &[Annotation],
    disposition: FinishDisposition,
    auto_copy: bool,
    auto_save_enabled: bool,
) -> Option<Frame> {
    (disposition == FinishDisposition::Preview
        && !annotations.is_empty()
        && (auto_copy || auto_save_enabled))
        .then(|| rasterize_lenient(frame, annotations))
}

fn open_workspace_preview_on(
    app: &CaptureHost,
    frame: Frame,
    annotations: Vec<Annotation>,
    monitor: Option<MonitorGeom>,
    expected: Option<u64>,
) -> Result<(), CaptureError> {
    let recognize_mode = with_session(app, |session| {
        session.as_ref().is_some_and(|current| {
            current.pending_ocr || current.pending_qr || current.direct_ocr
        })
    });
    let export = super::export_settings();
    let (auto_copy, skip_auto_save) = preview_auto_flags(recognize_mode, &export);
    match finish_with_ttl_opts(
        app,
        frame,
        annotations,
        FinishDisposition::Preview,
        DEFAULT_FRAME_TTL,
        auto_copy,
        skip_auto_save,
        monitor,
        expected,
    ) {
        Ok(_) => Ok(()),
        Err(error) => {
            if !error.is_cancelled() {
                let _ = ui::open_error(app, &error);
            }
            Err(error)
        }
    }
}

fn workspace_frame(app: &CaptureHost) -> Result<Frame, CaptureError> {
    with_session(app, |session| {
        session
            .as_ref()
            .and_then(|current| current.freeze.clone())
            .ok_or_else(|| CaptureError::api("error.capture.preview_missing"))
    })
}

/// 复制/保存/贴图成功后关闭浮层并提示。失败不得调用本函数。
pub fn complete_workspace(
    app: &CaptureHost,
    kind: &str,
    name: Option<&str>,
) -> Result<(), CaptureError> {
    let frame = workspace_frame(app)?;
    // 保存对话框会临时露出预览窗;成功离开时把它和浮层一起收起。
    ui::hide_window(app, ui::PREVIEW);
    ui::hide_window(app, ui::OVERLAY);
    let mode = current_capture_mode(app);
    // 工作区路径无现成编码,record_frame 内回退现场编码。
    host::record_capture(frame, mode, None);
    host::restore_pins();
    with_session_mut(app, |session| {
        *session = None;
    });
    match kind {
        "save" => {
            let label = name.unwrap_or("cropmark");
            ui::show_toast_key_params(app, "toast.saved", &[("name", label)]);
        }
        "pin" => ui::show_toast_key(app, "toast.pinned"),
        _ => ui::show_toast_key(app, "toast.copied"),
    }
    Ok(())
}

/// 全屏工作区上的「取字」改去预览:按图片大小打开,并自动开始识别。
pub fn preview_workspace_ocr(
    app: &CaptureHost,
    annotations: Vec<Annotation>,
) -> Result<(), CaptureError> {
    let frame = workspace_frame(app)?;
    with_session_mut(app, |session| {
        if let Some(current) = session.as_mut() {
            current.pending_ocr = true;
            current.pending_qr = false;
        }
    });
    open_workspace_preview(app, frame, annotations, None)
}

/// 全屏工作区上的「识别二维码」改去预览:按图片大小打开,并自动开始识别。
pub fn preview_workspace_qr(
    app: &CaptureHost,
    annotations: Vec<Annotation>,
) -> Result<(), CaptureError> {
    let frame = workspace_frame(app)?;
    with_session_mut(app, |session| {
        if let Some(current) = session.as_mut() {
            current.pending_ocr = false;
            current.pending_qr = true;
        }
    });
    open_workspace_preview(app, frame, annotations, None)
}

/// 进一步编辑:关闭浮层,打开含当前标注的预览,不写剪贴板。R2/R4:覆盖层
/// 打开时已消费壳上的取字/二维码标记,预览不再重复自动识别。
pub fn edit_workspace_further(
    app: &CaptureHost,
    annotations: Vec<Annotation>,
) -> Result<(), CaptureError> {
    let frame = workspace_frame(app)?;
    with_session_mut(app, |session| {
        if let Some(current) = session.as_mut() {
            current.pending_ocr = false;
            current.pending_qr = false;
        }
    });
    open_workspace_preview(app, frame, annotations, None)
}

/// 浮层挂不上工作区动作:说明缺失并打开预览,不写剪贴板。
pub fn fallback_workspace_preview(
    app: &CaptureHost,
    annotations: Vec<Annotation>,
) -> Result<(), CaptureError> {
    ui::show_toast_key(app, "overlay.notice.workspace_unavailable");
    let frame = workspace_frame(app)?;
    open_workspace_preview(app, frame, annotations, None)
}

/// 静默复制的剪贴板帧:对副本做与 `compose_output` 相同的美化。
/// 原帧继续留给冻结画面、预览载荷、历史、贴图和 OCR。
fn quiet_clipboard_frame(
    frame: &Frame,
    options: &crate::beautify::BeautifyOptions,
) -> Result<Frame, CaptureError> {
    crate::beautify::compose_frame(frame.clone(), true, options)
}

fn write_finish_clipboard(
    _app: &CaptureHost,
    frame: &Frame,
    plain_png: &[u8],
) -> Result<(), CaptureError> {
    if !super::export_settings().apply_beautify {
        return clipboard::copy_frame_with_png(frame, plain_png);
    }
    let options = super::export_settings().beautify;
    let output = quiet_clipboard_frame(frame, &options)?;
    let png = encode_png(&output)?;
    clipboard::copy_frame_with_png(&output, &png)
}

fn finish_with_ttl(
    app: &CaptureHost,
    frame: Frame,
    annotations: Vec<Annotation>,
    disposition: FinishDisposition,
    frame_ttl: Duration,
    auto_copy: bool,
    expected: Option<u64>,
) -> Result<FinishSummary, CaptureError> {
    finish_with_ttl_on(
        app,
        frame,
        annotations,
        disposition,
        frame_ttl,
        auto_copy,
        None,
        expected,
    )
}

#[allow(clippy::too_many_arguments)]
fn finish_with_ttl_on(
    app: &CaptureHost,
    frame: Frame,
    annotations: Vec<Annotation>,
    disposition: FinishDisposition,
    frame_ttl: Duration,
    auto_copy: bool,
    preview_monitor: Option<MonitorGeom>,
    expected: Option<u64>,
) -> Result<FinishSummary, CaptureError> {
    finish_with_ttl_opts(
        app,
        frame,
        annotations,
        disposition,
        frame_ttl,
        auto_copy,
        false,
        preview_monitor,
        expected,
    )
}

#[allow(clippy::too_many_arguments)]
fn finish_with_ttl_opts(
    app: &CaptureHost,
    frame: Frame,
    annotations: Vec<Annotation>,
    disposition: FinishDisposition,
    frame_ttl: Duration,
    auto_copy: bool,
    skip_auto_save: bool,
    preview_monitor: Option<MonitorGeom>,
    expected: Option<u64>,
) -> Result<FinishSummary, CaptureError> {
    let started = Instant::now();
    if is_cancelled(app) || finish_generation_stale(app, expected) {
        return Err(CaptureError::cancelled());
    }
    // R21:静默完成(复制/保存/贴图/取字/静默 Enter)先把即时标注合并进
    // 像素,输出与所见一致;单个图元失败(字体缺失等)跳过而不阻断完成。
    // 预览完成保留干净帧 + 图元列表,供继续编辑。
    let frame = if disposition == FinishDisposition::Quiet {
        rasterize_lenient(&frame, &annotations)
    } else {
        frame
    };
    // 历史记录在后台编码。只在复制需要 PNG 时提前生成，并交给历史复用。
    validate_frame(&frame)?;
    let auto_save_enabled = !skip_auto_save && super::export_settings().auto_save;
    let annotated_preview_output = preview_annotated_auto_output(
        &frame,
        &annotations,
        disposition,
        auto_copy,
        auto_save_enabled,
    );
    let export_frame = annotated_preview_output.as_ref().unwrap_or(&frame);
    let png = auto_copy.then(|| encode_png(export_frame)).transpose()?;
    let encoded_at = started.elapsed();
    if is_cancelled(app) || finish_generation_stale(app, expected) {
        return Err(CaptureError::cancelled());
    }
    // autoCopy 关闭时不写剪贴板;显式复制路径不受此开关影响。
    // 美化只写剪贴板副本。冻结帧、预览载荷、历史、贴图和 OCR 继续用未美化帧,
    // 静默保存因此只在写盘时美化一次。
    let clipboard_error = png
        .as_deref()
        .and_then(|bytes| write_finish_clipboard(app, export_frame, bytes).err());
    let copied_at = started.elapsed();
    let clipboard_written = auto_copy && clipboard_error.is_none();
    let copy_state = match (auto_copy, clipboard_error.is_none()) {
        (false, _) => ui::PreviewCopyState::Disabled,
        (true, true) => ui::PreviewCopyState::Copied,
        (true, false) => ui::PreviewCopyState::Failed,
    };
    let preview = (disposition == FinishDisposition::Preview).then_some(PreviewMetadata {
        annotations,
        copy: copy_state,
    });
    // 编码/剪贴板写入期间会话可能已被 stale 重置替换:替换后不再提交状态、
    // 不打开预览,旧帧不得污染新会话(ADR-16)。
    let (mode, generation) = with_session_mut(app, |session| {
        let current = session
            .as_mut()
            .filter(|s| !s.cancelled && !generation_mismatch(s, expected))
            .ok_or_else(CaptureError::cancelled)?;
        if clipboard_written {
            current.clipboard.commit_success();
        }
        current.freeze = Some(frame.clone());
        current.preview = preview;
        current.preview_transforms.reset();
        current.file_written = false;
        Ok((current.mode, current.generation))
    })?;
    ui::hide_window(app, ui::OVERLAY);
    ui::hide_window(app, ui::DELAY);
    ui::hide_window(app, ui::ERROR);
    if disposition == FinishDisposition::Preview {
        ui::open_preview_on(app, &frame, preview_monitor)?;
    }
    let quiet_deadline = with_session_mut(app, |session| {
        let current = session
            .as_mut()
            .filter(|s| !s.cancelled && s.generation == generation)
            .ok_or_else(CaptureError::cancelled)?;
        finish_transition(current, disposition, Instant::now(), frame_ttl);
        Ok(current.frame_deadline)
    })?;
    if let Some(deadline) = quiet_deadline {
        spawn_frame_ttl_cleanup(app.clone(), deadline);
    }
    if capture_timing_enabled() {
        eprintln!(
            "Cropmark capture {}x{}: PNG={:?}, clipboard={:?}, preview={:?}, total={:?}",
            frame.width,
            frame.height,
            encoded_at,
            copied_at - encoded_at,
            started.elapsed() - copied_at,
            started.elapsed()
        );
    }
    if let Some(ref error) = clipboard_error {
        set_last_error(app, Some(error.clone()));
        let _ = ui::open_error(app, error);
    }
    let (width, height) = (frame.width, frame.height);
    if auto_save_enabled {
        let save_frame = annotated_preview_output
            .as_ref()
            .cloned()
            .unwrap_or_else(|| frame.clone());
        host::auto_save_capture(save_frame, Some(mode));
    }
    let history_png = if annotated_preview_output.is_some() {
        None
    } else {
        png
    };
    host::record_capture(frame, Some(mode), history_png);
    host::restore_pins();
    if take_cursor_unavailable(app) {
        ui::show_toast_key(app, "toast.cursor_unavailable");
    }
    log::info!(
        "capture end size={width}x{height} disposition={}",
        match disposition {
            FinishDisposition::Preview => "preview",
            FinishDisposition::Quiet => "quiet",
        }
    );
    Ok(FinishSummary { clipboard_written })
}

/// Session state transition at the end of a finish. Split out so the quiet
/// lifecycle (idle-with-frame + TTL) is unit-testable without an app handle.
fn finish_transition(
    session: &mut ActiveSession,
    disposition: FinishDisposition,
    now: Instant,
    frame_ttl: Duration,
) {
    session.busy = false;
    session.cancelled = false;
    session.file_written = false;
    match disposition {
        FinishDisposition::Preview => {
            session.preview_opened = true;
            session.frame_deadline = None;
        }
        FinishDisposition::Quiet => {
            session.preview = None;
            session.frame_deadline = Some(now + frame_ttl);
        }
    }
}

fn frame_expired(session: &ActiveSession, now: Instant) -> bool {
    session
        .frame_deadline
        .is_some_and(|deadline| now >= deadline)
}

/// Only the exact idle quiet session whose deadline elapsed may be released,
/// so a newer busy session is never dropped by a stale cleanup task.
fn should_release_frame(session: &ActiveSession, deadline: Instant) -> bool {
    !session.busy && session.frame_deadline == Some(deadline)
}

fn spawn_frame_ttl_cleanup(app: CaptureHost, deadline: Instant) {
    host::spawn(async move {
        let wait = deadline.saturating_duration_since(Instant::now());
        let _ = host::spawn_blocking(move || std::thread::sleep(wait)).await;
        with_session_mut(&app, |session| {
            if session
                .as_ref()
                .is_some_and(|current| should_release_frame(current, deadline))
            {
                *session = None;
            }
        });
    });
}

pub fn delay_state(app: &CaptureHost) -> DelayPayload {
    with_session(app, |session| match session.as_ref() {
        Some(current) => DelayPayload {
            delay_ms: current.delay_ms,
            mode: current.mode,
        },
        None => DelayPayload {
            delay_ms: 0,
            mode: CaptureMode::Region,
        },
    })
}

pub fn last_error(_app: &CaptureHost) -> Option<CaptureError> {
    let runtime = capture_runtime();
    let error = lock(&runtime.last_error).clone();
    // 按当前语言重解析(语言切换后已打开的错误窗显示新语言)。
    error.map(|error| error.localized())
}

fn finish_error(app: &CaptureHost, error: CaptureError) -> Result<(), CaptureError> {
    finish_error_with_direct_ocr(app, error, false)
}

fn finish_error_with_direct_ocr(
    app: &CaptureHost,
    mut error: CaptureError,
    fallback_direct_ocr: bool,
) -> Result<(), CaptureError> {
    // 取消不是失败:取消路径已经恢复表面并释放槽位,不再弹错误窗。
    if error.is_cancelled() {
        return Ok(());
    }
    let (restore, retry, session_direct_ocr) = with_session(app, |session| {
        let restore = session
            .as_ref()
            .map(|current| current.hide.restore_on_cancel())
            .unwrap_or_default();
        let retry = session.as_ref().map(ActiveSession::retry_request);
        let direct_ocr = session.as_ref().is_some_and(|current| current.direct_ocr);
        (restore, retry, direct_ocr)
    });
    if error.retry.is_none() {
        error.retry = retry;
    }
    for label in ui::session_window_labels() {
        ui::hide_window(app, label);
    }
    for surface in restore {
        ui::show_window(app, &surface.label);
    }
    host::restore_pins();
    with_session_mut(app, |session| *session = None);
    set_last_error(app, Some(error.clone()));
    set_last_error_direct_ocr(app, session_direct_ocr || fallback_direct_ocr);
    log::warn!("capture failed kind={:?}", error.kind);
    let opened = ui::open_error(app, &error);
    if capture_timing_enabled() {
        match &opened {
            Ok(()) => eprintln!("Cropmark capture: error window shown kind={:?}", error.kind),
            Err(open_error) => eprintln!(
                "Cropmark capture: error window failed kind={:?} error={open_error:?}",
                error.kind
            ),
        }
    }
    opened
}

fn is_cancelled(app: &CaptureHost) -> bool {
    with_session(app, |session| {
        session
            .as_ref()
            .map(|current| current.cancelled)
            .unwrap_or(true)
    })
}

pub fn close_preview(host: &impl HostArg) {
    close_preview_core(&host.capture_host())
}

fn close_preview_core(app: &CaptureHost) {
    ui::hide_window(app, ui::PREVIEW);
    with_session_mut(app, |session| *session = None);
    // R10: 关闭预览后立即清空离线 OCR 与二维码识别结果缓存，避免常驻保留文本/坐标。
    crate::ui::ocr::runtime().clear_last();
    crate::ui::qr::runtime().clear_last();
    host::demote_if_idle();
}

pub fn close_error(app: &CaptureHost) {
    // 仅隐藏:error 窗是预创建复用的 webview。
    ui::hide_window(app, ui::ERROR);
    host::demote_if_idle();
}

/// R6:裁剪最小边长(物理像素):更小的选区分不出内容,直接拒绝而不是产出
/// 一条像素级别的截图。
pub const MIN_CROP_EDGE: u32 = 8;

/// R6:预览旋转方向(前端命令参数)。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RotationDirection {
    Left,
    Right,
}

/// R6:一次预览几何变换。帧变换复用共享原语,坐标重映射共用同一几何。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PreviewTransformOp {
    RotateCw,
    RotateCcw,
    Crop(PreviewCrop),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PreviewCrop {
    x: u32,
    y: u32,
    width: u32,
    height: u32,
}

impl PreviewTransformOp {
    fn geometry(self, frame: &Frame) -> FrameTransform {
        match self {
            Self::RotateCw => FrameTransform::RotateCw {
                height: frame.height as f64,
            },
            Self::RotateCcw => FrameTransform::RotateCcw {
                width: frame.width as f64,
            },
            Self::Crop(crop) => FrameTransform::Crop {
                dx: -(crop.x as f64),
                dy: -(crop.y as f64),
            },
        }
    }

    fn apply_frame(self, frame: &Frame) -> Result<Frame, CaptureError> {
        match self {
            Self::RotateCw => Ok(rotate_frame_cw(frame)),
            Self::RotateCcw => Ok(rotate_frame_ccw(frame)),
            Self::Crop(crop) => crop_rgba(frame, crop.x, crop.y, crop.width, crop.height),
        }
    }
}

/// 裁剪拒绝边界:小于最小边长或越出当前帧时给出本地化说明且不产生副作用。
fn validate_crop(frame: &Frame, crop: &PreviewCrop) -> Result<(), CaptureError> {
    if crop.width < MIN_CROP_EDGE || crop.height < MIN_CROP_EDGE {
        return Err(CaptureError::api_detail(
            "error.preview.crop_too_small",
            &MIN_CROP_EDGE.to_string(),
        ));
    }
    let right = u64::from(crop.x) + u64::from(crop.width);
    let bottom = u64::from(crop.y) + u64::from(crop.height);
    if right > u64::from(frame.width) || bottom > u64::from(frame.height) {
        return Err(CaptureError::api("error.preview.crop_out_of_bounds"));
    }
    Ok(())
}

/// R6:一次重基后的完整预览状态(帧 + 标注 + 取字 + 撤销/重做可用性)。
#[derive(Debug, Clone)]
struct PreviewRebase {
    frame: Frame,
    annotations: Vec<Annotation>,
    ocr: Option<OcrDocument>,
    can_undo: bool,
    can_redo: bool,
}

impl PreviewRebase {
    fn outcome(&self) -> PreviewTransformOutcome {
        PreviewTransformOutcome {
            width: self.frame.width,
            height: self.frame.height,
            annotations: self.annotations.clone(),
            ocr: self.ocr.clone(),
            can_undo: self.can_undo,
            can_redo: self.can_redo,
        }
    }
}

/// R6:预览旋转/裁剪命令返回:重基后的帧尺寸、标注与取字结果,以及变换
/// 历史的撤销/重做可用性。前端据此 `setAnnotations` + `setDocument` 并重拉像素。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PreviewTransformOutcome {
    pub width: u32,
    pub height: u32,
    pub annotations: Vec<Annotation>,
    pub ocr: Option<OcrDocument>,
    pub can_undo: bool,
    pub can_redo: bool,
}

#[derive(Debug, Clone)]
struct PreviewTransformEntry {
    op: PreviewTransformOp,
    /// 变换前的标注/取字状态:撤销到该位置时原样恢复(含用户此前编辑)。
    annotations_before: Vec<Annotation>,
    ocr_before: Option<OcrDocument>,
    annotations_after: Vec<Annotation>,
    ocr_after: Option<OcrDocument>,
}

/// 预览几何变换历史步数上限：超出后将最早一步烘焙进 `base`，
/// 防止长时间编辑会话让变换记录无限增长。
const PREVIEW_TRANSFORM_LIMIT: usize = 32;

/// R6:预览会话级变换快照。帧由基准帧依序重放(旋转/裁剪均无损),标注与
/// 取字结果随每步保存;撤销/重做回放同一序列,前端标注栈按 `setAnnotations`
/// 语义清空,两层历史拼成统一 LIFO(见 `rotate_preview`/`crop_preview` 等命令)。
#[derive(Debug, Clone, Default)]
struct PreviewTransforms {
    base: Option<Frame>,
    entries: Vec<PreviewTransformEntry>,
    position: usize,
}

impl PreviewTransforms {
    fn reset(&mut self) {
        *self = Self::default();
    }

    fn can_undo(&self) -> bool {
        self.position > 0
    }

    fn can_redo(&self) -> bool {
        self.position < self.entries.len()
    }

    fn frame_at(&self, position: usize) -> Result<Frame, CaptureError> {
        let mut frame = self
            .base
            .clone()
            .ok_or_else(|| CaptureError::api("error.capture.preview_missing"))?;
        for entry in self.entries.iter().take(position) {
            frame = entry.op.apply_frame(&frame)?;
        }
        Ok(frame)
    }

    /// 组装某一位置的重基结果:帧由重放得到,标注/取字由调用方按撤销或
    /// 重做方向给出(两步之间的用户编辑只存在于下一步的 before 快照)。
    fn rebase(
        &self,
        position: usize,
        annotations: Vec<Annotation>,
        ocr: Option<OcrDocument>,
    ) -> Result<PreviewRebase, CaptureError> {
        Ok(PreviewRebase {
            frame: self.frame_at(position)?,
            annotations,
            ocr,
            can_undo: position > 0,
            can_redo: position < self.entries.len(),
        })
    }

    /// 记录并应用一次变换:首次变换记录重放基准帧;撤销分支上的新变换丢弃
    /// 之后的 redo 记录。拒绝(裁剪越界/过小)发生在写入历史之前。
    fn push(
        &mut self,
        current: &Frame,
        op: PreviewTransformOp,
        annotations: Vec<Annotation>,
        ocr: Option<OcrDocument>,
    ) -> Result<PreviewRebase, CaptureError> {
        let before = if self.base.is_some() {
            self.frame_at(self.position)?
        } else {
            current.clone()
        };
        if let PreviewTransformOp::Crop(crop) = op {
            validate_crop(&before, &crop)?;
        }
        if self.base.is_none() {
            self.base = Some(current.clone());
        }
        let transform = op.geometry(&before);
        let annotations_after = transformed_all(&annotations, transform);
        let ocr_after = ocr
            .as_ref()
            .map(|doc| crate::ocr::remap_document(doc, transform));
        self.entries.truncate(self.position);
        self.entries.push(PreviewTransformEntry {
            op,
            annotations_before: annotations,
            ocr_before: ocr,
            annotations_after,
            ocr_after,
        });
        self.position += 1;
        while self.entries.len() > PREVIEW_TRANSFORM_LIMIT {
            let dropped = self.entries.remove(0);
            if let Some(base) = self.base.as_ref() {
                if let Ok(baked) = dropped.op.apply_frame(base) {
                    self.base = Some(baked);
                }
            }
            self.position = self.position.saturating_sub(1);
        }
        self.rebase(
            self.position,
            self.entries[self.position - 1].annotations_after.clone(),
            self.entries[self.position - 1].ocr_after.clone(),
        )
    }

    /// 撤销第 `position` 步:回到该步应用前的标注/取字状态(含该步之前用户
    /// 的编辑),帧回到重放 `position - 1` 步的结果。
    fn undo(&mut self) -> Result<PreviewRebase, CaptureError> {
        if !self.can_undo() {
            return Err(CaptureError::api("error.preview.no_transform"));
        }
        self.position -= 1;
        let entry = &self.entries[self.position];
        self.rebase(
            self.position,
            entry.annotations_before.clone(),
            entry.ocr_before.clone(),
        )
    }

    /// 重做第 `position + 1` 步:恢复该步应用后的标注/取字状态。
    fn redo(&mut self) -> Result<PreviewRebase, CaptureError> {
        if !self.can_redo() {
            return Err(CaptureError::api("error.preview.no_transform"));
        }
        let entry = &self.entries[self.position];
        let annotations = entry.annotations_after.clone();
        let ocr = entry.ocr_after.clone();
        self.position += 1;
        self.rebase(self.position, annotations, ocr)
    }
}

/// R6:在当前预览会话上应用一次旋转/裁剪:重基帧、标注与取字结果,并写回
/// 会话冻结帧与预览载荷。无预览会话时拒绝,不作用于其它窗口。
fn apply_preview_transform(
    app: &CaptureHost,
    op: PreviewTransformOp,
    annotations: Vec<Annotation>,
) -> Result<PreviewRebase, CaptureError> {
    // 取字结果与帧同源:先取最近一次识别(进行中的识别持锁完成后返回),
    // 变换后写回重映射结果,保证 copy_ocr_* 与图上高亮使用新帧坐标。
    let ocr: Option<crate::ocr::OcrDocument> = None;
    with_session_mut(app, |session| {
        let current = session
            .as_mut()
            .ok_or_else(|| CaptureError::api("error.capture.preview_missing"))?;
        if current.cancelled || current.preview.is_none() {
            return Err(CaptureError::api("error.capture.preview_missing"));
        }
        let frame = current
            .freeze
            .clone()
            .ok_or_else(|| CaptureError::api("error.capture.preview_missing"))?;
        let rebase = current
            .preview_transforms
            .push(&frame, op, annotations, ocr)?;
        current.freeze = Some(rebase.frame.clone());
        current.preview = Some(PreviewMetadata::clean());
        Ok(rebase)
    })
}

/// R6:撤销/重放一次预览变换;无预览会话或历史到头时拒绝。
fn step_preview_transform(app: &CaptureHost, forward: bool) -> Result<PreviewRebase, CaptureError> {
    with_session_mut(app, |session| {
        let current = session
            .as_mut()
            .ok_or_else(|| CaptureError::api("error.capture.preview_missing"))?;
        if current.cancelled || current.preview.is_none() {
            return Err(CaptureError::api("error.capture.preview_missing"));
        }
        let rebase = if forward {
            current.preview_transforms.redo()?
        } else {
            current.preview_transforms.undo()?
        };
        current.freeze = Some(rebase.frame.clone());
        current.preview = Some(PreviewMetadata::clean());
        Ok(rebase)
    })
}

/// 变换命令的公共异步外壳:像素变换与等待进行中的取字识别都不允许占用
/// 主线程(与贴图/识别命令同一约定),统一放到阻塞线程池执行。
async fn run_preview_transform(
    app: CaptureHost,
    op: PreviewTransformOp,
    annotations: Vec<Annotation>,
) -> Result<PreviewTransformOutcome, CaptureError> {
    host::spawn_blocking(move || {
        apply_preview_transform(&app, op, annotations).map(|rebase| rebase.outcome())
    })
    .await
    .map_err(|_| CaptureError::api("error.capture.thread_failed"))?
}

async fn run_preview_history(
    app: CaptureHost,
    forward: bool,
) -> Result<PreviewTransformOutcome, CaptureError> {
    host::spawn_blocking(move || {
        step_preview_transform(&app, forward).map(|rebase| rebase.outcome())
    })
    .await
    .map_err(|_| CaptureError::api("error.capture.thread_failed"))?
}

/// R6:预览左/右旋转 90°(作用于当前冻结帧与已放置标注)。
pub async fn rotate_preview(
    direction: RotationDirection,
    annotations: Vec<Annotation>,
) -> Result<PreviewTransformOutcome, CaptureError> {
    let op = match direction {
        RotationDirection::Left => PreviewTransformOp::RotateCcw,
        RotationDirection::Right => PreviewTransformOp::RotateCw,
    };
    run_preview_transform(CaptureHost, op, annotations).await
}

/// R6:裁剪当前预览帧到拖选区域;小于最小边长或越界拒绝且无副作用。
pub async fn crop_preview(
    x: u32,
    y: u32,
    width: u32,
    height: u32,
    annotations: Vec<Annotation>,
) -> Result<PreviewTransformOutcome, CaptureError> {
    run_preview_transform(
        CaptureHost,
        PreviewTransformOp::Crop(PreviewCrop {
            x,
            y,
            width,
            height,
        }),
        annotations,
    )
    .await
}

/// R6:撤销上一次预览旋转/裁剪(前端标注栈为空时由 Ctrl+Z 触发)。
pub async fn undo_preview_transform() -> Result<PreviewTransformOutcome, CaptureError> {
    run_preview_history(CaptureHost, false).await
}

/// R6:重做上一次被撤销的预览旋转/裁剪。
pub async fn redo_preview_transform() -> Result<PreviewTransformOutcome, CaptureError> {
    run_preview_history(CaptureHost, true).await
}

/// R7:预览页「再来一次」可见性依据:模式与长截图开关随帧同源,语言切换/
/// 设置改动后重读不影响已打开帧的归属判断。
pub fn get_preview_context() -> PreviewContext {
    preview_context(&CaptureHost)
}

/// R7:预览页「再来一次」:不记忆选区,按当前配置重新进入长截图选区壳。
/// 仅当当前预览属于长截图会话且功能仍开启时才受理,其余返回明确的
/// 用户文案而不产生新会话(代际守卫沿用 `dispatch_capture` 既有链路)。
pub fn capture_again_long() -> Result<(), String> {
    let context = preview_context(&CaptureHost);
    if context.mode != CaptureMode::LongCapture || !context.long_capture_enabled {
        return Err(crate::i18n::t("error.capture.again_unavailable"));
    }
    super::dispatch_mode(
        CaptureMode::LongCapture,
        super::capture_settings().delay_ms(),
        FullscreenTarget::Pointer,
    );
    Ok(())
}

/// R7:录制 HUD「重新录制」:与选区壳、托盘入口同一条
/// `dispatch_capture(Recording)` 链路(隐藏前置 → 选区壳 → 确认),不记忆
/// 上次的确认矩形。进行中的录制/新会话被会话代际守卫拒绝时回 `busy`
/// 文案,不抢占;无 HUD 上下文也可直接受理(选区壳是完整入口)。
pub fn record_again() -> Result<(), String> {
    if !super::recording_settings().enabled {
        return Err(crate::i18n::t("error.record.disabled"));
    }
    super::dispatch_recording_core(CaptureHost);
    Ok(())
}

fn with_session<R>(_app: &CaptureHost, f: impl FnOnce(&Option<ActiveSession>) -> R) -> R {
    let runtime = capture_runtime();
    let guard = lock(&runtime.inner);
    f(&guard)
}

fn with_session_mut<R>(_app: &CaptureHost, f: impl FnOnce(&mut Option<ActiveSession>) -> R) -> R {
    let runtime = capture_runtime();
    let mut guard = lock(&runtime.inner);
    f(&mut guard)
}

fn set_last_error(_app: &CaptureHost, error: Option<CaptureError>) {
    let runtime = capture_runtime();
    if error.is_none() {
        runtime.last_error_direct_ocr.store(false, Ordering::Release);
    }
    *lock(&runtime.last_error) = error;
}

fn set_last_error_direct_ocr(_app: &CaptureHost, direct_ocr: bool) {
    capture_runtime()
        .last_error_direct_ocr
        .store(direct_ocr, Ordering::Release);
}

fn take_last_error_direct_ocr(_app: &CaptureHost) -> bool {
    capture_runtime()
        .last_error_direct_ocr
        .swap(false, Ordering::AcqRel)
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capture::error::CaptureErrorKind;
    use crate::capture::hide::{grab_allowed, plan_delay, HideWait, RecordedSurface, SurfaceKind};
    use crate::i18n;

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum SessionStep {
        RecordSurfaces,
        Hide,
        WaitPresented,
        DelayWithoutOverlay,
        CapturePixels,
        ShowOverlayOnFreeze,
        OpenPreview,
    }

    fn session_steps(region: bool, delay_ms: u64) -> Vec<SessionStep> {
        let mut steps = vec![
            SessionStep::RecordSurfaces,
            SessionStep::Hide,
            SessionStep::WaitPresented,
        ];
        if delay_ms > 0 {
            steps.push(SessionStep::DelayWithoutOverlay);
            steps.push(SessionStep::WaitPresented);
        }
        steps.push(SessionStep::CapturePixels);
        if region {
            steps.push(SessionStep::ShowOverlayOnFreeze);
        } else {
            steps.push(SessionStep::OpenPreview);
        }
        steps
    }

    fn hide_before_capture_steps(mode: CaptureMode, delay_ms: u64) -> Vec<SessionStep> {
        session_steps(!matches!(mode, CaptureMode::Fullscreen), delay_ms)
    }

    #[test]
    fn multi_monitor_off_keeps_pointer_screen_only() {
        assert_eq!(
            effective_fullscreen_target(false, FullscreenTarget::All),
            FullscreenTarget::Pointer
        );
        assert_eq!(
            effective_fullscreen_target(false, FullscreenTarget::Monitor("a|0|0|1|1".into())),
            FullscreenTarget::Pointer
        );
        assert_eq!(
            effective_fullscreen_target(true, FullscreenTarget::All),
            FullscreenTarget::All
        );
    }

    #[test]
    fn portal_region_routes_mode_instead_of_always_previewing() {
        // 区域保留 portal 交互选区；录屏与其它误入模式必须报可读错误。
        assert_eq!(
            plan_portal_region(Some(CaptureMode::Region)),
            PortalCapturePlan::InteractiveRegion
        );
        assert_eq!(
            plan_portal_region(Some(CaptureMode::Recording)),
            PortalCapturePlan::Unsupported("error.capture.no_interface")
        );
        assert_eq!(
            plan_portal_region(None),
            PortalCapturePlan::Unsupported("error.capture.platform_no_interface")
        );
        for key in [
            "error.capture.no_interface",
            "error.capture.platform_no_interface",
        ] {
            let text = i18n::t(key);
            assert!(!text.trim().is_empty(), "{key}");
            assert_ne!(text, key, "error key must resolve to readable text");
        }
    }

    #[test]
    fn portal_fullscreen_keeps_monitor_and_all_targets() {
        // 指定屏/整桌面仍走非交互 portal 抓取，不被交互选区替换。
        assert_eq!(
            plan_portal_fullscreen_grab(FullscreenTarget::Monitor("a|0|0|1|1".into())),
            PortalFullscreenGrab::Monitor("a|0|0|1|1".into())
        );
        assert_eq!(
            plan_portal_fullscreen_grab(FullscreenTarget::All),
            PortalFullscreenGrab::All
        );
    }

    #[test]
    fn portal_fullscreen_pointer_errors_instead_of_using_first_monitor() {
        // Wayland/portal 无法探测指针屏：Pointer 不得用 monitors[0] 冒充，
        // 否则多屏 GNOME 的默认全屏热键会抓错屏并显示成功。
        assert_eq!(
            plan_portal_fullscreen_grab(FullscreenTarget::Pointer),
            PortalFullscreenGrab::PointerUnavailable
        );
        let error = portal_pointer_unavailable();
        assert_eq!(error.kind, CaptureErrorKind::Unavailable);
        let text = error.user_message();
        assert!(!text.trim().is_empty());
        assert_ne!(text, "error.linux.wayland_pointer");
        assert!(
            text.to_ascii_lowercase().contains("wayland"),
            "pointer error must name the Wayland limitation: {text}"
        );
    }

    #[test]
    fn portal_region_and_fullscreen_never_write_last_region() {
        // 门户帧没有桌面原点/显示器身份：交互区选从 (0,0) 起，全屏帧也不
        // 代表指针屏。两条路径都不得用伪造几何覆盖已有「上次区域」。
        let monitors = [
            MonitorGeom::from_physical("portal", 0, 0, 1920, 1080, 1.0),
            MonitorGeom::from_physical("portal-right", 1920, 0, 1280, 1024, 1.0),
        ];
        for kind in [
            PortalCaptureKind::InteractiveRegion,
            PortalCaptureKind::Fullscreen,
        ] {
            for monitor in &monitors {
                assert!(
                    portal_last_region(kind, monitor).is_none(),
                    "{kind:?} must not fabricate a last region from portal geometry"
                );
            }
        }
    }

    #[test]
    fn window_capture_workspace_follows_the_window_monitor() {
        // 窗口截图的工作区覆盖层放在窗口所在显示器,而不是指针落点屏。
        let monitors = vec![
            MonitorGeom::from_physical("left", 0, 0, 1920, 1080, 1.0),
            MonitorGeom::from_physical("right", 1920, 0, 1280, 1024, 1.0),
        ];
        let window = |x: i32, y: i32| ListedWindow {
            id: "w1".into(),
            app_name: "Notes".into(),
            title: "Notes".into(),
            pid: 7,
            x,
            y,
            width: 400,
            height: 300,
            monitor_id: String::new(),
            monitor_label: String::new(),
            logical_bounds: None,
            visible: true,
            owner_is_self: false,
        };
        assert_eq!(
            monitor_for_window(&window(2100, 400), &monitors)
                .unwrap()
                .id,
            "right"
        );
        assert_eq!(
            monitor_for_window(&window(100, 100), &monitors).unwrap().id,
            "left"
        );
        // 窗口跨屏时按中心归类;不在任何屏上时不猜。
        assert!(monitor_for_window(&window(-5000, -5000), &monitors).is_none());

        // 异构 DPI 场景按顶原点 logical_bounds 归类，避免 2x 主屏物理宽度覆盖 1x 副屏坐标。
        let mixed = vec![
            MonitorGeom::from_logical("retina", 0, 0, 1440, 900, 2.0),
            MonitorGeom::from_logical("ext-1x", 1440, 0, 1920, 1080, 1.0),
        ];
        let mut ext_win = window(1540, 100);
        ext_win.logical_bounds = Some(crate::capture::geometry::LogicalRect {
            x: 1540.0,
            y: 100.0,
            width: 600.0,
            height: 400.0,
        });
        assert_eq!(monitor_for_window(&ext_win, &mixed).unwrap().id, "ext-1x");
    }

    #[test]
    fn region_window_fullscreen_and_tray_delay_hide_before_capture() {
        for mode in CaptureMode::ALL {
            for delay_ms in [0_u64, 3000] {
                let plan = plan_delay(delay_ms);
                assert!(plan.hide_before_delay);
                assert!(!plan.overlay_during_delay);
                let steps = hide_before_capture_steps(mode, delay_ms);
                let hide = steps
                    .iter()
                    .position(|&step| step == SessionStep::Hide)
                    .expect("hide-before-capture");
                let presented = steps
                    .iter()
                    .position(|&step| step == SessionStep::WaitPresented)
                    .expect("wait presented");
                let pixels = steps
                    .iter()
                    .position(|&step| step == SessionStep::CapturePixels)
                    .expect("capture pixels");
                assert!(hide < presented);
                assert!(presented < pixels);
                if delay_ms > 0 {
                    let delay = steps
                        .iter()
                        .position(|&step| step == SessionStep::DelayWithoutOverlay)
                        .expect("tray delay without overlay");
                    assert!(presented < delay);
                    assert!(delay < pixels);
                }
                match mode {
                    CaptureMode::Region | CaptureMode::Window => {
                        assert_eq!(
                            steps.last().copied(),
                            Some(SessionStep::ShowOverlayOnFreeze)
                        );
                    }
                    CaptureMode::Fullscreen => {
                        assert!(!steps.contains(&SessionStep::ShowOverlayOnFreeze));
                        assert_eq!(steps.last(), Some(&SessionStep::OpenPreview));
                    }
                    // R1:长截图无热键,不进入 `CaptureMode::ALL`。
                    CaptureMode::LongCapture => unreachable!("LongCapture is not a hotkey mode"),
                    // R3:录屏无热键,不进入 `CaptureMode::ALL`。
                    CaptureMode::Recording => unreachable!("Recording is not a hotkey mode"),
                }
            }
        }
    }

    #[test]
    fn region_session_hides_before_pixels_and_draws_overlay_on_freeze() {
        let steps = session_steps(true, 0);
        assert_eq!(
            steps,
            [
                SessionStep::RecordSurfaces,
                SessionStep::Hide,
                SessionStep::WaitPresented,
                SessionStep::CapturePixels,
                SessionStep::ShowOverlayOnFreeze,
            ]
        );
    }

    /// R3:录屏模式的选区走区域壳(冻结帧上覆盖层);普通区域模式的录屏动作
    /// 只由设置开关控制;录屏模式不出现即时标注/取字/静默动作与长截图。
    #[test]
    fn recording_selection_flags_gate_the_action_and_reduce_recording_mode_actions() {
        let off = recording_selection_flags(CaptureMode::Region, false, false);
        assert!(!off.recording);
        assert!(!off.long_capture);
        assert!(off.inline_annotation && off.ocr_entry && off.toolbar_copy && off.toolbar_save);

        let on = recording_selection_flags(CaptureMode::Region, true, true);
        assert!(on.recording);
        assert!(on.long_capture && on.inline_annotation && on.ocr_entry);

        let recording = recording_selection_flags(CaptureMode::Recording, false, true);
        assert!(recording.recording);
        assert!(!recording.long_capture);
        assert!(!recording.inline_annotation);
        assert!(!recording.ocr_entry && !recording.pin_entry);
        assert!(!recording.toolbar_copy && !recording.toolbar_save && !recording.toolbar_pin);

        // R1:长截图模式的裁剪保持不变,且不带录屏入口。
        let long = recording_selection_flags(CaptureMode::LongCapture, true, false);
        assert!(long.long_capture);
        assert!(!long.recording);
        assert!(!long.inline_annotation && !long.ocr_entry);

        // 录屏模式与普通区域模式一样在冻结帧上挂覆盖层。
        let steps = session_steps(true, 0);
        assert_eq!(
            steps.last().copied(),
            Some(SessionStep::ShowOverlayOnFreeze)
        );
        assert!(!CaptureMode::ALL.contains(&CaptureMode::Recording));
    }

    #[test]
    fn format_overflow_rejects_recording_region_without_dropping_it() {
        let too_wide = RegionSelection {
            x: 4,
            y: 6,
            width: 4000,
            height: 100,
        };
        let monitor = crate::capture::geometry::MonitorGeom {
            id: "test".to_string(),
            logical_x: 0,
            logical_y: 0,
            logical_width: 1920,
            logical_height: 1080,
            physical_x: 0,
            physical_y: 0,
            physical_width: 1920,
            physical_height: 1080,
            scale: 1.0,
        };
        let rejected =
            prepare_recording_region(&too_wide, crate::record::RecordFormat::Mp4, &monitor);
        let message = rejected.expect_err("MP4 长边 3840 放不下");
        assert!(!message.is_empty());
        assert_eq!(too_wide.width, 4000, "校验失败不改调用方手里的选区");

        let odd = RegionSelection {
            x: 4,
            y: 6,
            width: 101,
            height: 80,
        };
        let adjusted = prepare_recording_region(&odd, crate::record::RecordFormat::Mp4, &monitor)
            .expect("奇数宽高应收成偶数后通过");
        assert_eq!(adjusted.width, 100);
        assert_eq!(adjusted.height, 80);
        assert_eq!(adjusted.x, odd.x);
        assert_eq!(adjusted.y, odd.y);

        let gif = prepare_recording_region(&odd, crate::record::RecordFormat::Gif, &monitor)
            .expect("gif");
        // R6: native_chrome::plan 统一做偶数对齐，确保就绪态切换格式时捕获尺寸不变且无静默裁切。
        assert_eq!((gif.width, gif.height), (100, 80));

        let full = RegionSelection {
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
        };
        let full_checked =
            prepare_recording_region(&full, crate::record::RecordFormat::Mp4, &monitor)
                .expect("fullscreen must stay uncropped");
        assert_eq!((full_checked.width, full_checked.height), (1920, 1080));
    }

    #[test]
    fn fullscreen_preview_uses_only_the_requested_live_session() {
        let mut session = ActiveSession::new(CaptureMode::Fullscreen, 0, Instant::now());
        let id = session.generation;
        for target in [
            FullscreenTarget::Pointer,
            FullscreenTarget::Monitor("right".into()),
            FullscreenTarget::All,
        ] {
            session.fullscreen_target = target.clone();
            assert_eq!(
                fullscreen_target_for_session(Some(&session), id).unwrap(),
                target
            );
        }
        assert!(fullscreen_target_for_session(None, id).is_err());
        assert!(fullscreen_target_for_session(Some(&session), id + 1).is_err());
        session.cancelled = true;
        assert!(fullscreen_target_for_session(Some(&session), id).is_err());
    }

    #[test]
    fn qr_recognition_opens_preview_instead_of_the_fullscreen_overlay() {
        assert_eq!(recognition_surface(false, true), WorkspaceRoute::Preview);
        assert_eq!(recognition_surface(true, false), WorkspaceRoute::Preview);
        assert_eq!(recognition_surface(true, true), WorkspaceRoute::Preview);
        assert_eq!(recognition_surface(false, false), WorkspaceRoute::Overlay);
    }

    #[test]
    fn cancel_then_occupy_starts_a_new_region_capture() {
        let now = Instant::now();
        let mut slot = Some(ActiveSession::new(CaptureMode::Region, 0, now));
        let generation = slot.as_ref().unwrap().generation;
        assert_eq!(
            begin_decision(slot.as_ref(), now),
            BeginDecision::IgnoreBusy
        );
        assert!(take_cancel_request(&mut slot, Some(generation)).is_some());
        assert!(release_cancelled(&mut slot, generation));
        assert!(slot.is_none());
        assert_eq!(begin_decision(slot.as_ref(), now), BeginDecision::Begin);
        assert!(occupy_session(&mut slot, CaptureMode::Region, 0, now));
        assert!(slot.as_ref().unwrap().busy);
        assert_ne!(slot.as_ref().unwrap().generation, generation);
    }

    #[test]
    fn leftover_cancel_flag_on_idle_session_does_not_block_begin() {
        let now = Instant::now();
        let mut session = ActiveSession::new(CaptureMode::Region, 0, now);
        session.busy = false;
        session.cancelled = true;
        assert_eq!(begin_decision(Some(&session), now), BeginDecision::Begin);
    }

    #[test]
    fn overlapping_busy_capture_is_marked_cancelling() {
        let now = Instant::now();
        let mut slot = Some(ActiveSession::new(CaptureMode::Region, 0, now));
        assert_eq!(
            begin_decision(slot.as_ref(), now + Duration::from_millis(40)),
            BeginDecision::IgnoreBusy
        );
        assert!(take_cancel_request(&mut slot, None).is_some());
        assert!(slot.as_ref().unwrap().cancelled);
        assert_eq!(
            begin_decision(slot.as_ref(), now + Duration::from_millis(40)),
            BeginDecision::WaitForCancelClearance
        );
    }

    #[test]
    fn pending_preview_recognition_flags_are_independent() {
        let mut session = ActiveSession::new(CaptureMode::Region, 0, Instant::now());
        session.busy = false;
        session.pending_ocr = true;
        session.pending_qr = true;
        assert!(session.pending_ocr);
        assert!(session.pending_qr);
        session.pending_ocr = false;
        assert!(!session.pending_ocr);
        assert!(session.pending_qr, "消费取字标记不得清掉二维码标记");
        session.pending_qr = false;
        assert!(!session.pending_qr);
    }

    /// R2:静默动作不再包含取字;壳上的「取字」走工作区覆盖层而不是 Quiet 复制。
    /// 旧前端/旧壳若仍发送 ocr 会被拒绝,不再有先写 PNG 再写文本的路径。
    #[test]
    fn quiet_actions_never_include_text_recognition() {
        assert_eq!(
            serde_json::from_str::<QuietAction>("\"copy\"").expect("copy stays quiet"),
            QuietAction::Copy
        );
        assert_eq!(
            serde_json::from_str::<QuietAction>("\"save\"").expect("save stays quiet"),
            QuietAction::Save
        );
        assert_eq!(
            serde_json::from_str::<QuietAction>("\"pin\"").expect("pin stays quiet"),
            QuietAction::Pin
        );
        assert!(serde_json::from_str::<QuietAction>("\"ocr\"").is_err());
    }

    #[test]
    fn explicit_save_does_not_write_the_quiet_frame_to_the_clipboard() {
        // 回归：操作条「保存」曾经先强制复制再尝试保存，原生壳没有保存入口时
        // 用户只看到剪贴板被改写。只有复制/贴图保留静默复制。
        assert!(quiet_action_copies_clipboard(QuietAction::Copy));
        assert!(quiet_action_copies_clipboard(QuietAction::Pin));
        assert!(!quiet_action_copies_clipboard(QuietAction::Save));
    }

    #[test]
    fn busy_session_ignores_overlapping_capture() {
        let now = Instant::now();
        let mut slot = Some(ActiveSession::new(CaptureMode::Region, 3000, now));
        let started_at = slot.as_ref().unwrap().started_at;
        assert_eq!(
            begin_decision(slot.as_ref(), now + Duration::from_millis(40)),
            BeginDecision::IgnoreBusy
        );
        assert!(!occupy_session(
            &mut slot,
            CaptureMode::Fullscreen,
            0,
            now + Duration::from_millis(40)
        ));
        let session = slot.expect("busy session kept");
        assert!(session.busy);
        assert_eq!(session.mode, CaptureMode::Region);
        assert_eq!(session.delay_ms, 3000);
        assert_eq!(session.started_at, started_at);
    }

    #[test]
    fn idle_or_absent_session_allows_new_capture() {
        let now = Instant::now();
        let mut slot = None;
        assert!(occupy_session(&mut slot, CaptureMode::Window, 0, now));
        assert_eq!(slot.as_ref().unwrap().mode, CaptureMode::Window);

        let mut idle = ActiveSession::new(CaptureMode::Region, 0, now);
        idle.busy = false;
        idle.frame_deadline = Some(now + DEFAULT_FRAME_TTL);
        let mut slot = Some(idle);
        assert!(occupy_session(
            &mut slot,
            CaptureMode::Fullscreen,
            3000,
            now
        ));
        let session = slot.unwrap();
        assert!(session.busy);
        assert_eq!(session.mode, CaptureMode::Fullscreen);
        assert_eq!(session.delay_ms, 3000);
        assert!(session.frame_deadline.is_none());
    }

    #[test]
    fn stale_busy_session_is_reset_so_capture_can_begin() {
        let started = Instant::now();
        let now = started + STALE_SESSION_TIMEOUT + Duration::from_secs(1);
        let mut slot = Some(ActiveSession::new(CaptureMode::Region, 0, started));
        assert_eq!(
            begin_decision(slot.as_ref(), now),
            BeginDecision::ResetStaleThenBegin
        );
        assert!(occupy_session(&mut slot, CaptureMode::Window, 3000, now));
        let session = slot.unwrap();
        assert!(session.busy);
        assert_eq!(session.mode, CaptureMode::Window);
        assert_eq!(session.delay_ms, 3000);
        assert_eq!(session.started_at, now);
    }

    #[test]
    fn cancelling_session_waits_then_releases_and_restores_product_surfaces() {
        let mut session = ActiveSession::new(CaptureMode::Region, 0, Instant::now());
        session.clipboard.commit_success();
        session.file_written = true;
        session.preview_opened = true;
        session.freeze = Some(Frame {
            width: 2,
            height: 2,
            rgba: vec![0; 16],
            scale: 1.0,
        });
        session.hide = HideWait::record(vec![
            RecordedSurface {
                label: "preview".into(),
                kind: SurfaceKind::Preview,
                was_visible: true,
            },
            RecordedSurface {
                label: "settings".into(),
                kind: SurfaceKind::Settings,
                was_visible: true,
            },
            RecordedSurface {
                label: "overlay".into(),
                kind: SurfaceKind::Overlay,
                was_visible: true,
            },
        ]);
        session.hide.request_hide();
        let generation = session.generation;
        let mut slot = Some(session);
        let (cancelled_generation, restore) =
            take_cancel_request(&mut slot, None).expect("had session");
        assert_eq!(cancelled_generation, generation);
        // Cancelling 阶段:会话仍占槽位、不可完成,但恢复清单已就绪。
        let current = slot.as_ref().expect("kept while cleaning");
        assert!(current.is_cancelling());
        assert!(!allows_quiet_finish(current));
        let labels: Vec<_> = restore
            .iter()
            .map(|surface| surface.label.as_str())
            .collect();
        assert_eq!(labels, ["preview", "settings"]);
        // 取消本身不写剪贴板/文件/预览(clean outcome 恒为全 false)。
        let outcome = CancelOutcome::clean();
        assert!(!outcome.clipboard_written);
        assert!(!outcome.file_written);
        assert!(!outcome.preview_opened);
        // 重复受理被忽略;清理完成后才释放,重复释放为 no-op。
        assert!(take_cancel_request(&mut slot, None).is_none());
        assert!(release_cancelled(&mut slot, generation));
        assert!(slot.is_none());
        assert!(!release_cancelled(&mut slot, generation));
    }

    #[test]
    fn cancel_reentry_repeats_five_times_without_losing_the_trigger() {
        // "取消→立即区域截图"连续 5 次:清理窗口内的触发短时等待,清理完成即开始。
        let now = Instant::now();
        let mut slot: Option<ActiveSession> = None;
        for _ in 0..5 {
            assert!(occupy_session(&mut slot, CaptureMode::Region, 0, now));
            let generation = slot.as_ref().unwrap().generation;
            assert_eq!(
                begin_decision(slot.as_ref(), now),
                BeginDecision::IgnoreBusy,
                "进行中的截取仍静默忽略重叠触发"
            );
            let (cancelled, _restore) =
                take_cancel_request(&mut slot, Some(generation)).expect("cancel accepted");
            assert_eq!(cancelled, generation);
            // 清理窗口:新触发等待而不是被吞。
            assert_eq!(
                begin_decision(slot.as_ref(), now + Duration::from_millis(20)),
                BeginDecision::WaitForCancelClearance
            );
            // 清理完成 → 槽位释放 → 下一次触发直接开始。
            assert!(release_cancelled(&mut slot, generation));
            assert_eq!(begin_decision(slot.as_ref(), now), BeginDecision::Begin);
        }
    }

    #[test]
    fn stuck_cancelling_session_is_reset_by_the_watchdog() {
        let now = Instant::now();
        let mut slot = Some(ActiveSession::new(CaptureMode::Region, 0, now));
        take_cancel_request(&mut slot, None).expect("cancel accepted");
        let later = now + STALE_SESSION_TIMEOUT + Duration::from_secs(1);
        assert_eq!(
            begin_decision(slot.as_ref(), later),
            BeginDecision::ResetStaleThenBegin
        );
    }

    #[test]
    fn stale_shell_cancel_and_cleanup_never_touch_the_new_session() {
        let now = Instant::now();
        let mut slot = Some(ActiveSession::new(CaptureMode::Region, 0, now));
        let old_generation = slot.as_ref().unwrap().generation;
        // 看门狗已用新会话替换旧会话。
        let replacement = ActiveSession::new(CaptureMode::Window, 3000, now);
        let new_generation = replacement.generation;
        slot = Some(replacement);
        // 旧壳的取消请求(携带旧代际)被拒绝,新会话不受影响。
        assert!(take_cancel_request(&mut slot, Some(old_generation)).is_none());
        assert!(!slot.as_ref().unwrap().cancelled);
        // 旧清理任务也不能释放新会话。
        assert!(!release_cancelled(&mut slot, old_generation));
        assert!(slot.is_some());
        // 新会话自己的取消可受理,并且只释放它。
        assert!(take_cancel_request(&mut slot, Some(new_generation)).is_some());
        assert!(release_cancelled(&mut slot, new_generation));
        assert!(slot.is_none());
    }

    fn listed_window(id: &str) -> ListedWindow {
        ListedWindow {
            id: id.into(),
            app_name: "Notes".into(),
            title: "Notes".into(),
            pid: 11,
            x: 0,
            y: 0,
            width: 800,
            height: 600,
            monitor_id: "display-1".into(),
            monitor_label: "Display 1".into(),
            logical_bounds: None,
            visible: true,
            owner_is_self: false,
        }
    }

    #[test]
    fn empty_or_wayland_window_list_is_unavailable_not_blank_preview() {
        let empty = windows_for_window_mode(Ok(Vec::new())).unwrap_err();
        assert_eq!(empty.kind, CaptureErrorKind::Unavailable);
        assert_eq!(empty.message, i18n::t(EMPTY_WINDOW_LIST_KEY));
        // 提示必须给出替代路径,而不是只报"没有窗口"(R13 保持明确)。
        assert!(empty.message.contains("区域"));
        assert!(empty.message.contains("全屏"));

        let wayland = windows_for_window_mode(Err(CaptureError::unavailable(
            "error.linux.portal_window_list",
        )))
        .unwrap_err();
        assert_eq!(wayland.kind, CaptureErrorKind::Unavailable);
        assert!(wayland.message.contains("无法列出窗口"));
        assert!(wayland.message.contains("区域"));
        assert!(wayland.message.contains("全屏"));
        assert!(!wayland.message.is_empty());

        let listed = windows_for_window_mode(Ok(vec![listed_window("w1")])).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, "w1");
    }

    #[test]
    fn wayland_web_overlay_reports_reduced_capabilities() {
        // 区域模式 + 无原生壳(Wayland/Linux 网页路径):需要能力说明。
        assert!(overlay_reduced_capabilities(CaptureMode::Region, false));
        // 区域模式 + 原生壳(Windows/macOS/X11):原生能力可用,不展示说明。
        assert!(!overlay_reduced_capabilities(CaptureMode::Region, true));
        // 窗口模式的 Web 覆盖层不提供这些能力,但不得把 Wayland 说明误报给用户。
        assert!(!overlay_reduced_capabilities(CaptureMode::Window, false));
        assert!(!overlay_reduced_capabilities(CaptureMode::Window, true));
        assert!(!overlay_reduced_capabilities(
            CaptureMode::Fullscreen,
            false
        ));
        assert!(!overlay_reduced_capabilities(CaptureMode::Fullscreen, true));
    }

    #[test]
    fn snap_notice_window_only_once_full_silent_unavailable_kept() {
        use std::sync::atomic::{AtomicBool, Ordering};

        use crate::capture::snap::SnapCapability;

        let shown = AtomicBool::new(false);
        let window_only = SnapCapability::WindowOnly {
            reason_key: "error.capture.other",
        };
        // 计划阶段不占名额。文案固定复用现有词条,不采用能力上自带的 reason_key。
        let planned = plan_snap_notice(window_only);
        assert_eq!(planned.immediate, None);
        assert!(planned.after_shell);
        assert!(!shown.load(Ordering::SeqCst));
        assert_eq!(
            claim_window_only_notice(&shown),
            Some("error.capture.snap_control_unavailable")
        );
        assert!(shown.load(Ordering::SeqCst));
        assert_eq!(claim_window_only_notice(&shown), None);

        // Full 不提示,也不占用「每进程一次」的名额。
        let fresh = AtomicBool::new(false);
        let full = plan_snap_notice(SnapCapability::Full);
        assert_eq!(full, SnapNoticePlan::none());
        assert!(!fresh.load(Ordering::SeqCst));
        assert_eq!(
            claim_window_only_notice(&fresh),
            Some("error.capture.snap_control_unavailable")
        );

        // 完全不可用仍每次在壳前提示,且不消耗窗口级的一次名额。
        let unavailable = SnapCapability::Unavailable {
            reason_key: "error.capture.snap_unavailable",
        };
        assert_eq!(
            plan_snap_notice(unavailable),
            SnapNoticePlan {
                immediate: Some("error.capture.snap_unavailable"),
                after_shell: false,
            }
        );
        assert_eq!(
            plan_snap_notice(unavailable),
            SnapNoticePlan {
                immediate: Some("error.capture.snap_unavailable"),
                after_shell: false,
            }
        );
        let untouched = AtomicBool::new(false);
        let _ = plan_snap_notice(unavailable);
        assert!(!untouched.load(Ordering::SeqCst));
        assert_eq!(
            claim_window_only_notice(&untouched),
            Some("error.capture.snap_control_unavailable")
        );
    }

    #[test]
    fn workspace_window_only_notice_uses_surface_and_one_quota() {
        use std::sync::atomic::{AtomicBool, Ordering};

        use crate::capture::snap::SnapCapability;

        let shown = AtomicBool::new(false);
        let window_only = SnapCapability::WindowOnly {
            reason_key: "error.capture.other",
        };
        // 装进覆盖层之前不占名额,文案固定,不用能力上自带的 reason_key。
        assert_eq!(
            window_only_workspace_notice(CaptureMode::Region, true, window_only, &shown),
            Some("error.capture.snap_control_unavailable")
        );
        assert!(!shown.load(Ordering::SeqCst));
        assert_eq!(
            claim_window_only_notice(&shown),
            Some("error.capture.snap_control_unavailable")
        );
        // 工作区已经显示过:不再装进覆盖层,壳后 toast 也不再占一次。
        assert_eq!(
            window_only_workspace_notice(CaptureMode::Region, true, window_only, &shown),
            None
        );
        assert_eq!(claim_window_only_notice(&shown), None);

        let fresh = AtomicBool::new(false);
        assert_eq!(
            window_only_workspace_notice(CaptureMode::Region, true, SnapCapability::Full, &fresh),
            None
        );
        assert_eq!(
            window_only_workspace_notice(
                CaptureMode::Region,
                true,
                SnapCapability::Unavailable {
                    reason_key: "error.capture.snap_unavailable",
                },
                &fresh,
            ),
            None
        );
        // 非原生壳(Wayland 网页路径)继续用能力面板,不走这条一次性说明。
        assert_eq!(
            window_only_workspace_notice(CaptureMode::Region, false, window_only, &fresh),
            None
        );
        assert_eq!(
            window_only_workspace_notice(CaptureMode::Window, true, window_only, &fresh),
            None
        );
        assert_eq!(
            window_only_workspace_notice(CaptureMode::LongCapture, true, window_only, &fresh),
            None
        );
        assert_eq!(
            window_only_workspace_notice(CaptureMode::Recording, true, window_only, &fresh),
            None
        );
        assert!(!fresh.load(Ordering::SeqCst));
        // 结果 toast 之后:壳或全屏覆盖层还在时不占名额。
        assert!(!window_only_toast_visible(true, false));
        assert!(!window_only_toast_visible(false, true));
        assert!(!window_only_toast_visible(true, true));
        assert!(window_only_toast_visible(false, false));
        assert!(!fresh.load(Ordering::SeqCst));
    }

    #[test]
    fn grab_is_blocked_until_hide_wait_commits() {
        let mut wait = HideWait::record(vec![RecordedSurface {
            label: "preview".into(),
            kind: SurfaceKind::Preview,
            was_visible: true,
        }]);
        wait.request_hide();
        assert!(grab_allowed(&wait).is_err());
        wait.commit_presented(true, true).unwrap();
        assert!(grab_allowed(&wait).is_ok());
    }

    fn active_session() -> ActiveSession {
        ActiveSession::new(CaptureMode::Region, 0, Instant::now())
    }

    fn solid_frame(width: u32, height: u32, color: [u8; 4]) -> Frame {
        let mut rgba = Vec::with_capacity((width * height * 4) as usize);
        for _ in 0..width * height {
            rgba.extend_from_slice(&color);
        }
        Frame {
            width,
            height,
            rgba,
            scale: 1.0,
        }
    }

    #[test]
    fn quiet_copy_beautifies_a_frame_copy_when_export_beautify_is_on() {
        let frame = solid_frame(8, 8, [12, 34, 56, 255]);
        let options = crate::beautify::BeautifyOptions {
            preset: "paper".into(),
            padding: 4,
            radius: 0,
            shadow: false,
            ..Default::default()
        };
        let output = quiet_clipboard_frame(&frame, &options).unwrap();
        assert_eq!((frame.width, frame.height), (8, 8));
        assert_eq!(&frame.rgba[0..4], &[12, 34, 56, 255]);
        assert_eq!((output.width, output.height), (16, 16));
        assert_eq!(&output.rgba[0..4], &[0xF4, 0xF1, 0xEA, 255]);
        let last = output.rgba.len() - 4;
        assert_eq!(&output.rgba[last..], &[0xF4, 0xF1, 0xEA, 255]);
        let origin = ((4 * output.width + 4) * 4) as usize;
        assert_eq!(&output.rgba[origin..origin + 4], &[12, 34, 56, 255]);
        let png = encode_png(&output).unwrap();
        let decoded = crate::capture::buffer::decode_png(&png).unwrap();
        assert_eq!((decoded.width, decoded.height), (16, 16));
        assert_eq!(&decoded.rgba[0..4], &[0xF4, 0xF1, 0xEA, 255]);
        assert_eq!(&decoded.rgba[last..], &[0xF4, 0xF1, 0xEA, 255]);
        // 写盘会对保留的原帧美化一次,结果应与剪贴板副本一致;
        // 再对剪贴板帧美化会继续变大,所以保存不能吃这份副本。
        let saved_once = crate::beautify::compose_frame(frame.clone(), true, &options).unwrap();
        assert_eq!(saved_once.rgba, output.rgba);
        let saved_twice = quiet_clipboard_frame(&output, &options).unwrap();
        assert!(saved_twice.width > output.width);
        assert!(saved_twice.height > output.height);
    }

    #[test]
    fn quiet_finish_keeps_frame_with_ttl_and_goes_idle() {
        let mut session = active_session();
        session.freeze = Some(Frame {
            width: 2,
            height: 2,
            rgba: vec![0; 16],
            scale: 1.0,
        });
        let now = Instant::now();
        finish_transition(
            &mut session,
            FinishDisposition::Quiet,
            now,
            DEFAULT_FRAME_TTL,
        );
        assert!(!session.busy);
        assert!(session.preview.is_none());
        assert!(session.freeze.is_some());
        assert_eq!(session.frame_deadline, Some(now + DEFAULT_FRAME_TTL));
        assert!(!frame_expired(
            &session,
            now + DEFAULT_FRAME_TTL - Duration::from_millis(1)
        ));
        assert!(frame_expired(&session, now + DEFAULT_FRAME_TTL));
    }

    #[test]
    fn preview_finish_keeps_frame_without_deadline() {
        let mut session = active_session();
        let now = Instant::now();
        finish_transition(
            &mut session,
            FinishDisposition::Preview,
            now,
            DEFAULT_FRAME_TTL,
        );
        assert!(!session.busy);
        assert!(session.preview_opened);
        assert_eq!(session.frame_deadline, None);
        assert!(!frame_expired(
            &session,
            now + DEFAULT_FRAME_TTL + Duration::from_secs(1)
        ));
    }

    #[test]
    fn quiet_finish_guard_allows_only_active_overlay_session() {
        let mut session = active_session();
        session.freeze = Some(Frame {
            width: 2,
            height: 2,
            rgba: vec![0; 16],
            scale: 1.0,
        });
        // 活动 overlay 会话:允许静默裁剪。
        assert!(allows_quiet_finish(&session));
        // idle-with-frame(静默完成后的 TTL 保留帧):拒绝,防误裁旧帧。
        session.busy = false;
        session.frame_deadline = Some(Instant::now() + DEFAULT_FRAME_TTL);
        assert!(!allows_quiet_finish(&session));
        // 取消中的会话同样拒绝。
        session.busy = true;
        session.cancelled = true;
        assert!(!allows_quiet_finish(&session));
        // 尚未持冻结帧:拒绝。
        session.cancelled = false;
        session.freeze = None;
        assert!(!allows_quiet_finish(&session));
    }

    #[test]
    fn ttl_release_matches_only_idle_quiet_session_deadline() {
        let mut session = active_session();
        let now = Instant::now();
        finish_transition(
            &mut session,
            FinishDisposition::Quiet,
            now,
            Duration::from_millis(50),
        );
        let deadline = session.frame_deadline.expect("quiet sets a deadline");
        assert!(should_release_frame(&session, deadline));
        // A new capture in flight must not be released by a stale cleanup task.
        session.busy = true;
        assert!(!should_release_frame(&session, deadline));
        // A different deadline (a newer quiet finish) is not ours to release.
        session.busy = false;
        assert!(!should_release_frame(
            &session,
            deadline + Duration::from_secs(1)
        ));
        assert!(!should_release_frame(
            &session,
            deadline - Duration::from_secs(1)
        ));
    }

    #[test]
    fn fixed_capture_stays_on_workspace_overlay_and_ignores_finish_settings() {
        let capture = crate::settings::CaptureSettings::default();
        assert_eq!(capture.delay_seconds, 0);
        let hosted = ui::OverlayCapabilities::hosted();
        assert!(hosted.workspace_actions);
        assert_eq!(workspace_route(true), WorkspaceRoute::Overlay);
        assert_eq!(
            workspace_route(hosted.workspace_actions),
            WorkspaceRoute::Overlay
        );
        let saved = serde_json::from_str::<crate::settings::CaptureSettings>(
            r#"{"delaySeconds":3,"autoCopy":true,"finishAction":"preview"}"#,
        )
        .expect("old finish fields are ignored");
        assert_eq!(saved.delay_seconds, 3);
        let quiet = serde_json::from_str::<crate::settings::CaptureSettings>(
            r#"{"delaySeconds":1,"autoCopy":true,"finishAction":"quiet"}"#,
        )
        .expect("old quiet finish is ignored");
        assert_eq!(quiet.delay_seconds, 1);
        assert_eq!(workspace_route(true), WorkspaceRoute::Overlay);
    }

    #[test]
    fn unhosted_workspace_falls_back_to_preview() {
        let unhosted = ui::OverlayCapabilities::unhosted();
        assert!(!unhosted.workspace_actions);
        assert_eq!(
            workspace_route(unhosted.workspace_actions),
            WorkspaceRoute::Preview
        );
        // 挂得上的宿主不走预览回退。
        assert_eq!(workspace_route(false), WorkspaceRoute::Preview);
        assert_eq!(workspace_route(true), WorkspaceRoute::Overlay);
        assert_ne!(workspace_route(true), workspace_route(false));
    }

    #[test]
    fn monitor_local_selection_maps_to_global_physical_region() {
        let monitor = MonitorGeom::from_physical("left", -1920, 0, 1920, 1080, 1.0);
        let selection = RegionSelection {
            x: 10,
            y: 20,
            width: 300,
            height: 200,
        };
        assert_eq!(
            global_region(&monitor, &selection),
            Some(crate::settings::LastRegion {
                x: -1910,
                y: 20,
                width: 300,
                height: 200
            })
        );
        // 0 尺寸选区不产生记录。
        let zero = RegionSelection {
            x: 0,
            y: 0,
            width: 0,
            height: 5,
        };
        assert_eq!(global_region(&monitor, &zero), None);
    }

    #[test]
    fn last_region_crop_stays_inside_target_monitor_frame() {
        let monitor = MonitorGeom::from_physical("right", 1920, 0, 2560, 1440, 2.0);
        let region = crate::settings::LastRegion {
            x: 2000,
            y: 100,
            width: 400,
            height: 300,
        };
        assert_eq!(local_crop(&monitor, &region), Some((80, 100, 400, 300)));

        // 区域完全落在显示器之外:不得产生负坐标,调用方给提示而非越界裁剪。
        let outside = crate::settings::LastRegion {
            x: 0,
            y: 0,
            width: 100,
            height: 100,
        };
        assert_eq!(local_crop(&monitor, &outside), None);

        // 区域超出右/下边缘:同样拒绝(计划阶段已钳制,这里是防御检查)。
        let overflow = crate::settings::LastRegion {
            x: 1920,
            y: 1400,
            width: 5000,
            height: 100,
        };
        assert_eq!(local_crop(&monitor, &overflow), None);
    }

    #[test]
    fn last_region_plan_picks_monitor_with_largest_overlap() {
        let monitors = [
            MonitorGeom::from_physical("left", -1920, 0, 1920, 1080, 1.0),
            MonitorGeom::from_physical("right", 0, 0, 2560, 1440, 1.0),
        ];
        let rects: Vec<crate::settings::LastRegion> = monitors
            .iter()
            .map(|monitor| crate::settings::LastRegion {
                x: monitor.physical_x,
                y: monitor.physical_y,
                width: monitor.physical_width,
                height: monitor.physical_height,
            })
            .collect();
        // 跨屏区域:重叠更大的右屏胜出并裁剪进右屏。
        let straddling = crate::settings::LastRegion {
            x: -300,
            y: 100,
            width: 800,
            height: 400,
        };
        let (index, clamped) = straddling.clamp_to_monitors(&rects).expect("has overlap");
        assert_eq!(index, 1);
        assert_eq!(
            clamped,
            crate::settings::LastRegion {
                x: 0,
                y: 100,
                width: 500,
                height: 400
            }
        );
        assert!(local_crop(&monitors[index], &clamped).is_some());
    }

    #[test]
    fn last_region_toast_messages_are_actionable() {
        assert!(LastRegionPlanError::Missing.toast().contains("上次区域"));
        assert!(LastRegionPlanError::OutOfRange.toast().contains("显示范围"));
    }

    #[test]
    fn crop_selection_translates_inline_annotations_into_crop_coordinates() {
        use crate::annotate::Annotation;
        let width = 100u32;
        let height = 80u32;
        let freeze = Frame {
            width,
            height,
            rgba: vec![10; (width * height * 4) as usize],
            scale: 1.0,
        };
        let selection = RegionSelection {
            x: 20,
            y: 10,
            width: 30,
            height: 20,
        };
        let annotations = vec![Annotation::Rect {
            x: 25.0,
            y: 15.0,
            width: 10.0,
            height: 8.0,
            color: "#e11d48".into(),
            stroke_width: None,
            filled: false,
            dashed: false,
        }];
        let (cropped, translated) =
            crop_selection_with_annotations(&freeze, &selection, &annotations).unwrap();
        assert_eq!((cropped.width, cropped.height), (30, 20));
        match &translated[0] {
            Annotation::Rect { x, y, .. } => assert_eq!((*x, *y), (5.0, 5.0)),
            other => panic!("expected rect, got {other:?}"),
        }
        // 静默完成路径:图元合并进裁剪像素,输出与所见一致。
        let merged = rasterize_lenient(&cropped, &translated);
        assert_eq!((merged.width, merged.height), (30, 20));
        assert_ne!(merged.rgba, cropped.rgba, "annotation must change pixels");
    }

    #[test]
    fn crop_selection_without_annotations_keeps_plain_pixels() {
        let freeze = Frame {
            width: 40,
            height: 30,
            rgba: vec![7; 40 * 30 * 4],
            scale: 1.0,
        };
        let selection = RegionSelection {
            x: 5,
            y: 5,
            width: 10,
            height: 10,
        };
        let (cropped, translated) =
            crop_selection_with_annotations(&freeze, &selection, &[]).unwrap();
        assert!(translated.is_empty());
        assert_eq!(cropped.rgba, vec![7; 10 * 10 * 4]);
    }

    #[test]
    fn preview_context_serializes_camel_case() {
        // R7:「再来一次」入口的判定载荷;前端按 mode==="longcapture" +
        // longCaptureEnabled 判定,字段名固定 camelCase。
        let context = PreviewContext {
            mode: CaptureMode::LongCapture,
            long_capture_enabled: true,
        };
        let value = serde_json::to_value(&context).expect("serialize");
        assert_eq!(value["mode"], serde_json::json!("longcapture"));
        assert_eq!(value["longCaptureEnabled"], serde_json::json!(true));

        let region = PreviewContext {
            mode: CaptureMode::Region,
            long_capture_enabled: true,
        };
        let value = serde_json::to_value(&region).expect("serialize");
        assert_eq!(value["mode"], serde_json::json!("region"));
    }

    #[test]
    fn region_started_scroll_history_mode_is_long() {
        let mut region = Some(ActiveSession::new(CaptureMode::Region, 0, Instant::now()));
        let generation = region.as_ref().unwrap().generation;
        mark_scroll_capture_mode(&mut region, generation);
        let mode = region.as_ref().unwrap().mode;
        assert_eq!(mode, CaptureMode::LongCapture);
        assert_eq!(crate::export::capture_mode_token(mode), "long");

        // 托盘直接以 LongCapture 开始：再标一次仍是 long。
        let mut direct = Some(ActiveSession::new(
            CaptureMode::LongCapture,
            0,
            Instant::now(),
        ));
        let direct_generation = direct.as_ref().unwrap().generation;
        mark_scroll_capture_mode(&mut direct, direct_generation);
        assert_eq!(direct.as_ref().unwrap().mode, CaptureMode::LongCapture);
        assert_eq!(
            crate::export::capture_mode_token(direct.as_ref().unwrap().mode),
            "long"
        );

        // 另一代的区域/窗口会话不被这次滚动完成改写。
        let mut untouched = Some(ActiveSession::new(CaptureMode::Window, 0, Instant::now()));
        mark_scroll_capture_mode(&mut untouched, generation);
        assert_eq!(untouched.as_ref().unwrap().mode, CaptureMode::Window);
        assert_eq!(
            crate::export::capture_mode_token(untouched.as_ref().unwrap().mode),
            "window"
        );
        let ordinary = ActiveSession::new(CaptureMode::Region, 0, Instant::now());
        assert_eq!(ordinary.mode, CaptureMode::Region);
        assert_eq!(crate::export::capture_mode_token(ordinary.mode), "region");

        // 已取消的同一代不进入完成路径，模式保持原样。
        let mut cancelled = Some(ActiveSession::new(CaptureMode::Region, 0, Instant::now()));
        cancelled.as_mut().unwrap().cancelled = true;
        let cancelled_generation = cancelled.as_ref().unwrap().generation;
        mark_scroll_capture_mode(&mut cancelled, cancelled_generation);
        assert_eq!(cancelled.as_ref().unwrap().mode, CaptureMode::Region);

        let mut absent = None;
        mark_scroll_capture_mode(&mut absent, generation);
        assert!(absent.is_none());
    }

    fn pattern_frame(width: u32, height: u32) -> Frame {
        let mut bytes = Vec::with_capacity((width * height * 4) as usize);
        for y in 0..height {
            for x in 0..width {
                bytes.extend_from_slice(&[
                    (x * 7) as u8,
                    (y * 11) as u8,
                    (x * 3 + y * 5) as u8,
                    255,
                ]);
            }
        }
        Frame {
            width,
            height,
            rgba: bytes,
            scale: 1.0,
        }
    }

    fn rect_annotation(x: f64, y: f64, width: f64, height: f64) -> Annotation {
        Annotation::Rect {
            x,
            y,
            width,
            height,
            color: "#e11d48".into(),
            stroke_width: None,
            filled: false,
            dashed: false,
        }
    }

    fn ocr_document() -> OcrDocument {
        OcrDocument {
            spans: vec![crate::ocr::hit::TextSpan {
                text: "甲".into(),
                x: 1.0,
                y: 0.5,
                width: 3.0,
                height: 1.0,
            }],
            full_text: "甲".into(),
        }
    }

    #[test]
    fn preview_rotation_rebases_frame_annotations_and_ocr() {
        let base = pattern_frame(8, 4);
        let mut history = PreviewTransforms::default();
        let annotations = vec![rect_annotation(1.0, 1.0, 2.0, 2.0)];
        let ocr = ocr_document();

        let rotated = history
            .push(
                &base,
                PreviewTransformOp::RotateCw,
                annotations.clone(),
                Some(ocr.clone()),
            )
            .unwrap();
        assert_eq!((rotated.frame.width, rotated.frame.height), (4, 8));
        assert_eq!(rotated.frame.rgba, rotate_frame_cw(&base).rgba);
        assert!(rotated.can_undo && !rotated.can_redo);
        match &rotated.annotations[0] {
            Annotation::Rect {
                x,
                y,
                width,
                height,
                ..
            } => assert_eq!((*x, *y, *width, *height), (4.0 - 1.0 - 2.0, 1.0, 2.0, 2.0)),
            other => panic!("expected rect, got {other:?}"),
        }
        let span = &rotated.ocr.as_ref().unwrap().spans[0];
        // 源帧高 4:span (1, 0.5, 3, 1) → (4 - 0.5 - 1, 1, 1, 3)。
        assert_eq!(
            (span.x, span.y, span.width, span.height),
            (2.5, 1.0, 1.0, 3.0)
        );
        assert_eq!(rotated.ocr.as_ref().unwrap().full_text, "甲");

        // 逆时针把方向转回来:帧、标注与取字都回到基准。
        let back = history
            .push(
                &rotated.frame,
                PreviewTransformOp::RotateCcw,
                rotated.annotations.clone(),
                rotated.ocr.clone(),
            )
            .unwrap();
        assert_eq!(back.frame.rgba, base.rgba);
        assert_eq!(back.annotations, annotations);
        assert_eq!(back.ocr, Some(ocr));
    }

    #[test]
    fn preview_crop_rebases_and_undo_redo_round_trips_steps() {
        let base = pattern_frame(12, 10);
        let mut history = PreviewTransforms::default();
        let first = vec![rect_annotation(0.0, 0.0, 2.0, 2.0)];
        let ocr = ocr_document();

        let rotated = history
            .push(
                &base,
                PreviewTransformOp::RotateCw,
                first.clone(),
                Some(ocr.clone()),
            )
            .unwrap();
        let crop = PreviewCrop {
            x: 1,
            y: 2,
            width: MIN_CROP_EDGE,
            height: MIN_CROP_EDGE,
        };
        let cropped = history
            .push(
                &rotated.frame,
                PreviewTransformOp::Crop(crop),
                rotated.annotations.clone(),
                rotated.ocr.clone(),
            )
            .unwrap();
        assert_eq!(
            (cropped.frame.width, cropped.frame.height),
            (MIN_CROP_EDGE, MIN_CROP_EDGE)
        );
        assert_eq!(
            cropped.frame.rgba,
            crop_rgba(&rotated.frame, 1, 2, MIN_CROP_EDGE, MIN_CROP_EDGE)
                .unwrap()
                .rgba
        );
        assert!(cropped.can_undo && !cropped.can_redo);

        // 撤销裁剪回到旋转后的状态,再撤销回到基准;重做原样重放。
        let undo_crop = history.undo().unwrap();
        assert_eq!(undo_crop.frame.rgba, rotated.frame.rgba);
        assert_eq!(undo_crop.annotations, rotated.annotations);
        assert_eq!(undo_crop.ocr, rotated.ocr);
        assert!(undo_crop.can_undo && undo_crop.can_redo);

        let undo_rotate = history.undo().unwrap();
        assert_eq!(undo_rotate.frame.rgba, base.rgba);
        assert_eq!(undo_rotate.annotations, first);
        assert_eq!(undo_rotate.ocr, Some(ocr.clone()));
        assert!(!undo_rotate.can_undo && undo_rotate.can_redo);

        let redo_rotate = history.redo().unwrap();
        assert_eq!(redo_rotate.frame.rgba, rotated.frame.rgba);
        assert_eq!(redo_rotate.ocr, rotated.ocr);
        let redo_crop = history.redo().unwrap();
        assert_eq!(redo_crop.frame.rgba, cropped.frame.rgba);
        assert_eq!(redo_crop.annotations, cropped.annotations);
        assert!(history.redo().is_err());
        assert!(history.undo().is_ok());
        assert!(history.undo().is_ok());
        assert!(history.undo().is_err());
    }

    #[test]
    fn preview_transforms_new_push_after_undo_drops_redo_branch() {
        let base = pattern_frame(10, 10);
        let mut history = PreviewTransforms::default();
        let rotated = history
            .push(&base, PreviewTransformOp::RotateCw, Vec::new(), None)
            .unwrap();
        let crop = PreviewCrop {
            x: 0,
            y: 0,
            width: MIN_CROP_EDGE,
            height: MIN_CROP_EDGE,
        };
        history
            .push(
                &rotated.frame,
                PreviewTransformOp::Crop(crop),
                Vec::new(),
                None,
            )
            .unwrap();
        assert!(!history.can_redo());
        history.undo().unwrap();
        assert!(history.can_redo());
        // 撤销分支上的新变换丢弃旧 redo,形成新的前进路径。
        let flipped = history
            .push(
                &rotated.frame,
                PreviewTransformOp::RotateCcw,
                Vec::new(),
                None,
            )
            .unwrap();
        assert!(!flipped.can_redo);
        assert_eq!(flipped.frame.rgba, base.rgba);
        assert!(history.redo().is_err());
    }

    #[test]
    fn preview_transforms_caps_history_length_and_preserves_replay_accuracy() {
        let base = pattern_frame(10, 8);
        let mut history = PreviewTransforms::default();
        let mut current = base.clone();
        // 连续旋转 36 次（9 个完整 360° 循环）：超过 32 步上限后自动烘焙最早记录。
        for _ in 0..(PREVIEW_TRANSFORM_LIMIT + 4) {
            let outcome = history
                .push(&current, PreviewTransformOp::RotateCw, Vec::new(), None)
                .unwrap();
            current = outcome.frame;
        }
        assert_eq!(history.entries.len(), PREVIEW_TRANSFORM_LIMIT);
        assert_eq!(history.position, PREVIEW_TRANSFORM_LIMIT);
        // 36 次顺时针 90° 回到原图朝向与像素。
        assert_eq!((current.width, current.height), (base.width, base.height));
        assert_eq!(current.rgba, base.rgba);
        // 仍可撤销完整 32 步且不越界。
        for _ in 0..PREVIEW_TRANSFORM_LIMIT {
            assert!(history.undo().is_ok());
        }
        assert!(!history.can_undo());
        assert!(history.undo().is_err());
    }

    #[test]
    fn preview_transforms_keep_user_edits_between_steps_and_reject_bad_crops() {
        let base = pattern_frame(8, 8);
        let mut history = PreviewTransforms::default();
        let a = vec![rect_annotation(0.0, 0.0, 2.0, 2.0)];
        let first = history
            .push(&base, PreviewTransformOp::RotateCw, a.clone(), None)
            .unwrap();
        // 用户在上一次变换之后新增标注,下一次变换前后的快照都要保留它。
        let mut b = first.annotations.clone();
        b.push(rect_annotation(3.0, 3.0, 2.0, 2.0));
        history
            .push(&first.frame, PreviewTransformOp::RotateCw, b.clone(), None)
            .unwrap();
        let back = history.undo().unwrap();
        assert_eq!(back.annotations, b);
        let back_to_base = history.undo().unwrap();
        assert_eq!(back_to_base.annotations, a);

        // 过小/越界裁剪被拒绝且不写入历史。
        let mut rejecting = PreviewTransforms::default();
        let too_small = rejecting.push(
            &base,
            PreviewTransformOp::Crop(PreviewCrop {
                x: 0,
                y: 0,
                width: MIN_CROP_EDGE - 1,
                height: MIN_CROP_EDGE,
            }),
            Vec::new(),
            None,
        );
        assert!(too_small.is_err());
        assert!(too_small.unwrap_err().message.contains("最小"));
        let out_of_bounds = rejecting.push(
            &base,
            PreviewTransformOp::Crop(PreviewCrop {
                x: 4,
                y: 0,
                width: MIN_CROP_EDGE,
                height: MIN_CROP_EDGE,
            }),
            Vec::new(),
            None,
        );
        assert!(out_of_bounds.is_err());
        assert!(out_of_bounds.unwrap_err().message.contains("超出"));
        assert!(!rejecting.can_undo() && !rejecting.can_redo());

        // 恰好最小边长且贴边的裁剪是合法变换。
        let accepted = rejecting.push(
            &base,
            PreviewTransformOp::Crop(PreviewCrop {
                x: base.width - MIN_CROP_EDGE,
                y: base.height - MIN_CROP_EDGE,
                width: MIN_CROP_EDGE,
                height: MIN_CROP_EDGE,
            }),
            Vec::new(),
            None,
        );
        assert!(accepted.is_ok());
        assert_eq!(
            (
                accepted.as_ref().unwrap().frame.width,
                accepted.as_ref().unwrap().frame.height,
            ),
            (MIN_CROP_EDGE, MIN_CROP_EDGE)
        );
    }

    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    #[test]
    fn workspace_requests_route_region_window_and_recording() {
        use crate::capture::selection::WorkspaceMode;

        let monitor = MonitorGeom::from_physical("main", 100, 50, 1920, 1080, 1.0);
        let frame = Frame {
            width: 1920,
            height: 1080,
            rgba: vec![0; 4],
            scale: 1.0,
        };
        assert_eq!(
            workspace_request_for(&NativeWorkspaceMode::Region, &monitor, &frame).mode,
            WorkspaceMode::Region
        );
        assert_eq!(
            workspace_request_for(&NativeWorkspaceMode::Recording, &monitor, &frame).mode,
            WorkspaceMode::Recording
        );
        let listed = listed_window("w1");
        let request = workspace_request_for(
            &NativeWorkspaceMode::Window(vec![listed.clone()]),
            &monitor,
            &frame,
        );
        assert_eq!(request.mode, WorkspaceMode::Window);
        assert_eq!(request.windows.len(), 1);
        // 平台窗口坐标换算到冻结帧坐标:窗口原点在屏 (100,50),帧内为 (0,0)。
        assert_eq!(request.windows[0].id, "w1");
        let rect = request.windows[0].rect.expect("in-monitor window rect");
        assert_eq!((rect.x, rect.y), (0, 0));
    }

    static GLOBAL_SESSION_TEST_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn cancelled_error_is_not_presented_as_failure() {
        let _guard = GLOBAL_SESSION_TEST_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        set_last_error(&CaptureHost, None);
        // 取消已完成清理,不应再打开错误窗或改写 last_error。
        let error = CaptureError::cancelled();
        assert!(finish_error(&CaptureHost, error).is_ok());
        assert!(last_error(&CaptureHost).is_none());
    }

    #[test]
    fn finish_error_restores_hidden_pins_and_clears_session() {
        let _guard = GLOBAL_SESSION_TEST_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let mut session = ActiveSession::new(CaptureMode::Region, 0, Instant::now());
        session.hide = HideWait::record(vec![RecordedSurface {
            label: ui::SETTINGS.into(),
            kind: SurfaceKind::Settings,
            was_visible: true,
        }]);
        session.hide.request_hide();
        session.hide.commit_presented(true, true).unwrap();
        with_session_mut(&CaptureHost, |slot| *slot = Some(session));
        set_last_error(&CaptureHost, None);

        let (result, commands) = host::record_dispatched_commands_on_current_thread(|| {
            finish_error(&CaptureHost, CaptureError::api("error.capture.read_failed"))
        });
        assert!(result.is_ok());
        assert!(
            commands.iter().any(|cmd| cmd == "PinCaptureHide(false)"),
            "finish_error must restore capture-hidden pins, got {commands:?}"
        );
        assert!(
            commands.iter().any(|cmd| cmd == "Open(Settings)"),
            "finish_error must restore previously visible product surfaces, got {commands:?}"
        );
        assert!(
            commands.iter().any(|cmd| cmd == "Task(..)"),
            "finish_error must wake native UI to present error dialog, got {commands:?}"
        );
        assert!(
            crate::ui::error::take_request().is_some(),
            "finish_error must queue the error payload for the error dialog"
        );
        assert!(!capture_session_present(&CaptureHost));
        assert!(last_error(&CaptureHost).is_some());

        // 清理全局状态以免影响其他测试。
        with_session_mut(&CaptureHost, |slot| *slot = None);
        set_last_error(&CaptureHost, None);
    }

    #[test]
    fn active_session_retry_request_captures_mode_delay_and_last_region() {
        let now = Instant::now();
        let mut session = ActiveSession::new(CaptureMode::Fullscreen, 3000, now);
        session.fullscreen_target = FullscreenTarget::Monitor("display-2".into());
        assert_eq!(
            session.retry_request(),
            super::super::error::RetryRequest::Capture {
                mode: CaptureMode::Fullscreen,
                delay_ms: 3000,
                target: FullscreenTarget::Monitor("display-2".into()),
            }
        );

        session.is_last_region = true;
        assert_eq!(
            session.retry_request(),
            super::super::error::RetryRequest::LastRegion { delay_ms: 3000 }
        );
    }

    #[test]
    fn finish_error_preserves_direct_ocr_flag_for_retry_and_clears_on_reset() {
        let _guard = GLOBAL_SESSION_TEST_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let mut session = ActiveSession::new(CaptureMode::Region, 1500, Instant::now());
        session.direct_ocr = true;
        with_session_mut(&CaptureHost, |slot| *slot = Some(session));
        set_last_error(&CaptureHost, None);

        let _ = finish_error(&CaptureHost, CaptureError::api("error.capture.api"));
        let retry = last_error(&CaptureHost)
            .and_then(|err| err.retry)
            .expect("direct_ocr error carries retry request");
        assert!(retry_should_use_direct_ocr(
            &retry,
            take_last_error_direct_ocr(&CaptureHost)
        ));
        // 消费一次后归零，不污染后续重试。
        assert!(!take_last_error_direct_ocr(&CaptureHost));

        // 即使会话尚未建立（try_begin 阶段失败），fallback_direct_ocr 也能保留 direct_ocr 标记。
        let _ = finish_error_with_direct_ocr(
            &CaptureHost,
            CaptureError::api("error.capture.api"),
            true,
        );
        assert!(retry_should_use_direct_ocr(
            &super::super::error::RetryRequest::Capture {
                mode: CaptureMode::Region,
                delay_ms: 0,
                target: FullscreenTarget::Pointer,
            },
            take_last_error_direct_ocr(&CaptureHost)
        ));

        // 普通区域失败与 LastRegion 重试均不得误触发 direct_ocr。
        let _ = finish_error(&CaptureHost, CaptureError::api("error.capture.api"));
        assert!(!take_last_error_direct_ocr(&CaptureHost));
        assert!(!retry_should_use_direct_ocr(
            &super::super::error::RetryRequest::LastRegion { delay_ms: 0 },
            true
        ));

        // 新抓取清空 last_error 时同步清空 direct_ocr 标记。
        set_last_error_direct_ocr(&CaptureHost, true);
        set_last_error(&CaptureHost, None);
        assert!(!take_last_error_direct_ocr(&CaptureHost));
        let _ = crate::ui::error::take_request();
    }

    #[test]
    fn preview_payload_header_round_trips_carried_annotations() {
        let frame = Frame {
            width: 2,
            height: 1,
            rgba: vec![0u8; 8],
            scale: 2.0,
        };
        let annotations = vec![Annotation::Rect {
            x: 1.0,
            y: 2.0,
            width: 3.0,
            height: 4.0,
            color: crate::annotate::DEFAULT_COLOR.into(),
            stroke_width: None,
            filled: false,
            dashed: false,
        }];
        let metadata = PreviewMetadata {
            annotations: annotations.clone(),
            copy: ui::PreviewCopyState::Copied,
        };
        let payload = metadata.payload(&frame).unwrap();
        let json_len = u32::from_le_bytes(payload.bytes[20..24].try_into().unwrap()) as usize;
        let decoded = super::super::buffer::decode_png(&payload.bytes[24 + json_len..]).unwrap();
        assert_eq!(decoded.rgba, frame.rgba);
        let (carried, copy) = preview_carried(&payload.bytes).expect("header parses");
        assert_eq!(carried, annotations);
        assert_eq!(copy, ui::PreviewCopyState::Copied);

        // 头部不完整或标注长度越界都按“无标注”处理，不越界读取。
        assert!(preview_carried(&payload.bytes[..10]).is_none());
        let mut broken = payload.bytes.clone();
        broken[20..24].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(preview_carried(&broken).is_none());
    }

    #[test]
    fn capture_session_presence_reads_the_slot_without_clearing_it() {
        let runtime = CaptureRuntime::default();
        assert!(!runtime.has_capture_session());
        *lock(&runtime.inner) = Some(ActiveSession::new(
            CaptureMode::LongCapture,
            0,
            Instant::now(),
        ));
        assert!(runtime.has_capture_session());
        assert!(runtime.has_capture_session());
        assert!(lock(&runtime.inner).is_some());
    }

    #[test]
    fn preview_frame_and_file_written_enforce_generation_match() {
        let now = Instant::now();
        let mut session = ActiveSession::new(CaptureMode::Region, 0, now);
        let gen = session.generation;
        session.freeze = Some(Frame {
            width: 2,
            height: 2,
            rgba: vec![99u8; 16],
            scale: 1.0,
        });
        let mut slot = Some(session);

        // 代际不匹配时拒绝取帧与写入标记，防止跨会话污染。
        assert!(preview_frame_from_slot(&mut slot, Some(gen + 1), now).is_err());
        assert!(!mark_file_written_in_slot(&mut slot, Some(gen + 1)));
        assert!(!slot.as_ref().unwrap().file_written);

        // 代际匹配时正常返回帧并置位 file_written。
        let frame = preview_frame_from_slot(&mut slot, Some(gen), now).unwrap();
        assert_eq!((frame.width, frame.height), (2, 2));
        assert!(mark_file_written_in_slot(&mut slot, Some(gen)));
        assert!(slot.as_ref().unwrap().file_written);

        // 会话已清空时安全返回失败/false。
        slot = None;
        assert!(preview_frame_from_slot(&mut slot, Some(gen), now).is_err());
        assert!(!mark_file_written_in_slot(&mut slot, Some(gen)));
    }

    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    #[test]
    fn window_exit_plan_covers_all_six_exits() {
        use super::super::native_overlay::WindowExit;
        assert_eq!(
            plan_window_exit(WindowExit::Preview),
            WindowExitPlan::Preview {
                pending_ocr: false,
                pending_qr: false
            }
        );
        assert_eq!(
            plan_window_exit(WindowExit::Ocr),
            WindowExitPlan::Preview {
                pending_ocr: true,
                pending_qr: false
            }
        );
        assert_eq!(
            plan_window_exit(WindowExit::Qr),
            WindowExitPlan::Preview {
                pending_ocr: false,
                pending_qr: true
            }
        );
        assert_eq!(
            plan_window_exit(WindowExit::Copy),
            WindowExitPlan::Quiet(QuietAction::Copy)
        );
        assert_eq!(
            plan_window_exit(WindowExit::Save),
            WindowExitPlan::Quiet(QuietAction::Save)
        );
        assert_eq!(
            plan_window_exit(WindowExit::Pin),
            WindowExitPlan::Quiet(QuietAction::Pin)
        );
    }

    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    #[test]
    fn lazy_window_load_updates_windows_and_mode_only_for_matching_generation() {
        let now = Instant::now();
        let session = ActiveSession::new(CaptureMode::Region, 0, now);
        let gen = session.generation;
        let mut slot = Some(session);

        // 代际不匹配时不写入。
        assert!(!apply_lazy_windows_to_slot(
            &mut slot,
            gen + 1,
            vec![listed_window("w1")]
        ));
        assert_eq!(slot.as_ref().unwrap().mode, CaptureMode::Region);
        assert!(slot.as_ref().unwrap().windows.is_empty());

        // 代际匹配时同步写回 windows 与 CaptureMode::Window。
        assert!(apply_lazy_windows_to_slot(
            &mut slot,
            gen,
            vec![listed_window("w1")]
        ));
        assert_eq!(slot.as_ref().unwrap().mode, CaptureMode::Window);
        assert_eq!(slot.as_ref().unwrap().windows.len(), 1);
        assert_eq!(slot.as_ref().unwrap().windows[0].id, "w1");
    }

    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    #[test]
    fn window_abort_restore_respects_generation_and_returns_hidden_surfaces() {
        let now = Instant::now();
        let mut session = ActiveSession::new(CaptureMode::Window, 0, now);
        let gen = session.generation;
        session.hide = HideWait::record(vec![RecordedSurface {
            label: ui::SETTINGS.into(),
            kind: SurfaceKind::Settings,
            was_visible: true,
        }]);
        let mut slot = Some(session);

        // 旧代际失败不得误清当前会话。
        assert!(take_window_abort_restore(&mut slot, Some(gen + 99)).is_none());
        assert!(slot.is_some());

        // 匹配代际失败时返回待恢复产品窗并清空会话槽位。
        let restored = take_window_abort_restore(&mut slot, Some(gen)).expect("matching restore");
        assert!(slot.is_none());
        assert_eq!(restored.len(), 1);
        assert_eq!(restored[0].label, ui::SETTINGS);
    }

    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    #[test]
    fn confirm_window_with_dispatches_exits_enforces_generation_and_recovers_on_error() {
        use super::super::native_overlay::{WindowCaptureRequest, WindowExit};
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::Arc;

        let _guard = GLOBAL_SESSION_TEST_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        let seed_ready_window_session = |mode: CaptureMode| -> u64 {
            let mut session = ActiveSession::new(mode, 0, Instant::now());
            session.hide = HideWait::record(vec![RecordedSurface {
                label: ui::HISTORY.into(),
                kind: SurfaceKind::History,
                was_visible: true,
            }]);
            session.hide.request_hide();
            session.hide.commit_presented(true, true).unwrap();
            session.windows = vec![listed_window("win-42")];
            let gen = session.generation;
            with_session_mut(&CaptureHost, |slot| *slot = Some(session));
            gen
        };

        let make_frame = || Frame {
            width: 4,
            height: 4,
            rgba: vec![200u8; 64],
            scale: 2.0,
        };

        // 1. Ocr / Qr / Preview 出口：同步 CaptureMode::Window、透传 include_shadow、设置 pending_ocr/qr。
        for (exit, expect_ocr, expect_qr, shadow) in [
            (WindowExit::Preview, false, false, true),
            (WindowExit::Ocr, true, false, false),
            (WindowExit::Qr, false, true, true),
        ] {
            let gen = seed_ready_window_session(CaptureMode::Region);
            let saw_shadow = Arc::new(AtomicBool::new(!shadow));
            let saw_shadow_cb = Arc::clone(&saw_shadow);
            let frame = make_frame();
            let req = WindowCaptureRequest {
                window_id: "win-42".into(),
                exit,
                include_shadow: shadow,
            };
            rt.block_on(confirm_window_with_grabber(
                &CaptureHost,
                req,
                Some(gen),
                move |id, _, inc_shadow| {
                    assert_eq!(id, "win-42");
                    saw_shadow_cb.store(inc_shadow, Ordering::SeqCst);
                    Ok((frame, platform::CursorOutcome::NotRequested))
                },
            ))
            .unwrap();
            assert_eq!(saw_shadow.load(Ordering::SeqCst), shadow);
            assert_eq!(current_capture_mode(&CaptureHost), Some(CaptureMode::Window));
            assert_eq!(take_pending_preview_ocr(&CaptureHost), expect_ocr);
            assert_eq!(take_pending_preview_qr(&CaptureHost), expect_qr);
        }

        // 2. Pin 静默出口：以 Quiet 形态保留 TTL 帧并切至 Window 模式（不弹出文件对话框）。
        {
            let gen = seed_ready_window_session(CaptureMode::Region);
            let frame = make_frame();
            let req = WindowCaptureRequest {
                window_id: "win-42".into(),
                exit: WindowExit::Pin,
                include_shadow: false,
            };
            rt.block_on(confirm_window_with_grabber(
                &CaptureHost,
                req,
                Some(gen),
                move |_, _, inc_shadow| {
                    assert!(!inc_shadow);
                    Ok((frame, platform::CursorOutcome::NotRequested))
                },
            ))
            .unwrap();
            assert_eq!(current_capture_mode(&CaptureHost), Some(CaptureMode::Window));
            let retained = current_preview_frame(&CaptureHost).expect("retained quiet frame");
            assert_eq!((retained.width, retained.height), (4, 4));
        }

        // 3. 代际不匹配：旧壳结果被丢弃，且不触发抓窗回调。
        {
            let gen = seed_ready_window_session(CaptureMode::Window);
            let grabbed = Arc::new(AtomicBool::new(false));
            let grabbed_cb = Arc::clone(&grabbed);
            let req = WindowCaptureRequest {
                window_id: "win-42".into(),
                exit: WindowExit::Copy,
                include_shadow: true,
            };
            let res = rt.block_on(confirm_window_with_grabber(
                &CaptureHost,
                req,
                Some(gen + 10),
                move |_, _, _| {
                    grabbed_cb.store(true, Ordering::SeqCst);
                    Err(CaptureError::api("error.capture.window_closed"))
                },
            ));
            assert!(res.is_err_and(|e| e.is_cancelled()));
            assert!(!grabbed.load(Ordering::SeqCst));
            assert!(capture_session_present(&CaptureHost));
        }

        // 4. 抓窗失败（如目标窗口已关闭）：清空会话槽位、写入 toast 与 last_error，安全返回 Ok。
        {
            let gen = seed_ready_window_session(CaptureMode::Window);
            let req = WindowCaptureRequest {
                window_id: "win-42".into(),
                exit: WindowExit::Preview,
                include_shadow: true,
            };
            let res = rt.block_on(confirm_window_with_grabber(
                &CaptureHost,
                req,
                Some(gen),
                move |_, _, _| Err(CaptureError::api("error.capture.window_read")),
            ));
            assert!(res.is_ok());
            assert!(
                !capture_session_present(&CaptureHost),
                "failed window capture must clear session slot"
            );
            assert!(ui::toast_message().is_some());
            assert!(last_error(&CaptureHost).is_some());
        }

        // 清理全局状态以免影响其他测试。
        with_session_mut(&CaptureHost, |slot| *slot = None);
        set_last_error(&CaptureHost, None);
    }

    #[test]
    fn adopt_pin_ocr_frame_sets_pending_ocr_without_pin_writeback() {
        let _guard = GLOBAL_SESSION_TEST_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        with_session_mut(&CaptureHost, |slot| *slot = None);
        let frame = Frame {
            width: 8,
            height: 6,
            rgba: vec![200u8; 8 * 6 * 4],
            scale: 1.0,
        };
        adopt_pin_ocr_frame(&CaptureHost, frame).expect("pin OCR frame should be adopted");
        assert!(writeback_target(&CaptureHost).is_none());
        assert!(take_pending_preview_ocr(&CaptureHost));
        assert!(!take_pending_preview_ocr(&CaptureHost));
        with_session_mut(&CaptureHost, |slot| *slot = None);
    }

    #[test]
    fn adopt_history_frame_with_sets_pending_ocr_or_qr() {
        let _guard = GLOBAL_SESSION_TEST_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        with_session_mut(&CaptureHost, |slot| *slot = None);
        let frame = Frame {
            width: 8,
            height: 6,
            rgba: vec![200u8; 8 * 6 * 4],
            scale: 1.0,
        };
        adopt_history_frame_with(&CaptureHost, frame.clone(), true, false)
            .expect("history OCR frame should be adopted");
        assert!(take_pending_preview_ocr(&CaptureHost));
        assert!(!take_pending_preview_qr(&CaptureHost));

        adopt_history_frame_with(&CaptureHost, frame, false, true)
            .expect("history QR frame should be adopted");
        assert!(!take_pending_preview_ocr(&CaptureHost));
        assert!(take_pending_preview_qr(&CaptureHost));
        with_session_mut(&CaptureHost, |slot| *slot = None);
    }

    #[test]
    fn quick_save_quiet_action_does_not_copy_clipboard_and_maps_from_window_exit() {
        assert!(!quiet_action_copies_clipboard(QuietAction::QuickSave));
        assert_eq!(
            plan_window_exit(super::super::native_overlay::WindowExit::QuickSave),
            WindowExitPlan::Quiet(QuietAction::QuickSave)
        );
        assert_eq!(
            serde_json::from_str::<QuietAction>("\"quicksave\"").unwrap(),
            QuietAction::QuickSave
        );
        assert_eq!(
            serde_json::from_str::<QuietAction>("\"quick_save\"").unwrap(),
            QuietAction::QuickSave
        );
    }

    #[test]
    fn hide_product_surfaces_hides_visible_quick_access_overlay() {
        let _guard = GLOBAL_SESSION_TEST_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        with_session_mut(&CaptureHost, |slot| *slot = None);
        let generation = match begin_capture(&CaptureHost, CaptureMode::Region, 0, FullscreenTarget::Pointer) {
            BeginStep::Begun(gen) => gen,
            other => panic!("expected begun session, got {other:?}"),
        };
        crate::host::set_native_window_visible(crate::ui::window::WindowKey::QuickAccess, true);
        let (_, commands) = crate::host::record_dispatched_commands_on_current_thread(|| {
            // Clear visibility immediately after hide is dispatched? hide_product_surfaces waits
            // up to 160ms if QuickAccess stays marked visible in NATIVE_VISIBLE; spawn a quick
            // flipper to simulate the UI thread hiding the window.
            let flipper = std::thread::spawn(|| {
                std::thread::sleep(Duration::from_millis(10));
                crate::host::set_native_window_visible(
                    crate::ui::window::WindowKey::QuickAccess,
                    false,
                );
            });
            let result = hide_product_surfaces(&CaptureHost, generation);
            let _ = flipper.join();
            result.expect("hide_product_surfaces succeeds once QuickAccess hides");
        });
        assert!(
            commands.iter().any(|cmd| cmd == "Close(QuickAccess)"),
            "expected Close(QuickAccess) in {commands:?}"
        );
        assert!(!ui::is_visible(&CaptureHost, ui::QUICK_ACCESS));
        with_session_mut(&CaptureHost, |slot| *slot = None);
    }

    #[test]
    fn preview_auto_flags_skip_auto_copy_and_auto_save_in_recognize_mode() {
        let mut export = crate::settings::ExportSettings {
            auto_copy: true,
            auto_save: true,
            ..Default::default()
        };
        assert_eq!(preview_auto_flags(true, &export), (false, true));
        assert_eq!(preview_auto_flags(false, &export), (true, false));

        export.auto_copy = false;
        assert_eq!(preview_auto_flags(false, &export), (false, false));
    }

    #[test]
    fn preview_annotated_auto_output_bakes_inline_annotations_without_mutating_base() {
        let base = Frame {
            width: 32,
            height: 32,
            scale: 1.0,
            rgba: vec![255u8; 32 * 32 * 4],
        };
        let annotations = vec![Annotation::Rect {
            x: 4.0,
            y: 4.0,
            width: 24.0,
            height: 24.0,
            color: "#ff0000".into(),
            stroke_width: Some(3.0),
            filled: true,
            dashed: false,
        }];
        // 无自动动作或无标注或非 Preview 路径时不做重复栅格化。
        assert!(preview_annotated_auto_output(
            &base,
            &annotations,
            FinishDisposition::Preview,
            false,
            false,
        )
        .is_none());
        assert!(preview_annotated_auto_output(
            &base,
            &[],
            FinishDisposition::Preview,
            true,
            true,
        )
        .is_none());
        assert!(preview_annotated_auto_output(
            &base,
            &annotations,
            FinishDisposition::Quiet,
            true,
            true,
        )
        .is_none());

        // Preview 路径带即时标注且启用自动复制/自动保存时，输出副本应含红色填充像素，底图保持纯白。
        let baked = preview_annotated_auto_output(
            &base,
            &annotations,
            FinishDisposition::Preview,
            false,
            true,
        )
        .expect("annotated preview output should be rasterized");
        let center_idx = (16 * 32 + 16) * 4;
        assert_eq!(
            &baked.rgba[center_idx..center_idx + 4],
            &[255, 0, 0, 255],
            "auto output should contain rasterized inline annotation"
        );
        assert_eq!(
            &base.rgba[center_idx..center_idx + 4],
            &[255, 255, 255, 255],
            "base preview frame must stay unbaked for continued editing"
        );
    }
}
