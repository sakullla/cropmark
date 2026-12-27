//! R3 录制 HUD:紧凑控制条与实时标注层。
//!
//! 组成(两个复用覆盖层窗口类别的无边框置顶窗,视图路由见 `src/main.ts`):
//! - `record-control`:紧凑控制条,显示已录时长、暂停/继续/停止与标注开关;
//!   保存失败保留的待处理录制也在这里重试保存或丢弃(兑现错误文案的重试承诺);
//! - `record-overlay`:覆盖录制区域的标注层。Windows/macOS 上是透明实时浮层,
//!   默认鼠标穿透,进入标注模式才接收输入;Linux 等无合成器能力的环境降级为
//!   「显式绘制模式」:只在标注时显示定格快照、绘制期间暂停录制,并给出本地化说明。
//!
//! 自捕获边界:两个窗口都尝试内容保护(`set_content_protected`:Windows 为
//! WDA_EXCLUDEFROMCAPTURE,macOS 为共享类型 None),让 HUD 不进入录制画面;
//! 不支持该能力的平台把控制条放到录制区域之外,并在绘制期间暂停录制。
//!
//! 生命周期:录制由选区确认启动后,会话层调用 [`open`];停止/保存成功或丢弃后
//! 由 [`close`] 收起;保存失败保留产物并保持控制条打开,提供重试保存与丢弃入口。

use std::sync::{Mutex, MutexGuard};

use base64::{engine::general_purpose::STANDARD, Engine};
use serde::Serialize;

use crate::capture::buffer::{crop_rgba, encode_jpeg, fit_display, resize_rgba};
use crate::capture::geometry::MonitorGeom;
use crate::capture::platform;

use super::{RecordFormat, RecordRegion, RecordingPhase, RecordingStatus};

pub const CONTROL: &str = "record-control";
pub const OVERLAY: &str = "record-overlay";
/// 控制条窗口打开:两个视图据此开始轮询并初始化。
pub const EVENT_OPEN: &str = "record-hud-open";
/// 控制条窗口收起:两个视图停止轮询并清空状态。
pub const EVENT_CLOSE: &str = "record-hud-close";
/// 标注层复位:会话结束或重新开始时清空上一会话的绘制内容,从引擎标注
/// 重新初始化(避免残留标注只显示在覆盖层、不进入新录制)。
pub const EVENT_RESET: &str = "record-hud-reset";
/// 状态广播(标注模式切换等即时变化;时长仍由视图轮询刷新)。
pub const EVENT_STATE: &str = "record-hud-state";

/// 控制条窗口(逻辑像素)。宽度固定,避免时长刷新带动按钮;
/// 高度在紧凑态与展开上限之间跟随内容,换行后的按钮仍在窗口内。
const CONTROL_WIDTH: f64 = 420.0;
const CONTROL_HEIGHT: f64 = 64.0;
const CONTROL_HEIGHT_EXPANDED: f64 = 248.0;
/// 控制条与录制区域/显示器边缘的间距(逻辑像素)。
const CONTROL_MARGIN: f64 = 12.0;
/// 区域边框厚度(逻辑像素)。画在捕获矩形之外,不进入成片。
const BORDER_LOGICAL: f64 = 4.0;
/// 让给控制条的高度:紧凑条、一行说明,再加录制标注那一行。
/// 160 装得下换行后的控制行和 28px 工具行,也留得下 180px 高的显示器让位。
const CONTROL_RESERVED_LOGICAL: f64 = CONTROL_HEIGHT + 40.0 + 56.0;
/// 预览分片读取上限,避免一次 IPC 塞进整段 30 分钟成片。
const PREVIEW_CHUNK_BYTES: usize = 192 * 1024;
const BORDER_LABELS: [&str; 4] = [
    "record-border-top",
    "record-border-right",
    "record-border-bottom",
    "record-border-left",
];
/// 降级绘制快照的长边上限(等比缩放,只决定传输分辨率)。
const SNAPSHOT_MAX_EDGE: u32 = 1280;

/// HUD 能力。`notice_key` 为降级时的本地化说明词条键,完整能力时为 None。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HudCapabilities {
    /// 透明实时标注层(Windows/macOS);false 时走快照式显式绘制。
    pub live_overlay: bool,
    /// 窗口可在穿透与接收输入之间切换。
    pub cursor_passthrough: bool,
    /// 窗口可排除出录制画面/截图。
    pub capture_protection: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notice_key: Option<&'static str>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HudPlatform {
    Windows,
    Macos,
    Linux,
    Other,
}

/// 当前平台。纯函数化便于按平台断言能力与降级路径。
pub fn current_platform() -> HudPlatform {
    if cfg!(target_os = "windows") {
        HudPlatform::Windows
    } else if cfg!(target_os = "macos") {
        HudPlatform::Macos
    } else if cfg!(target_os = "linux") {
        HudPlatform::Linux
    } else {
        HudPlatform::Other
    }
}

pub fn capabilities_for(platform: HudPlatform) -> HudCapabilities {
    match platform {
        HudPlatform::Windows | HudPlatform::Macos => HudCapabilities {
            live_overlay: true,
            cursor_passthrough: true,
            capture_protection: true,
            notice_key: None,
        },
        // 无合成器能力时不承诺透明与捕获排除:紧凑控制条 + 显式绘制模式。
        HudPlatform::Linux | HudPlatform::Other => HudCapabilities {
            live_overlay: false,
            cursor_passthrough: true,
            capture_protection: false,
            notice_key: Some("record.hud.degraded"),
        },
    }
}

fn capabilities() -> HudCapabilities {
    capabilities_for(current_platform())
}

/// 进入/退出标注模式对录制的影响:降级平台在显式绘制期间暂停录制,
/// 退出时只恢复由绘制引起的暂停(用户手动暂停保持不变)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DrawPausePlan {
    pub pause: bool,
    pub resume: bool,
}

pub fn draw_pause_plan(
    live_overlay: bool,
    entering: bool,
    phase: Option<RecordingPhase>,
    paused_for_draw: bool,
) -> DrawPausePlan {
    if live_overlay {
        return DrawPausePlan {
            pause: false,
            resume: false,
        };
    }
    if entering {
        DrawPausePlan {
            pause: phase == Some(RecordingPhase::Recording),
            resume: false,
        }
    } else {
        DrawPausePlan {
            pause: false,
            resume: paused_for_draw,
        }
    }
}

/// HUD 会话上下文:打开时记录的区域与显示器,「重新录制」与降级快照用。
struct HudRuntime {
    region: Option<RecordRegion>,
    monitor: Option<MonitorGeom>,
    interactive: bool,
    paused_for_draw: bool,
    /// 最近一次放置控制条使用的逻辑尺寸;状态里的矩形与窗口一致。
    control_width: f64,
    control_height: f64,
    /// 让出边框/控制条之后真正抓取的矩形。录制中控制条不得再进入它。
    capture: Option<RecordRegion>,
    /// 控制条最近一次的屏幕物理矩形。
    control_screen: Option<ScreenRect>,
    /// 停止后待播放的临时成片。保存前不进入保存目录。
    preview: Option<super::RecordingOutput>,
    /// R4/R5:chrome 最近一次规划采用的确认矩形(与 `capture` 配对)。
    /// 更新区域时优先用它比对,避免与前端状态相位错位。
    confirmed_region: Option<RecordRegion>,
}

static HUD: Mutex<HudRuntime> = Mutex::new(HudRuntime {
    region: None,
    monitor: None,
    interactive: false,
    paused_for_draw: false,
    control_width: CONTROL_WIDTH,
    control_height: CONTROL_HEIGHT,
    capture: None,
    control_screen: None,
    preview: None,
    confirmed_region: None,
});

fn hud_lock() -> MutexGuard<'static, HudRuntime> {
    HUD.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HudRegion {
    /// R4/R5:确认矩形相对录制监视器的原点(物理像素)。前端拖框以此为
    /// 基准计算新确认矩形,并回提 `update_recording_region`。
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
    /// 显示器缩放系数:标注层 `AnnotationFrame.scale` 与录制合成使用的
    /// `Frame.scale` 语义一致,预览线宽/字号等推导尺寸与导出对齐。
    pub scale: f64,
}

/// 待处理(保存失败保留)录制的展示信息;`temp_path` 是重试/丢弃的精确句柄。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingRecordingInfo {
    pub temp_path: String,
    pub file_name: String,
    pub format: RecordFormat,
    pub width: u32,
    pub height: u32,
    pub frame_count: u64,
    pub duration_ms: u64,
    pub auto_stopped: bool,
    pub interrupted: Option<String>,
}

pub fn pending_info(output: &super::RecordingOutput) -> PendingRecordingInfo {
    PendingRecordingInfo {
        temp_path: output.temp_path.to_string_lossy().into_owned(),
        file_name: output
            .temp_path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "cropmark-recording".into()),
        format: output.format,
        width: output.width,
        height: output.height,
        frame_count: output.frame_count,
        duration_ms: output.duration_ms,
        auto_stopped: output.auto_stopped,
        interrupted: output.interrupted.clone(),
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RecordingHudState {
    pub status: Option<RecordingStatus>,
    pub pending: Vec<PendingRecordingInfo>,
    pub capabilities: HudCapabilities,
    /// 标注层当前是否接收输入(标注模式)。
    pub interactive: bool,
    /// 是否有可「重新录制」的区域上下文。
    pub has_context: bool,
    pub region: Option<HudRegion>,
    /// 控制条在标注层坐标系中的矩形(CSS 像素)。无区域上下文时省略。
    /// 区域外放置时坐标可以越出标注层。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub control_frame: Option<HudControlFrame>,
    /// 单次录制上限(毫秒),控制条据此显示 已录/上限。
    pub limit_ms: u64,
    /// 停止后可播放的临时成片。保存前只有这一份,不在保存目录里。
    pub preview: Option<RecordingPreviewInfo>,
    /// 当前格式实际会使用的帧率档(录制中与会话一致)。
    pub fps: u32,
    /// 就绪态直给的格式:状态里尚无 status 时控制条也显示格式徽标。
    /// 与 `settings::current_recording().format` 同步;有 status 时用 status.format。
    pub format: RecordFormat,
}

/// 停止后先播放的成片。`temp_path` 只指向临时文件。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RecordingPreviewInfo {
    pub temp_path: String,
    pub format: RecordFormat,
    pub width: u32,
    pub height: u32,
    pub duration_ms: u64,
    pub fps: u32,
    pub auto_stopped: bool,
}

/// 控制条相对标注层左上角的矩形,单位是 CSS 像素。
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HudControlFrame {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// 停止/保存的结构化结果,驱动控制条的可见收尾。
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum RecordingStopOutcome {
    Saved {
        name: String,
    },
    /// 用户取消保存:录制已按录制入口语义丢弃。
    Discarded,
    /// 重试保存时取消对话框:产物仍保留在待处理列表。
    Cancelled,
    Failed {
        message: String,
        retryable: bool,
    },
    Empty,
    /// 已停止并可以播放,还没有写入保存目录。
    Preview,
}

pub use cropmark_core::record::ScreenRect;

/// 边框和控制条的放置参数,单位是物理像素。
#[derive(Debug, Clone, Copy)]
pub struct ChromeSpec {
    pub control_width: i32,
    pub control_height: i32,
    pub control_margin: i32,
    pub border: i32,
    pub capture_protection: bool,
    pub even: bool,
}

/// 捕获矩形、四条边框和控制条。边框顺序是上、右、下、左。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChromePlan {
    pub capture: RecordRegion,
    pub borders: [Option<ScreenRect>; 4],
    pub control: ScreenRect,
    /// 捕获矩形比确认矩形小,边框或控制条占用了让出的位置。
    pub yielded: bool,
}

fn physical_px(logical: f64, scale: f64) -> i32 {
    let scale = if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    };
    ((logical * scale).round() as i32).max(1)
}

/// 与会话抓帧使用同一套尺寸,避免边框和控制条跟成片错位。
pub fn chrome_spec_for(monitor: &MonitorGeom, format: RecordFormat) -> ChromeSpec {
    let scale = monitor.scale;
    ChromeSpec {
        control_width: physical_px(CONTROL_WIDTH, scale),
        control_height: physical_px(CONTROL_RESERVED_LOGICAL, scale),
        control_margin: physical_px(CONTROL_MARGIN, scale),
        border: physical_px(BORDER_LOGICAL, scale),
        capture_protection: capabilities().capture_protection,
        even: format == RecordFormat::Mp4,
    }
}

pub fn annotation_inset(confirmed: RecordRegion, capture: RecordRegion) -> (i32, i32) {
    (
        capture.x as i32 - confirmed.x as i32,
        capture.y as i32 - confirmed.y as i32,
    )
}

/// 边框画在捕获矩形外面。四边都贴住显示器且没有内容保护时,捕获矩形向内让出边框。
/// 控制条放不下时,从矩形一边让出控制条高度。让出后的尺寸就是成片尺寸。
pub fn plan_recording_chrome(
    region: RecordRegion,
    monitor: &MonitorGeom,
    spec: ChromeSpec,
) -> Option<ChromePlan> {
    let mon_w = i32::try_from(monitor.physical_width).unwrap_or(i32::MAX);
    let mon_h = i32::try_from(monitor.physical_height).unwrap_or(i32::MAX);
    if mon_w <= 0 || mon_h <= 0 {
        return None;
    }
    let mut x = i32::try_from(region.x).ok()?;
    let mut y = i32::try_from(region.y).ok()?;
    let mut w = i32::try_from(region.width).ok()?;
    let mut h = i32::try_from(region.height).ok()?;
    if x < 0
        || y < 0
        || w <= 0
        || h <= 0
        || x.saturating_add(w) > mon_w
        || y.saturating_add(h) > mon_h
    {
        return None;
    }
    let border = spec.border.max(1);
    let margin = spec.control_margin.max(0);
    let control_w = spec.control_width.clamp(1, mon_w);
    let control_h = spec.control_height.max(1);
    let gap = margin.max(border);
    let band = control_h.saturating_add(gap);
    let min_edge = if spec.even { 2 } else { 1 };
    let outside = |x: i32, y: i32, w: i32, h: i32| [x, y, mon_w - (x + w), mon_h - (y + h)];
    let confirmed_space = outside(x, y, w, h);
    let all_flush = confirmed_space.iter().all(|side| *side < border);
    let mut overlap_border = false;
    if all_flush {
        if spec.capture_protection {
            overlap_border = true;
        } else if w < border * 2 + min_edge || h < border * 2 + min_edge {
            return None;
        } else {
            x += border;
            y += border;
            w -= border * 2;
            h -= border * 2;
        }
    }
    let bottom_space = mon_h - (y + h);
    let top_space = y;
    if bottom_space >= band || top_space >= band {
        // 控制条放在捕获矩形外面。
    } else if h >= band + min_edge {
        h -= band;
    } else {
        return None;
    }
    if spec.even {
        let even_w = w & !1;
        let even_h = h & !1;
        if even_w < min_edge || even_h < min_edge {
            return None;
        }
        w = even_w;
        h = even_h;
    }
    if w < min_edge || h < min_edge {
        return None;
    }
    let bottom_space = mon_h - (y + h);
    let top_space = y;
    let control_y = if bottom_space >= control_h + gap {
        y + h + gap
    } else if top_space >= control_h + gap {
        y - control_h - gap
    } else {
        return None;
    };
    let control_x = (x + (w - control_w) / 2).clamp(0, (mon_w - control_w).max(0));
    let control_y = control_y.clamp(0, (mon_h - control_h).max(0));
    let screen = |local_x: i32, local_y: i32, width: i32, height: i32| ScreenRect {
        x: monitor.physical_x.saturating_add(local_x),
        y: monitor.physical_y.saturating_add(local_y),
        width,
        height,
    };
    let capture_screen = screen(x, y, w, h);
    let control = screen(control_x, control_y, control_w, control_h);
    if control.intersects(capture_screen) {
        return None;
    }
    let space = outside(x, y, w, h);
    let mut borders = [None, None, None, None];
    let push = |slot: &mut Option<ScreenRect>, rect: ScreenRect| {
        if rect.width > 0 && rect.height > 0 && !rect.intersects(control) {
            *slot = Some(rect);
        }
    };
    if space[1] >= border {
        push(&mut borders[0], screen(x, y - border, w, border));
    } else if overlap_border {
        push(&mut borders[0], screen(x, y, w, border.min(h)));
    }
    if space[2] >= border {
        push(&mut borders[1], screen(x + w, y, border, h));
    } else if overlap_border {
        push(
            &mut borders[1],
            screen(x + w - border.min(w), y, border.min(w), h),
        );
    }
    if space[3] >= border {
        push(&mut borders[2], screen(x, y + h, w, border));
    } else if overlap_border {
        push(
            &mut borders[2],
            screen(x, y + h - border.min(h), w, border.min(h)),
        );
    }
    if space[0] >= border {
        push(&mut borders[3], screen(x - border, y, border, h));
    } else if overlap_border {
        push(&mut borders[3], screen(x, y, border.min(w), h));
    }
    if !overlap_border
        && borders
            .iter()
            .flatten()
            .any(|border_rect| border_rect.intersects(capture_screen))
    {
        return None;
    }
    let capture = RecordRegion::new(
        u32::try_from(x).unwrap_or(0),
        u32::try_from(y).unwrap_or(0),
        u32::try_from(w).unwrap_or(0),
        u32::try_from(h).unwrap_or(0),
    );
    let yielded = capture.x != region.x
        || capture.y != region.y
        || capture.width != region.width
        || capture.height != region.height;
    Some(ChromePlan {
        capture,
        borders,
        control,
        yielded,
    })
}

fn control_frame_from_screen(
    region: RecordRegion,
    monitor: &MonitorGeom,
    rect: ScreenRect,
) -> HudControlFrame {
    let scale = monitor.scale.max(f64::EPSILON);
    let left = monitor.physical_x + region.x as i32;
    let top = monitor.physical_y + region.y as i32;
    HudControlFrame {
        x: f64::from(rect.x - left) / scale,
        y: f64::from(rect.y - top) / scale,
        width: f64::from(rect.width) / scale,
        height: f64::from(rect.height) / scale,
    }
}

fn preview_info(output: &super::RecordingOutput) -> RecordingPreviewInfo {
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

fn control_window_height(content_height: f64) -> f64 {
    if !content_height.is_finite() {
        return CONTROL_HEIGHT;
    }
    content_height.clamp(CONTROL_HEIGHT, CONTROL_HEIGHT_EXPANDED)
}

/// R4/R5:拖框提交的确认矩形目标(未钳制)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RegionTarget {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

/// 就绪态拖框钳制:确认矩形必须是显示器内有效正尺寸矩形,完全落在显示器内。
/// 宽/高上限取显示器与格式上限(MP4 3840/2160,WebP 16383)的较小者;
/// 下限取编码器最小边(MP4 偶数 2,其余 1)。钳制到边界而不是拒绝,
/// 避免拖到边缘后反弹抖动。
fn clamp_region_target(
    target: RegionTarget,
    monitor: &MonitorGeom,
    format: RecordFormat,
) -> Option<RecordRegion> {
    let mon_w = i32::try_from(monitor.physical_width).ok()?;
    let mon_h = i32::try_from(monitor.physical_height).ok()?;
    let min_edge: i32 = if format == RecordFormat::Mp4 { 2 } else { 1 };
    let (max_w, max_h) = match format {
        RecordFormat::Gif => (mon_w, mon_h),
        RecordFormat::Webp => (mon_w.min(16383), mon_h.min(16383)),
        RecordFormat::Mp4 => (mon_w.min(3840), mon_h.min(2160)),
    };
    let width = target.width.clamp(min_edge, max_w.max(min_edge));
    let height = target.height.clamp(min_edge, max_h.max(min_edge));
    let x = target.x.clamp(0, (mon_w - width).max(0));
    let y = target.y.clamp(0, (mon_h - height).max(0));
    Some(RecordRegion::new(
        u32::try_from(x).ok()?,
        u32::try_from(y).ok()?,
        u32::try_from(width).ok()?,
        u32::try_from(height).ok()?,
    ))
}

/// 控制条逻辑尺寸。宽度保持 [`CONTROL_WIDTH`];高度跟随内容测量值,
/// 不小于紧凑态,也不超过展开上限。非有限测量值回落到紧凑态。
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct ControlSize {
    pub width: f64,
    pub height: f64,
}

pub(crate) fn control_window_size(content_height: f64) -> ControlSize {
    ControlSize {
        width: CONTROL_WIDTH,
        height: control_window_height(content_height),
    }
}

/// 控制条物理坐标:默认贴录制区域底边居中;无捕获排除能力时优先放到区域外
/// (区域下方,放不下则上方),避免控制条进入录制画面。
pub(crate) fn control_origin(
    region: RecordRegion,
    monitor: &MonitorGeom,
    size: ControlSize,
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

/// 控制条在标注层坐标系中的矩形。`prefer_outside` 与 [`control_origin`] 一致时,
/// 全屏或贴住显示器上下沿会落在区域内侧底边。
pub(crate) fn control_frame_in_region(
    region: RecordRegion,
    monitor: &MonitorGeom,
    size: ControlSize,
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

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HudSnapshot {
    pub jpg_base64: String,
    pub width: u32,
    pub height: u32,
}

fn capture_snapshot(region: RecordRegion, monitor: &MonitorGeom) -> Result<HudSnapshot, String> {
    let frame = platform::capture_monitor(monitor).map_err(|error| error.user_message())?;
    let cropped = crop_rgba(&frame, region.x, region.y, region.width, region.height)
        .map_err(|error| error.user_message())?;
    let (width, height) = fit_display(cropped.width, cropped.height, SNAPSHOT_MAX_EDGE);
    let resized = resize_rgba(&cropped, width, height).map_err(|error| error.user_message())?;
    let jpeg = encode_jpeg(&resized, 70).map_err(|error| error.user_message())?;
    Ok(HudSnapshot {
        jpg_base64: STANDARD.encode(jpeg),
        width,
        height,
    })
}
