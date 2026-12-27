//! R1 手动滚动长截图(ADR-5)。
//!
//! 选区壳确认固定物理区域后进入独立滚动会话:后端按约 100ms 周期抓取该
//! 区域,用整段模板的亮度差找唯一垂直位移再拼接。对不上或有两个差不多
//! 的候选时不追加,避免相似文本行被拼错行。
//! Web 控制窗(`index.html?view=scroll`,置顶非模态、位于选区旁)承载状态
//! 提示、方向选择与「完成/取消」。选区壳关闭后 Windows 与 macOS 都留一层
//! 点击穿透、不进抓取的范围框;macOS 还把焦点还给截图前的应用,滚轮才能
//! 滚动框内内容。默认纵向(R5 前行为);横向在控制窗选择,
//! 首个内容变化后锁定。Windows 自动滚动的首个 nudge 推迟到控制窗就绪且
//! 方向选择落定(用户点选或就绪后过了宽限期)之后,避免在用户能选横向之前
//! 就把轴向锁死为纵向。内容未变化连续若干次、匹配失败、滚动过快都给出可
//! 理解的状态提示并允许继续或取消;沿滚动轴的拼接长度设上限,达到上限自动
//! 完成并提示。
//!
//! 控制窗永不与采集区域相交(四侧放不下时改用其他显示器、收缩贴边,仍无
//! 合法位置则明确失败不开会话),并在支持排除抓取的平台(Windows/macOS)
//! 把控制窗从屏幕抓取中排除,避免置顶卡片污染拼接结果。
//!
//! 完成结果走 `session::finish_scroll_frame`(现有预览完成路径,历史与
//! 「上次区域」规则同源);取消、内容未变化、平台不支持三类路径给出提示且
//! 不写剪贴板、历史或磁盘。

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::buffer::{crop_rgba, Frame};
use super::error::CaptureError;
use super::geometry::MonitorGeom;
use super::platform;
use crate::RegionSelection;
use cropmark_imaging::annotate::Annotation;

/// 宿主提供的长截图会话回调，用于隔离 `cropmark-capture` 与顶层 UI/会话层。
pub trait ScrollHost: Send + Sync + 'static {
    fn emit_scroll_status(&self, status: &ScrollStatus);
    fn open_scroll_control(&self, placement: &ControlPlacement) -> Result<(), CaptureError>;
    fn dismiss_scroll_control(&self);
    fn demote_if_idle(&self);
    fn scroll_source(&self, generation: u64) -> Result<(Frame, MonitorGeom), CaptureError>;
    fn host_monitors(&self) -> Vec<MonitorGeom>;
    fn scroll_session_alive(&self, generation: u64) -> bool;
    fn cancel_scroll_session(&self, generation: u64);
    fn finish_scroll_frame(
        &self,
        frame: Frame,
        annotations: Vec<Annotation>,
        region: &RegionSelection,
        generation: u64,
    ) -> Result<(), CaptureError>;
    fn finish_scroll_frame_direct(
        &self,
        frame: Frame,
        annotations: Vec<Annotation>,
        region: &RegionSelection,
        generation: u64,
        action: ScrollFinishAction,
    ) -> Result<(), CaptureError>;
    fn show_toast(&self, message: &str);
    fn show_toast_key(&self, key: &str);
    fn show_toast_key_params(&self, key: &str, params: &[(&str, &str)]);
}

static SCROLL_HOST: RwLock<Option<Arc<dyn ScrollHost>>> = RwLock::new(None);

/// 安装长截图宿主回调实现。
pub fn install_host(host: Arc<dyn ScrollHost>) {
    *SCROLL_HOST
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(host);
}

fn active_host() -> Option<Arc<dyn ScrollHost>> {
    SCROLL_HOST
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
}

#[cfg(windows)]
#[path = "scroll_highlight.rs"]
mod highlight;
#[cfg(target_os = "macos")]
#[path = "scroll_highlight_macos.rs"]
mod highlight;
#[cfg(target_os = "linux")]
#[path = "scroll_highlight_linux.rs"]
mod highlight;

/// 控制窗标签:滚动会话期间唯一,结束后隐藏复用(toast/error 同模式)。
pub const WINDOW: &str = "scroll";

/// 周期抓取间隔。约 100ms,正常滚动时相邻帧仍有大段重叠。
pub(crate) const CAPTURE_INTERVAL: Duration = Duration::from_millis(100);

/// 自动滚动宽限:控制窗就绪后留给用户选方向的时间;超时按当前(默认纵向)
/// 方向开始自动滚动,保持纵向默认体验。
pub(crate) const AUTO_SCROLL_GRACE: Duration = Duration::from_millis(2_000);
/// 前端就绪信号迟迟不到时的兜底:超过该时限按控制窗已就绪处理,避免自动
/// 滚动永久停摆(无前端交互时仍沿用旧的自动滚动行为)。
pub(crate) const AUTO_SCROLL_READY_TIMEOUT: Duration = Duration::from_secs(5);

/// 对齐模板沿滚动轴的最大长度。取区域沿轴长度的 1/3,保证单帧还能识别
/// 超过半屏的位移。
pub(crate) const STRIP_LENGTH: u32 = 48;
/// 条带最多占区域沿轴长度的比例分母。
const STRIP_DIVISOR: u32 = 3;
/// 沿滚动轴的采样步长。调试构建里逐像素对齐会拖过抓取周期。
const SAMPLE_STEP: u32 = 4;
/// 滚动条不参与对齐:它不随内容移动,会把位移判成 0 或判歪。
/// 纵向滚动条在右侧,横向滚动条在底部。
const SCROLLBAR_GUTTER: u32 = 16;
/// 平均绝对亮度差上限(0–255)。超过则该候选不可信。
const MATCH_MAX_MEAN_DIFF: u64 = 18;
/// 最优比次优至少好这么多(平均亮度)才采纳。差一点的候选当成周期纹理,不拼接。
const MATCH_AMBIGUITY_GAP: u64 = 4;
/// 连续对不齐达到该次数后,才改用当前帧做基准(不追加)。一次失手不丢掉锚点。
const RESYNC_AFTER: u32 = 3;
/// 小于这个位移不当作滚动。光标闪一下也会让相邻帧差几个像素。
const MIN_APPEND_DELTA: u32 = 4;
/// 内容未变化连续达到该次数后给出提示(提示不终止会话)。
pub(crate) const UNCHANGED_HINT_AFTER: u32 = 12;
/// 开启「触底自动完成」时，连续无变化达到该次数自动收尾（约 2.5 秒）。
pub(crate) const AUTO_FINISH_UNCHANGED_AFTER: u32 = 25;
/// 连续两帧中判定固定顶/底栏的单线平均亮度差上限。
const STICKY_LINE_TOLERANCE: u64 = 3;
/// 固定栏最小有效厚度（物理像素），避免 1–3px 巧合重合触发误判。
const MIN_STICKY_MARGIN: u32 = 4;
/// 沿滚动轴的拼接长度上限(物理像素):达到后自动完成并提示。
pub(crate) const MAX_STITCH_LENGTH: u32 = 12_000;
/// R2:可回退段数上限。每段多存一帧全选区尺寸锚点(2560×1400 选区约
/// 14MB/帧),上限过大会让长会话内存达 GB 级;只保留最近几步,溢出丢弃
/// 最旧段——回退深度受限是接受取舍,更早的已拼接内容留在图里不再可回退。
const MAX_UNDO_SEGMENTS: usize = 8;
/// 拼接像素总量上限:限制超长区域的内存占用(长度上限随之收紧)。
pub(crate) const MAX_STITCH_PIXELS: u64 = 40_000_000;

/// 控制窗期望逻辑尺寸(含 R5 方向选择一行与开始按钮)。
const CONTROL_WIDTH: f64 = 320.0;
const CONTROL_HEIGHT: f64 = 232.0;
/// 收缩放置允许的最小可用逻辑尺寸(再小则改用其他显示器或明确失败)。
const MIN_CONTROL_WIDTH: f64 = 160.0;
const MIN_CONTROL_HEIGHT: f64 = 80.0;
/// 控制窗与选区之间的间距(逻辑像素)。
const CONTROL_GAP: f64 = 10.0;

// 滚动会话状态机(全局单会话;命令线程只投递请求,会话线程执行清理)。
const STATE_IDLE: u8 = 0;
const STATE_RUNNING: u8 = 1;
const STATE_FINISH: u8 = 2;
const STATE_FINISHING: u8 = 3;
const STATE_CANCEL: u8 = 4;
const STATE_PAUSED: u8 = 5;

/// 长截图完成出口（R7）：默认进入预览，也支持卡片直出复制或一键快速保存。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ScrollFinishAction {
    #[default]
    Preview,
    Copy,
    QuickSave,
}

impl ScrollFinishAction {
    fn as_u8(self) -> u8 {
        match self {
            Self::Preview => 0,
            Self::Copy => 1,
            Self::QuickSave => 2,
        }
    }

    fn from_u8(value: u8) -> Self {
        match value {
            1 => Self::Copy,
            2 => Self::QuickSave,
            _ => Self::Preview,
        }
    }
}

/// 实时拼接预览缩略图的长边上限（物理像素）：轻量降采样，不拖慢拼接主循环。
pub const PREVIEW_MAX_EDGE: u32 = 240;

/// 实时拼接预览缩略图快照。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScrollPreviewThumbnail {
    pub revision: u64,
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

static SCROLL_STATE: AtomicU8 = AtomicU8::new(STATE_IDLE);
static SCROLL_GENERATION: AtomicU64 = AtomicU64::new(0);
static LAST_STATUS: Mutex<Option<ScrollStatus>> = Mutex::new(None);
static LAST_PREVIEW: Mutex<Option<ScrollPreviewThumbnail>> = Mutex::new(None);
static PREVIEW_REVISION: AtomicU64 = AtomicU64::new(0);
static LAST_EMITTED_PREVIEW_REV: AtomicU64 = AtomicU64::new(0);
/// 控制窗请求的滚动轴:会话线程在下一次循环应用到拼接器;首个内容变化后
/// 请求被拒绝(见 `set_scroll_axis`/`Stitcher::set_axis`)。
static SCROLL_AXIS_REQUEST: AtomicU8 = AtomicU8::new(0);
/// 控制窗前端就绪信号:页面挂载并渲染出可交互的方向按钮后置位。Windows
/// 自动滚动在此之前不发送任何 nudge,保证用户能在首个内容变化前选方向。
static SCROLL_CONTROL_READY: AtomicBool = AtomicBool::new(false);
/// 控制窗是否已由用户显式选定方向(默认纵向下用户可能不点任何按钮)。
static SCROLL_AXIS_CHOSEN: AtomicBool = AtomicBool::new(false);
/// 就绪态的开始信号:确认选区后会话进入 `ready` 态,不自动滚动不拼接;
/// 开始按钮(控制卡/范围框触发)、范围框内滚轮推导开始或就绪期内容变化
/// 兜底任一到达后置位,方向随之锁定、Windows 自动 nudge 才开始按宽限
/// 规则发出。
pub(crate) static SCROLL_SESSION_STARTED: AtomicBool = AtomicBool::new(false);
/// R2:控制窗排队的回退次数。命令线程只计数,会话线程在下一轮循环串行
/// 执行 `Stitcher::undo_last_segment`,避免跨线程触碰拼接器。
static SCROLL_UNDO_REQUESTS: AtomicU64 = AtomicU64::new(0);
/// 暂停后继续时请求会话线程用下一帧重置对齐锚点，避免暂停期间手动滚过广告导致错拼。
static SCROLL_RESET_ANCHOR: AtomicBool = AtomicBool::new(false);
/// 自动滚动用户开关（R7）：默认开启（在受限平台自动回退手动滚动）。
static SCROLL_AUTO_ENABLED: AtomicBool = AtomicBool::new(true);
/// 触底自动完成开关（R7）：默认关闭。
static SCROLL_AUTO_FINISH: AtomicBool = AtomicBool::new(false);
/// 本次长截图完成出口（预览 / 直接复制 / 一键快存）。
static SCROLL_FINISH_ACTION: AtomicU8 = AtomicU8::new(0);

/// R5:长截图滚动轴。默认纵向;控制窗在首个内容变化前可切换为横向。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum CaptureAxis {
    #[default]
    Vertical,
    Horizontal,
}

impl CaptureAxis {
    fn as_u8(self) -> u8 {
        match self {
            Self::Vertical => 0,
            Self::Horizontal => 1,
        }
    }

    fn from_u8(value: u8) -> Self {
        if value == 1 {
            Self::Horizontal
        } else {
            Self::Vertical
        }
    }
}

/// 控制窗状态载荷:前端按 `state` 映射词条,`axis` 显示方向与锁定状态,
/// `width`/`height` 为当前拼接结果尺寸(横向时宽度增长),`can_undo`
/// 表示回退栈非空(栈空时前端禁用回退按钮)。
/// `segment_count` 是当前拼接结果的构成段数(初始区域计 1 段):与
/// `appended`(像素数)口径不同,finishing 阶段的「正在拼接 · N 段」用它。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScrollStatus {
    pub state: String,
    pub axis: CaptureAxis,
    pub width: u32,
    pub height: u32,
    /// 已追加的像素数(不含初始区域)。
    pub appended: u32,
    /// 回退段栈非空:至少有一段可回退。
    pub can_undo: bool,
    /// 拼接结果总段数(初始区域 + 已追加段,回退同步扣减)。
    pub segment_count: u32,
}

impl ScrollStatus {
    fn new(
        state: &str,
        axis: CaptureAxis,
        width: u32,
        height: u32,
        appended: u32,
        can_undo: bool,
        segment_count: u32,
    ) -> Self {
        Self {
            state: state.to_string(),
            axis,
            width,
            height,
            appended,
            can_undo,
            segment_count,
        }
    }
}

/// 一次周期抓取的判定结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ScrollTick {
    /// 内容未变化;`hint` 表示连续未变化已达提示阈值。
    Unchanged { hint: bool },
    /// 已追加新内容;`fast` 表示位移超过区域沿轴长度一半(滚动过快提示)。
    Appended { fast: bool },
    /// 条带在当前帧中找不到可靠匹配:给出提示并允许继续/取消。
    NoMatch,
    /// 已达到拼接上限(已追加剩余部分),调用方应自动完成并提示。
    LimitReached,
}

/// 条带长度:不超过 `STRIP_LENGTH` 且不超过区域沿轴长度的 1/3。
pub(crate) fn strip_length(frame_length: u32) -> u32 {
    (frame_length / STRIP_DIVISOR).clamp(1, STRIP_LENGTH)
}

/// 采样/匹配使用的区域长度(纵向为高度,横向为宽度)。
fn axis_length(frame: &Frame, axis: CaptureAxis) -> u32 {
    match axis {
        CaptureAxis::Vertical => frame.height,
        CaptureAxis::Horizontal => frame.width,
    }
}

/// 按另一条轴收紧后的拼接长度上限:纵向由宽度收紧,横向由高度收紧,
/// 两条轴共用同一像素预算。
fn stitch_cap_length(cross: u32) -> u32 {
    let cross = u64::from(cross.max(1));
    let by_pixels = (MAX_STITCH_PIXELS / cross).min(u64::from(MAX_STITCH_LENGTH));
    (by_pixels as u32).max(1)
}

/// 纵向滚动(垂直拼接)的高度上限。
pub fn stitch_cap_height(width: u32) -> u32 {
    stitch_cap_length(width)
}

/// 横向滚动(水平拼接)的宽度上限。
pub fn stitch_cap_width(height: u32) -> u32 {
    stitch_cap_length(height)
}

/// 按轴选择拼接长度上限。
pub(crate) fn stitch_cap(axis: CaptureAxis, initial: &Frame) -> u32 {
    match axis {
        CaptureAxis::Vertical => stitch_cap_height(initial.width),
        CaptureAxis::Horizontal => stitch_cap_width(initial.height),
    }
}

fn luma(px: &[u8]) -> u32 {
    (u32::from(px[0]) * 299 + u32::from(px[1]) * 587 + u32::from(px[2]) * 114) / 1000
}

/// 沿滚动轴逐线按步长采样的亮度。对齐只比较这些样本,避免逐像素拖慢
/// 调试构建。纵向一线 = 一行(跨 x 采样,忽略右侧滚动条);横向一线 =
/// 一列(跨 y 采样,忽略底部滚动条)。
#[derive(Debug, Clone, PartialEq, Eq)]
struct AxisSamples {
    n: usize,
    lines: Vec<u8>,
}

fn axis_samples(frame: &Frame, axis: CaptureAxis) -> AxisSamples {
    let step = SAMPLE_STEP.max(1);
    match axis {
        CaptureAxis::Vertical => {
            let gutter = if frame.width > SCROLLBAR_GUTTER + 8 {
                SCROLLBAR_GUTTER
            } else {
                0
            };
            let usable = frame.width - gutter;
            let n = usable.div_ceil(step).max(1) as usize;
            let mut lines = vec![0u8; frame.height as usize * n];
            let stride = frame.width as usize * 4;
            for y in 0..frame.height as usize {
                let src = y * stride;
                let dest = y * n;
                let mut i = 0usize;
                let mut x = 0u32;
                while x < usable && i < n {
                    let p = src + x as usize * 4;
                    lines[dest + i] = luma(&frame.rgba[p..p + 4]) as u8;
                    i += 1;
                    x += step;
                }
            }
            AxisSamples { n, lines }
        }
        CaptureAxis::Horizontal => {
            let gutter = if frame.height > SCROLLBAR_GUTTER + 8 {
                SCROLLBAR_GUTTER
            } else {
                0
            };
            let usable = frame.height - gutter;
            let n = usable.div_ceil(step).max(1) as usize;
            let mut lines = vec![0u8; frame.width as usize * n];
            let stride = frame.width as usize * 4;
            for x in 0..frame.width as usize {
                let dest = x * n;
                let mut i = 0usize;
                let mut y = 0u32;
                while y < usable && i < n {
                    let p = y as usize * stride + x * 4;
                    lines[dest + i] = luma(&frame.rgba[p..p + 4]) as u8;
                    i += 1;
                    y += step;
                }
            }
            AxisSamples { n, lines }
        }
    }
}

fn band_mean(
    prev: &AxisSamples,
    next: &AxisSamples,
    prev_line: u32,
    next_line: u32,
    lines: u32,
) -> u64 {
    let n = prev.n;
    let mut sum = 0u64;
    for dl in 0..lines as usize {
        let a = (prev_line as usize + dl) * n;
        let b = (next_line as usize + dl) * n;
        for i in 0..n {
            sum += u64::from(prev.lines[a + i].abs_diff(next.lines[b + i]));
        }
    }
    let count = (lines as u64) * (n as u64);
    sum / count.max(1)
}

/// 次优是否和最优拉开了差距。紧挨着的 ±2px 算同一处谷底,不拿来比。
fn match_is_distinct(costs: &[u64], best_at: usize) -> bool {
    let best = costs[best_at];
    let mut second = u64::MAX;
    for (index, cost) in costs.iter().enumerate() {
        if index.abs_diff(best_at) <= 2 {
            continue;
        }
        second = second.min(*cost);
    }
    if second == u64::MAX {
        return true;
    }
    let gap = second.saturating_sub(best);
    gap >= MATCH_AMBIGUITY_GAP || (second > best && gap.saturating_mul(4) >= best.max(1))
}

/// 单线平均绝对亮度差（用于连续帧差分识别固定顶/底栏）。
fn line_mean_diff(prev: &AxisSamples, next: &AxisSamples, line: u32) -> u64 {
    let n = prev.n;
    let offset = line as usize * n;
    let mut sum = 0u64;
    for i in 0..n {
        sum += u64::from(prev.lines[offset + i].abs_diff(next.lines[offset + i]));
    }
    sum / (n as u64).max(1)
}

/// 连续帧差分自适应识别沿滚动轴两端的固定悬浮栏（Sticky Header / Footer，
/// 横向为固定左/右侧边栏）。
///
/// - 若整帧静止（全部行差均在容差内），返回 `(0, 0)` 交给常规静止判定；
/// - 仅当中间动态区存在明显滚动变化且保留足够对齐宽度时，返回 `(sticky_start, sticky_end)`。
fn detect_sticky_margins(
    prev: &AxisSamples,
    next: &AxisSamples,
    length: u32,
) -> (u32, u32) {
    if length < 16 || prev.n == 0 || prev.n != next.n {
        return (0, 0);
    }
    let mut diffs = Vec::with_capacity(length as usize);
    for line in 0..length {
        diffs.push(line_mean_diff(prev, next, line));
    }
    let mut start = 0u32;
    while start < length && diffs[start as usize] <= STICKY_LINE_TOLERANCE {
        start += 1;
    }
    if start == length {
        return (0, 0);
    }
    let mut end = 0u32;
    while end < length.saturating_sub(start)
        && diffs[(length - 1 - end) as usize] <= STICKY_LINE_TOLERANCE
    {
        end += 1;
    }
    let sticky_start = if start >= MIN_STICKY_MARGIN { start } else { 0 };
    let sticky_end = if end >= MIN_STICKY_MARGIN { end } else { 0 };
    if sticky_start == 0 && sticky_end == 0 {
        return (0, 0);
    }
    let max_combined = (length * 65) / 100;
    let min_dynamic = (length / 4).max(16).min(length);
    if sticky_start.saturating_add(sticky_end) > max_combined
        || length.saturating_sub(sticky_start + sticky_end) < min_dynamic
    {
        return (0, 0);
    }
    let dyn_start = sticky_start as usize;
    let dyn_end = (length - sticky_end) as usize;
    let dyn_sum: u64 = diffs[dyn_start..dyn_end].iter().copied().sum();
    let dyn_mean = dyn_sum / (dyn_end - dyn_start).max(1) as u64;
    if dyn_mean <= STICKY_LINE_TOLERANCE {
        return (0, 0);
    }
    (sticky_start, sticky_end)
}

/// 在指定动态区 `[range_start, range_end)` 内匹配模板条带，返回沿轴位移 `delta`。
fn match_delta_in_range(
    prev_samples: &AxisSamples,
    next_samples: &AxisSamples,
    range_start: u32,
    range_end: u32,
) -> Option<u32> {
    let span = range_end.saturating_sub(range_start);
    if span < 2 {
        return None;
    }
    let template = strip_length(span);
    let strip_start = range_end - template;
    let search_count = strip_start.saturating_sub(range_start) as usize + 1;
    let mut costs = Vec::with_capacity(search_count);
    for candidate in range_start..=strip_start {
        costs.push(band_mean(
            prev_samples,
            next_samples,
            strip_start,
            candidate,
            template,
        ));
    }
    let zero_at = costs.len() - 1;
    let zero = costs[zero_at];
    let mut best_at = 0usize;
    let mut best = u64::MAX;
    for (index, cost) in costs.iter().enumerate() {
        if *cost < best {
            best = *cost;
            best_at = index;
        }
    }
    if zero <= MATCH_MAX_MEAN_DIFF && best + MATCH_AMBIGUITY_GAP >= zero {
        return Some(0);
    }
    if best > MATCH_MAX_MEAN_DIFF || !match_is_distinct(&costs, best_at) {
        return None;
    }
    let matched_pos = range_start + best_at as u32;
    Some(strip_start.saturating_sub(matched_pos))
}

/// 自适应条带匹配结果：位移与检测到的尾部固定栏厚度。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct StripMatch {
    pub delta: u32,
    pub sticky_end: u32,
}

/// 带固定顶/底栏抗干扰能力的条带匹配（R7）。
pub(crate) fn match_strip_adaptive(
    prev: &Frame,
    next: &Frame,
    axis: CaptureAxis,
) -> Option<StripMatch> {
    if prev.width == 0 || prev.height == 0 || next.width != prev.width || next.height != prev.height
    {
        return None;
    }
    let prev_length = axis_length(prev, axis);
    if prev_length < 2 {
        return None;
    }
    let prev_samples = axis_samples(prev, axis);
    let next_samples = axis_samples(next, axis);
    let (sticky_start, sticky_end) = detect_sticky_margins(&prev_samples, &next_samples, prev_length);
    if sticky_start > 0 || sticky_end > 0 {
        if let Some(delta) = match_delta_in_range(
            &prev_samples,
            &next_samples,
            sticky_start,
            prev_length - sticky_end,
        ) {
            if delta > 0 {
                return Some(StripMatch { delta, sticky_end });
            }
        }
    }
    match_delta_in_range(&prev_samples, &next_samples, 0, prev_length).map(|delta| StripMatch {
        delta,
        sticky_end: 0,
    })
}

/// 在 `next` 中寻找 `prev` 末尾模板(纵向为底部条带、横向为右侧条带)的
/// 位置(只允许向滚动方向移动,即只支持向右/向下滚动):返回模板沿滚动轴
/// 的起点。没有足够好、且唯一的候选时返回 None,调用方不得按猜测的位移
/// 拼接。
///
/// 纯色或静止画面的零位移已经够好、又没有明显更优的别的位移时,直接判为
/// 没滚动。相似文本行会在多个位移上得到接近的分数,这种情况拒绝拼接。
#[cfg(test)]
pub(crate) fn match_strip_offset(prev: &Frame, next: &Frame, axis: CaptureAxis) -> Option<u32> {
    if prev.width == 0 || prev.height == 0 || next.width != prev.width || next.height != prev.height
    {
        return None;
    }
    let prev_length = axis_length(prev, axis);
    if prev_length < 2 {
        return None;
    }
    let template = strip_length(prev_length);
    let strip_start = prev_length - template;
    let matched = match_strip_adaptive(prev, next, axis)?;
    Some(strip_start.saturating_sub(matched.delta))
}

/// 横向 O(1) 分段列块（R7）：每段只存自身宽度列，追加与回退均不拷贝已拼接整图；
/// `width` 为有效列宽（`<= stride_width`），支持 O(1) 裁剪固定右栏尾宽。
#[derive(Debug, Clone)]
struct HorizontalChunk {
    width: u32,
    stride_width: u32,
    rgba: Vec<u8>,
}

impl HorizontalChunk {
    fn from_frame_columns(frame: &Frame, start_x: u32, width: u32) -> Self {
        let height = frame.height as usize;
        let frame_stride = frame.width as usize * 4;
        let chunk_stride = width as usize * 4;
        let mut rgba = vec![0u8; chunk_stride * height];
        for y in 0..height {
            let src = y * frame_stride + start_x as usize * 4;
            let dst = y * chunk_stride;
            rgba[dst..dst + chunk_stride].copy_from_slice(&frame.rgba[src..src + chunk_stride]);
        }
        Self {
            width,
            stride_width: width,
            rgba,
        }
    }
}

/// R2 回退段:一次 append 的像素量、固定尾栏元数据与追加前的锚帧。
#[derive(Debug)]
struct Segment {
    amount: u32,
    sticky_end: u32,
    /// 横向模式下回退前被裁剪的 `(chunk_index, trimmed_width)` 列表与旧固定右栏，
    /// 保证当固定右栏跨多个小列块变宽时仍维持总宽度不变量并支持精确回滚。
    horiz_trimmed: Vec<(usize, u32)>,
    horiz_prev_tail: Option<HorizontalChunk>,
    anchor: Frame,
}

/// 垂直/横向拼接器:持有初始区域与最近一帧,按位移追加新内容。
/// - 纵向直接向 `rgba` 尾部追加新行（O(amount * W)）；
/// - 横向以列块序列 `horiz_chunks` O(1) 追加/回退，最终 `into_frame` 单遍组装。
pub(crate) struct Stitcher {
    axis: CaptureAxis,
    width: u32,
    scale: f64,
    rgba: Vec<u8>,
    horiz_chunks: Vec<HorizontalChunk>,
    horiz_sticky_tail: Option<HorizontalChunk>,
    height: u32,
    prev: Frame,
    /// per-append 回退栈(锚帧按追加前快照入栈;上限 `MAX_UNDO_SEGMENTS`)。
    segments: Vec<Segment>,
    /// 沿滚动轴的拼接长度上限(纵向 = 高度,横向 = 宽度)。
    cap_length: u32,
    appended: u32,
    /// 当前拼接结果的构成段数:初始区域计 1,每次追加 +1、回退 -1。
    /// 与回退栈独立维护——栈有 `MAX_UNDO_SEGMENTS` 上限会丢最旧段,
    /// 段数不能拿栈长推(否则超过上限后 finishing 的「N 段」会少报)。
    strips: u32,
    unchanged_ticks: u32,
    no_match_ticks: u32,
    scrolled: bool,
    limit_reached: bool,
}

impl Stitcher {
    pub(crate) fn new(initial: Frame, axis: CaptureAxis, cap_length: u32) -> Self {
        let width = initial.width;
        let scale = initial.scale;
        let height = initial.height;
        let (rgba, horiz_chunks) = match axis {
            CaptureAxis::Vertical => (initial.rgba.clone(), Vec::new()),
            CaptureAxis::Horizontal => (
                Vec::new(),
                vec![HorizontalChunk {
                    width,
                    stride_width: width,
                    rgba: initial.rgba.clone(),
                }],
            ),
        };
        Self {
            axis,
            width,
            scale,
            rgba,
            horiz_chunks,
            horiz_sticky_tail: None,
            height,
            prev: initial,
            cap_length: cap_length.max(1),
            segments: Vec::new(),
            appended: 0,
            strips: 1,
            unchanged_ticks: 0,
            no_match_ticks: 0,
            scrolled: false,
            limit_reached: false,
        }
    }

    pub(crate) fn height(&self) -> u32 {
        self.height
    }

    pub(crate) fn width(&self) -> u32 {
        self.width
    }

    pub(crate) fn axis(&self) -> CaptureAxis {
        self.axis
    }

    /// 沿滚动轴的当前拼接长度。
    fn axis_length(&self) -> u32 {
        match self.axis {
            CaptureAxis::Vertical => self.height,
            CaptureAxis::Horizontal => self.width,
        }
    }

    /// 切换滚动轴:只在还没有任何内容拼入时允许(首个内容变化后锁定);
    /// 成功时按新轴重算长度上限(纵横两轴共用同一像素预算)。会话层的
    /// 开始信号门在 `set_scroll_axis`,这里保持帧级守卫作为最后防线。
    pub(crate) fn set_axis(&mut self, axis: CaptureAxis) -> bool {
        if self.axis == axis {
            return true;
        }
        if self.appended != 0 || self.scrolled {
            return false;
        }
        self.axis = axis;
        self.cap_length = stitch_cap(axis, &self.prev);
        match axis {
            CaptureAxis::Vertical => {
                self.rgba = self.prev.rgba.clone();
                self.horiz_chunks.clear();
                self.horiz_sticky_tail = None;
            }
            CaptureAxis::Horizontal => {
                self.rgba.clear();
                self.horiz_chunks = vec![HorizontalChunk {
                    width: self.prev.width,
                    stride_width: self.prev.width,
                    rgba: self.prev.rgba.clone(),
                }];
                self.horiz_sticky_tail = None;
            }
        }
        true
    }

    /// 暂停恢复时重置对齐锚点（R7）：以恢复瞬间的新帧作为下一轮拼接起点，
    /// 不追加像素、不破坏既有回退栈，确保暂停期间滚过弹窗或广告后无缝续接。
    pub(crate) fn reset_anchor(&mut self, frame: Frame) {
        if frame.width == self.prev.width && frame.height == self.prev.height {
            self.prev = frame;
        }
        self.unchanged_ticks = 0;
        self.no_match_ticks = 0;
    }

    pub(crate) fn unchanged_ticks(&self) -> u32 {
        self.unchanged_ticks
    }

    pub(crate) fn appended(&self) -> u32 {
        self.appended
    }

    /// 当前拼接结果的构成段数(初始区域 + 已追加段,回退同步扣减)。
    pub(crate) fn segment_count(&self) -> u32 {
        self.strips
    }

    /// 是否产生过滚动内容;为假时完成按钮按「内容未变化」路径处理(无输出)。
    pub(crate) fn scrolled(&self) -> bool {
        self.scrolled
    }

    pub(crate) fn limit_reached(&self) -> bool {
        self.limit_reached
    }

    /// 回退段栈非空(首帧不在栈里,天然不可回退)。
    pub(crate) fn can_undo(&self) -> bool {
        !self.segments.is_empty()
    }

    /// 当前对齐锚帧(就绪期兜底用它判断内容是否已变化,不消费帧)。
    pub(crate) fn anchor(&self) -> &Frame {
        &self.prev
    }

    /// 处理一帧新抓取的区域画面。
    pub(crate) fn tick(&mut self, next: Frame) -> ScrollTick {
        if self.axis_length() >= self.cap_length {
            self.limit_reached = true;
            return ScrollTick::LimitReached;
        }
        let prev_length = axis_length(&self.prev, self.axis);
        let Some(matched) = match_strip_adaptive(&self.prev, &next, self.axis) else {
            // 对不齐时先留着上一帧。用户放慢后仍能接上;连续失败才改锚点,不把错行写进去。
            self.no_match_ticks += 1;
            if self.no_match_ticks >= RESYNC_AFTER {
                self.prev = next;
                self.no_match_ticks = 0;
            }
            return ScrollTick::NoMatch;
        };
        self.no_match_ticks = 0;
        let delta = matched.delta;
        // 1–3px 多半是光标闪烁或抓屏抖动。记成一段会把「段数」打到几百，图也会错行。
        if delta < MIN_APPEND_DELTA {
            self.unchanged_ticks += 1;
            if delta == 0 {
                self.prev = next;
            }
            return ScrollTick::Unchanged {
                hint: self.unchanged_ticks >= UNCHANGED_HINT_AFTER,
            };
        }
        self.unchanged_ticks = 0;
        self.scrolled = true;
        let remaining = self.cap_length.saturating_sub(self.axis_length());
        let append = delta.min(remaining);
        let sticky_end = matched
            .sticky_end
            .min(prev_length.saturating_sub(append))
            .min(self.axis_length());
        if self.segments.len() >= MAX_UNDO_SEGMENTS {
            // 栈满丢弃最旧段:回退深度受限,更早已拼接的内容留在图里。
            self.segments.remove(0);
        }
        self.strips += 1;
        let (horiz_trimmed, horiz_prev_tail) = self.append_axis(&next, append, sticky_end);
        let fast = delta > prev_length / 2;
        // 上一帧此后只供撤销使用,直接转移所有权,不逐段复制整幅选区。
        self.segments.push(Segment {
            amount: append,
            sticky_end,
            horiz_trimmed,
            horiz_prev_tail,
            anchor: std::mem::replace(&mut self.prev, next),
        });
        if append < delta || self.axis_length() >= self.cap_length {
            self.limit_reached = true;
            return ScrollTick::LimitReached;
        }
        ScrollTick::Appended { fast }
    }

    /// 沿滚动轴追加 `next` 新增的 `amount` 像素（若检测到尾部固定栏 `sticky_end`，
    /// 则覆盖替换尾部固定栏并把新内容插在固定栏之前，避免重复拼接固定底/右栏）。
    fn append_axis(
        &mut self,
        next: &Frame,
        amount: u32,
        sticky_end: u32,
    ) -> (Vec<(usize, u32)>, Option<HorizontalChunk>) {
        if amount == 0 {
            return (Vec::new(), None);
        }
        let result = match self.axis {
            CaptureAxis::Vertical => {
                let stride = self.width as usize * 4;
                if sticky_end > 0 {
                    let drop_bytes = sticky_end as usize * stride;
                    if self.rgba.len() >= drop_bytes {
                        self.rgba.truncate(self.rgba.len() - drop_bytes);
                    }
                    let take_rows = (amount + sticky_end) as usize;
                    let start = (next.height as usize - take_rows) * stride;
                    self.rgba
                        .extend_from_slice(&next.rgba[start..start + take_rows * stride]);
                } else {
                    let start = (next.height - amount) as usize * stride;
                    self.rgba
                        .extend_from_slice(&next.rgba[start..start + amount as usize * stride]);
                }
                self.height += amount;
                (Vec::new(), None)
            }
            CaptureAxis::Horizontal => {
                let sticky_end = sticky_end.min(self.width);
                let prev_tail = self.horiz_sticky_tail.take();
                let mut trimmed = Vec::new();
                let prev_tail_w = prev_tail.as_ref().map_or(0, |tail| tail.width);
                if sticky_end > 0 {
                    // 首次出现或固定右栏变宽时，从末尾列块起向前迭代裁剪差值列，
                    // 严格维持 `sum(horiz_chunks.width) + horiz_sticky_tail.width == self.width`。
                    if sticky_end > prev_tail_w {
                        let mut remaining = sticky_end - prev_tail_w;
                        for (idx, chunk) in self.horiz_chunks.iter_mut().enumerate().rev() {
                            if remaining == 0 {
                                break;
                            }
                            if chunk.width == 0 {
                                continue;
                            }
                            let trim = remaining.min(chunk.width);
                            chunk.width -= trim;
                            remaining -= trim;
                            trimmed.push((idx, trim));
                        }
                        debug_assert_eq!(remaining, 0);
                    } else if prev_tail_w > sticky_end {
                        // 固定右栏变窄：把不再固定的前段保留进块序列。
                        if let Some(ref tail) = prev_tail {
                            let keep = prev_tail_w - sticky_end;
                            let mut kept = tail.clone();
                            kept.width = keep;
                            self.horiz_chunks.push(kept);
                        }
                    }
                    let start_x = next.width - sticky_end - amount;
                    self.horiz_chunks
                        .push(HorizontalChunk::from_frame_columns(next, start_x, amount));
                    self.horiz_sticky_tail = Some(HorizontalChunk::from_frame_columns(
                        next,
                        next.width - sticky_end,
                        sticky_end,
                    ));
                } else {
                    if let Some(tail) = prev_tail.as_ref().filter(|t| t.width > 0) {
                        self.horiz_chunks.push(tail.clone());
                    }
                    let start_x = next.width - amount;
                    self.horiz_chunks
                        .push(HorizontalChunk::from_frame_columns(next, start_x, amount));
                }
                self.width += amount;
                debug_assert_eq!(
                    self.horiz_chunks.iter().map(|c| c.width).sum::<u32>()
                        + self.horiz_sticky_tail.as_ref().map_or(0, |t| t.width),
                    self.width
                );
                (trimmed, prev_tail)
            }
        };
        self.appended += amount;
        result
    }

    /// 回退最近一次追加:纵向截断尾部行、横向 O(1) 弹出末段列块并恢复固定尾栏,
    /// 同步回拨 `appended`、锚帧 `prev` 与 `limit_reached`。
    pub(crate) fn undo_last_segment(&mut self) -> bool {
        let Some(segment) = self.segments.pop() else {
            return false;
        };
        self.strips -= 1;
        match self.axis {
            CaptureAxis::Vertical => {
                let stride = self.width as usize * 4;
                if segment.sticky_end > 0 {
                    let remove = (segment.amount + segment.sticky_end) as usize * stride;
                    self.rgba.truncate(self.rgba.len().saturating_sub(remove));
                    let tail_start =
                        (segment.anchor.height - segment.sticky_end) as usize * stride;
                    let tail_len = segment.sticky_end as usize * stride;
                    self.rgba.extend_from_slice(
                        &segment.anchor.rgba[tail_start..tail_start + tail_len],
                    );
                } else {
                    let remove = segment.amount as usize * stride;
                    self.rgba.truncate(self.rgba.len() - remove);
                }
                self.height -= segment.amount;
            }
            CaptureAxis::Horizontal => {
                // 弹出本次新增列块；若曾把旧尾栏并回块序列，同时弹出。
                self.horiz_chunks.pop();
                let prev_tail_w = segment.horiz_prev_tail.as_ref().map_or(0, |t| t.width);
                if (segment.sticky_end == 0 && prev_tail_w > 0)
                    || (segment.sticky_end > 0 && prev_tail_w > segment.sticky_end)
                {
                    self.horiz_chunks.pop();
                }
                for (idx, trimmed_w) in segment.horiz_trimmed {
                    if let Some(chunk) = self.horiz_chunks.get_mut(idx) {
                        chunk.width += trimmed_w;
                    }
                }
                self.horiz_sticky_tail = segment.horiz_prev_tail;
                self.width -= segment.amount;
                debug_assert_eq!(
                    self.horiz_chunks.iter().map(|c| c.width).sum::<u32>()
                        + self.horiz_sticky_tail.as_ref().map_or(0, |t| t.width),
                    self.width
                );
            }
        }
        self.appended -= segment.amount;
        self.prev = segment.anchor;
        self.limit_reached = false;
        self.unchanged_ticks = 0;
        self.no_match_ticks = 0;
        true
    }

    pub(crate) fn into_frame(self) -> Frame {
        match self.axis {
            CaptureAxis::Vertical => Frame {
                width: self.width,
                height: self.height,
                rgba: self.rgba,
                scale: self.scale,
            },
            CaptureAxis::Horizontal => {
                let total_w = self.width as usize;
                let height = self.height as usize;
                let dst_stride = total_w * 4;
                let mut rgba = vec![0u8; dst_stride * height];
                let mut x_offset = 0usize;
                for chunk in self
                    .horiz_chunks
                    .iter()
                    .chain(self.horiz_sticky_tail.iter())
                {
                    if chunk.width == 0 {
                        continue;
                    }
                    let copy_bytes = chunk.width as usize * 4;
                    let src_stride = chunk.stride_width as usize * 4;
                    for y in 0..height {
                        let dst = y * dst_stride + x_offset * 4;
                        let src = y * src_stride;
                        rgba[dst..dst + copy_bytes]
                            .copy_from_slice(&chunk.rgba[src..src + copy_bytes]);
                    }
                    x_offset += chunk.width as usize;
                }
                Frame {
                    width: self.width,
                    height: self.height,
                    rgba,
                    scale: self.scale,
                }
            }
        }
    }

    /// 增量产出降采样实时拼接缩略图（长边不超过 `max_edge`），保持原始宽高比；
    /// 横向模式直接跨列块采样，不拼装整幅原图。
    pub(crate) fn preview_thumbnail(&self, max_edge: u32) -> ScrollPreviewThumbnail {
        match self.axis {
            CaptureAxis::Vertical => {
                downsample_rgba_preview(&self.rgba, self.width, self.height, max_edge, 0)
            }
            CaptureAxis::Horizontal => {
                let max_edge = max_edge.max(1);
                let sw = self.width.max(1);
                let sh = self.height.max(1);
                let longest = sw.max(sh);
                let (dst_w, dst_h) = if longest <= max_edge {
                    (sw, sh)
                } else {
                    let scale = f64::from(max_edge) / f64::from(longest);
                    (
                        ((f64::from(sw) * scale).round() as u32).clamp(1, max_edge),
                        ((f64::from(sh) * scale).round() as u32).clamp(1, max_edge),
                    )
                };
                let chunks: Vec<&HorizontalChunk> = self
                    .horiz_chunks
                    .iter()
                    .chain(self.horiz_sticky_tail.iter())
                    .filter(|c| c.width > 0)
                    .collect();
                let mut offsets = Vec::with_capacity(chunks.len());
                let mut acc = 0u32;
                for chunk in &chunks {
                    offsets.push(acc);
                    acc = acc.saturating_add(chunk.width);
                }
                let mut out = vec![0u8; dst_w as usize * dst_h as usize * 4];
                if !chunks.is_empty() {
                    for x in 0..dst_w {
                        let sx = ((u64::from(x) * u64::from(sw)) / u64::from(dst_w))
                            .min(u64::from(sw - 1)) as u32;
                        let ci = offsets.partition_point(|&off| off <= sx).saturating_sub(1);
                        let chunk = chunks[ci.min(chunks.len() - 1)];
                        let local_x = sx.saturating_sub(offsets[ci]).min(chunk.width - 1) as usize;
                        let chunk_stride = chunk.stride_width as usize * 4;
                        for y in 0..dst_h {
                            let sy = ((u64::from(y) * u64::from(sh)) / u64::from(dst_h))
                                .min(u64::from(sh - 1)) as usize;
                            let s = sy * chunk_stride + local_x * 4;
                            let d = (y as usize * dst_w as usize + x as usize) * 4;
                            if s + 4 <= chunk.rgba.len() {
                                out[d..d + 4].copy_from_slice(&chunk.rgba[s..s + 4]);
                            }
                        }
                    }
                }
                ScrollPreviewThumbnail {
                    revision: 0,
                    width: dst_w,
                    height: dst_h,
                    rgba: out,
                }
            }
        }
    }
}

/// 轻量最近邻降采样，将拼接结果压缩至长边 ≤ `max_edge` 的 RGBA 缩略图。
fn downsample_rgba_preview(
    rgba: &[u8],
    src_w: u32,
    src_h: u32,
    max_edge: u32,
    revision: u64,
) -> ScrollPreviewThumbnail {
    let max_edge = max_edge.max(1);
    let sw = src_w.max(1);
    let sh = src_h.max(1);
    let longest = sw.max(sh);
    let (dst_w, dst_h) = if longest <= max_edge {
        (sw, sh)
    } else {
        let scale = f64::from(max_edge) / f64::from(longest);
        (
            ((f64::from(sw) * scale).round() as u32).clamp(1, max_edge),
            ((f64::from(sh) * scale).round() as u32).clamp(1, max_edge),
        )
    };
    let mut out = vec![0u8; dst_w as usize * dst_h as usize * 4];
    let expected = sw as usize * sh as usize * 4;
    if rgba.len() >= expected {
        for y in 0..dst_h {
            let sy = ((u64::from(y) * u64::from(sh)) / u64::from(dst_h)).min(u64::from(sh - 1)) as usize;
            let dst_row = y as usize * dst_w as usize * 4;
            let src_row = sy * sw as usize * 4;
            for x in 0..dst_w {
                let sx = ((u64::from(x) * u64::from(sw)) / u64::from(dst_w)).min(u64::from(sw - 1)) as usize;
                let s = src_row + sx * 4;
                let d = dst_row + x as usize * 4;
                out[d..d + 4].copy_from_slice(&rgba[s..s + 4]);
            }
        }
    }
    ScrollPreviewThumbnail {
        revision,
        width: dst_w,
        height: dst_h,
        rgba: out,
    }
}

/// 控制窗最终放置:逻辑尺寸(建窗/改尺寸)与物理位置(最终定位,避免混合
/// DPI 下逻辑坐标换算漂移)。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ControlPlacement {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub physical_x: f64,
    pub physical_y: f64,
}

/// 物理像素矩形 `(x, y, width, height)`。
type PhysicalRect = (f64, f64, f64, f64);

fn monitor_scale(monitor: &MonitorGeom) -> f64 {
    if monitor.scale.is_finite() && monitor.scale > 0.0 {
        monitor.scale
    } else {
        1.0
    }
}

fn monitor_rect(monitor: &MonitorGeom) -> PhysicalRect {
    (
        monitor.physical_x as f64,
        monitor.physical_y as f64,
        monitor.physical_width as f64,
        monitor.physical_height as f64,
    )
}

/// 显示器逻辑全局坐标 + 逻辑尺寸 → 物理全局矩形(测试用于复核放置结果)。
#[cfg(test)]
fn physical_rect(monitor: &MonitorGeom, x: f64, y: f64, width: f64, height: f64) -> PhysicalRect {
    let scale = monitor_scale(monitor);
    (
        monitor.physical_x as f64 + (x - monitor.logical_x as f64) * scale,
        monitor.physical_y as f64 + (y - monitor.logical_y as f64) * scale,
        width * scale,
        height * scale,
    )
}

fn rect_contains(outer: PhysicalRect, inner: PhysicalRect) -> bool {
    inner.0 >= outer.0
        && inner.1 >= outer.1
        && inner.0 + inner.2 <= outer.0 + outer.2
        && inner.1 + inner.3 <= outer.1 + outer.3
}

fn rects_intersect(a: PhysicalRect, b: PhysicalRect) -> bool {
    a.0 < b.0 + b.2 && b.0 < a.0 + a.2 && a.1 < b.1 + b.3 && b.1 < a.1 + a.3
}

fn placement_on(
    monitor: &MonitorGeom,
    physical_x: f64,
    physical_y: f64,
    width: f64,
    height: f64,
) -> ControlPlacement {
    let scale = monitor_scale(monitor);
    ControlPlacement {
        x: monitor.logical_x as f64 + (physical_x - monitor.physical_x as f64) / scale,
        y: monitor.logical_y as f64 + (physical_y - monitor.physical_y as f64) / scale,
        width,
        height,
        physical_x,
        physical_y,
    }
}

/// 控制窗放置:优先贴选区右侧,右侧放不下改左侧、下侧、上侧;都放不下时
/// 放到其他显示器;仍放不下则在本显示器上收缩到可用下限以上贴边。
///
/// 结果保证完整落在某台显示器内且**与采集区域不相交**(物理像素比较,混合
/// DPI 下不会把逻辑坐标当物理坐标误判)。没有任何合法位置时返回 None,调用
/// 方以明确文案失败,而不是把控制窗压进采集区域污染拼接结果。
pub(crate) fn control_placement(
    monitors: &[MonitorGeom],
    region_monitor: &MonitorGeom,
    region: &RegionSelection,
    window: (f64, f64),
) -> Option<ControlPlacement> {
    let (ww, wh) = window;
    let region_rect: PhysicalRect = (
        region_monitor.physical_x as f64 + region.x as f64,
        region_monitor.physical_y as f64 + region.y as f64,
        region.width as f64,
        region.height as f64,
    );
    let scale = monitor_scale(region_monitor);
    let gap = CONTROL_GAP * scale;
    let mrect = monitor_rect(region_monitor);
    let (rx, ry) = (region_rect.0, region_rect.1);
    let (rw, rh) = (region_rect.2, region_rect.3);
    let full_w = ww * scale;
    let full_h = wh * scale;
    let fits =
        |rect: PhysicalRect| rect_contains(mrect, rect) && !rects_intersect(rect, region_rect);

    // 1) 选区四侧,完整尺寸。
    for (x, y) in [
        (rx + rw + gap, ry),
        (rx - full_w - gap, ry),
        (rx, ry + rh + gap),
        (rx, ry - full_h - gap),
    ] {
        if fits((x, y, full_w, full_h)) {
            return Some(placement_on(region_monitor, x, y, ww, wh));
        }
    }

    // 2) 其他显示器(跳过镜像屏等同物理范围的屏幕):完整尺寸,靠近选区投影。
    let region_center = (rx + rw / 2.0, ry + rh / 2.0);
    for other in monitors {
        let orect = monitor_rect(other);
        if orect == mrect {
            continue;
        }
        let oscale = monitor_scale(other);
        let ow = ww * oscale;
        let oh = wh * oscale;
        let og = CONTROL_GAP * oscale;
        if orect.2 < ow + 2.0 * og || orect.3 < oh + 2.0 * og {
            continue;
        }
        let x = (region_center.0 - ow / 2.0).clamp(orect.0 + og, orect.0 + orect.2 - ow - og);
        let y = (region_center.1 - oh / 2.0).clamp(orect.1 + og, orect.1 + orect.3 - oh - og);
        if !rects_intersect((x, y, ow, oh), region_rect) {
            return Some(placement_on(other, x, y, ww, wh));
        }
    }

    // 3) 本显示器收缩贴边(不低于可用下限),顺序同四侧。
    let min_w = MIN_CONTROL_WIDTH * scale;
    let min_h = MIN_CONTROL_HEIGHT * scale;
    // 右侧:宽度受选区右边界限制。
    let width = (mrect.0 + mrect.2 - (rx + rw) - gap).min(full_w);
    if width >= min_w && full_h >= min_h && full_h + 2.0 * gap <= mrect.3 {
        let x = rx + rw + gap;
        let y = ry.clamp(mrect.1 + gap, mrect.1 + mrect.3 - full_h - gap);
        if fits((x, y, width, full_h)) {
            return Some(placement_on(region_monitor, x, y, width / scale, wh));
        }
    }
    // 左侧。
    let width = (rx - mrect.0 - gap).min(full_w);
    if width >= min_w && full_h >= min_h && full_h + 2.0 * gap <= mrect.3 {
        let x = rx - gap - width;
        let y = ry.clamp(mrect.1 + gap, mrect.1 + mrect.3 - full_h - gap);
        if fits((x, y, width, full_h)) {
            return Some(placement_on(region_monitor, x, y, width / scale, wh));
        }
    }
    // 下方:高度受选区下边界限制。
    let height = (mrect.1 + mrect.3 - (ry + rh) - gap).min(full_h);
    let width = full_w.min(mrect.2 - 2.0 * gap);
    if height >= min_h && width >= min_w {
        let y = ry + rh + gap;
        let x = rx.clamp(mrect.0 + gap, mrect.0 + mrect.2 - width - gap);
        if fits((x, y, width, height)) {
            return Some(placement_on(
                region_monitor,
                x,
                y,
                width / scale,
                height / scale,
            ));
        }
    }
    // 上方。
    let height = (ry - mrect.1 - gap).min(full_h);
    let width = full_w.min(mrect.2 - 2.0 * gap);
    if height >= min_h && width >= min_w {
        let y = ry - gap - height;
        let x = rx.clamp(mrect.0 + gap, mrect.0 + mrect.2 - width - gap);
        if fits((x, y, width, height)) {
            return Some(placement_on(
                region_monitor,
                x,
                y,
                width / scale,
                height / scale,
            ));
        }
    }
    None
}

/// 只读:滚动会话是否已经开始。不改滚动、拼接或贴图状态。
pub fn scroll_session_started() -> bool {
    SCROLL_SESSION_STARTED.load(Ordering::SeqCst)
}

/// 把会话推进到已开始:`started` 是方向锁定与自动 nudge 的门。
/// 三个触发源(开始按钮/框内滚轮/就绪期内容变化兜底)都走这里;
/// 幂等,重复触发只记第一次。
pub fn mark_session_started(axis: CaptureAxis) {
    if SCROLL_SESSION_STARTED.swap(true, Ordering::SeqCst) {
        return;
    }
    SCROLL_AXIS_REQUEST.store(axis.as_u8(), Ordering::SeqCst);
    if let Some(last) = get_scroll_status() {
        emit_status(ScrollStatus {
            state: "running".into(),
            ..last
        });
    }
}

fn update_preview_from_rgba(rgba: &[u8], width: u32, height: u32) {
    let rev = PREVIEW_REVISION.fetch_add(1, Ordering::SeqCst).wrapping_add(1);
    let thumb = downsample_rgba_preview(rgba, width, height, PREVIEW_MAX_EDGE, rev);
    *LAST_PREVIEW
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(thumb);
}

fn update_preview(stitcher: &Stitcher) {
    let rev = PREVIEW_REVISION.fetch_add(1, Ordering::SeqCst).wrapping_add(1);
    let mut thumb = stitcher.preview_thumbnail(PREVIEW_MAX_EDGE);
    thumb.revision = rev;
    *LAST_PREVIEW
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(thumb);
}

fn clear_preview() {
    *LAST_PREVIEW
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
}

/// 读取当前实时拼接缩略图快照（仅当版本号高于 `since_revision` 时克隆像素缓冲）。
pub fn get_scroll_preview_if_newer(since_revision: u64) -> Option<ScrollPreviewThumbnail> {
    let guard = LAST_PREVIEW
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    guard
        .as_ref()
        .filter(|thumb| thumb.revision > since_revision)
        .cloned()
}

/// 读取当前实时拼接缩略图快照。
pub fn get_scroll_preview() -> Option<ScrollPreviewThumbnail> {
    LAST_PREVIEW
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
}

fn emit_status(status: ScrollStatus) {
    let preview_rev = PREVIEW_REVISION.load(Ordering::SeqCst);
    let changed = {
        let mut slot = LAST_STATUS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let same_status = slot.as_ref() == Some(&status);
        let prev_emitted = LAST_EMITTED_PREVIEW_REV.load(Ordering::SeqCst);
        let preview_changed = preview_rev != prev_emitted;
        *slot = Some(status.clone());
        if preview_changed {
            LAST_EMITTED_PREVIEW_REV.store(preview_rev, Ordering::SeqCst);
        }
        !same_status || preview_changed
    };
    if changed {
        if let Some(host) = active_host() {
            host.emit_scroll_status(&status);
        }
    }
}

fn clear_status() {
    *LAST_STATUS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
    clear_preview();
}

/// 自动滚动开始门:首个自动 nudge 必须在控制窗可用于交互且方向选择落定之后。
///
/// - `axis_chosen`:用户已显式点选方向(点击本身就证明窗口可交互),立即放行;
/// - `since_ready`:控制窗就绪至今;宽限期内(`AUTO_SCROLL_GRACE`)不滚动,
///   让用户先选横向;
/// - 就绪信号缺失时(`None`)用会话开始时间兜底,超过
///   `AUTO_SCROLL_READY_TIMEOUT` 视为已就绪。
///
/// `started`:就绪态门,未开始时(按钮/滚轮/内容变化兜底都未到)一律不滚;
/// 开始后按原宽限规则给方向微调留时间,不再删除 nudge 机制。
///
/// 由此首个 append 不再可能发生在控制窗可交互之前,横向在自动滚动锁定前
/// 可达;用户不点方向时宽限到期仍按默认纵向自动滚动。
pub(crate) fn auto_scroll_start_allowed(
    started: bool,
    axis_chosen: bool,
    since_start: Duration,
    since_ready: Option<Duration>,
) -> bool {
    if !started {
        return false;
    }
    if axis_chosen {
        return true;
    }
    match since_ready {
        Some(elapsed) => elapsed >= AUTO_SCROLL_GRACE,
        None => since_start >= AUTO_SCROLL_READY_TIMEOUT,
    }
}

/// 当前自动滚动开关状态（R7）。
pub fn auto_scroll_enabled() -> bool {
    SCROLL_AUTO_ENABLED.load(Ordering::SeqCst)
}

/// 切换自动滚动开关（会话中随时生效）。
pub fn set_auto_scroll_enabled(enabled: bool) {
    SCROLL_AUTO_ENABLED.store(enabled, Ordering::SeqCst);
    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    highlight::set_auto_scroll_enabled(enabled);
}

/// 当前平台是否支持自动滚动。
pub fn auto_scroll_supported() -> bool {
    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    {
        highlight::auto_scroll_supported()
    }
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    {
        false
    }
}

/// 自动滚动受限时的降级提示词条键（支持平台返回 `None`）。
pub fn auto_scroll_fallback_notice() -> Option<&'static str> {
    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    {
        highlight::auto_scroll_fallback_notice()
    }
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    {
        Some("scroll.auto_scroll.linux_unavailable")
    }
}

/// 触底自动完成开关（默认关闭）。
pub fn auto_finish_enabled() -> bool {
    SCROLL_AUTO_FINISH.load(Ordering::SeqCst)
}

/// 切换触底自动完成开关。
pub fn set_auto_finish_enabled(enabled: bool) {
    SCROLL_AUTO_FINISH.store(enabled, Ordering::SeqCst);
}

/// R1:开始一次滚动会话。冻结帧与显示器几何从会话槽位读取;`axis` 为初始
/// 滚动方向(选区壳动作结果,默认纵向;控制窗可在首个内容变化前切换)。
/// 平台不支持时返回明确失败文案(不进入选区、不产出)。
pub fn start(
    host: Arc<dyn ScrollHost>,
    generation: u64,
    region: RegionSelection,
    annotations: Vec<Annotation>,
    axis: CaptureAxis,
) -> Result<(), CaptureError> {
    install_host(Arc::clone(&host));
    if !platform::scroll_capture_supported() {
        return Err(CaptureError::unavailable(
            "error.capture.scroll_unsupported",
        ));
    }
    // 同一时间只允许一个滚动会话:旧的按取消语义收尾(不产出)。
    interrupt();
    if SCROLL_STATE
        .compare_exchange(
            STATE_IDLE,
            STATE_RUNNING,
            Ordering::SeqCst,
            Ordering::SeqCst,
        )
        .is_err()
    {
        return Err(CaptureError::api("error.capture.scroll_busy"));
    }
    SCROLL_GENERATION.store(generation, Ordering::SeqCst);
    SCROLL_AXIS_REQUEST.store(axis.as_u8(), Ordering::SeqCst);
    SCROLL_AXIS_CHOSEN.store(false, Ordering::SeqCst);
    SCROLL_CONTROL_READY.store(false, Ordering::SeqCst);
    SCROLL_SESSION_STARTED.store(false, Ordering::SeqCst);
    SCROLL_UNDO_REQUESTS.store(0, Ordering::SeqCst);
    SCROLL_RESET_ANCHOR.store(false, Ordering::SeqCst);
    SCROLL_FINISH_ACTION.store(ScrollFinishAction::Preview.as_u8(), Ordering::SeqCst);
    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    {
        highlight::set_auto_scroll_enabled(SCROLL_AUTO_ENABLED.load(Ordering::SeqCst));
        highlight::set_paused(false);
    }
    let (freeze, monitor) = match host.scroll_source(generation) {
        Ok(source) => source,
        Err(error) => {
            release_state(generation);
            return Err(error);
        }
    };
    let initial = match crop_rgba(&freeze, region.x, region.y, region.width, region.height) {
        Ok(frame) => frame,
        Err(error) => {
            release_state(generation);
            return Err(error);
        }
    };
    // 其他显示器用于控制窗兜底放置;枚举失败时退化为只考虑选区显示器,
    // 保证"放不下就明确失败"的不相交契约不变。
    let monitors = match host.host_monitors() {
        monitors if monitors.is_empty() => vec![monitor.clone()],
        monitors => monitors,
    };
    if let Err(error) = open_control_window(host.as_ref(), &monitors, &monitor, &region) {
        release_state(generation);
        dismiss_control_window_now();
        return Err(error);
    }
    // 确认选区后先进入待开始态:不自动滚动不拼接,等待开始按钮、
    // 范围框内滚轮或就绪期内容变化兜底任一触发。
    update_preview_from_rgba(&initial.rgba, initial.width, initial.height);
    emit_status(ScrollStatus::new(
        "ready",
        axis,
        initial.width,
        initial.height,
        0,
        false,
        1,
    ));
    let spawn = std::thread::Builder::new()
        .name("cropmark-scroll".into())
        .spawn(move || {
            run_session(
                host,
                monitor,
                region,
                annotations,
                initial,
                axis,
                generation,
            );
        });
    if spawn.is_err() {
        release_state(generation);
        dismiss_control_window_now();
        return Err(CaptureError::api("error.capture.thread_failed"));
    }
    Ok(())
}

fn open_control_window(
    host: &dyn ScrollHost,
    monitors: &[MonitorGeom],
    monitor: &MonitorGeom,
    region: &RegionSelection,
) -> Result<(), CaptureError> {
    let placement = control_placement(monitors, monitor, region, (CONTROL_WIDTH, CONTROL_HEIGHT))
        .ok_or_else(|| CaptureError::unavailable("error.capture.scroll_no_space"))?;
    host.open_scroll_control(&placement)
}

/// 点击控制窗会把本进程变成前台。macOS 上滚轮跟着前台走,所以把焦点还回去。
fn hand_scroll_focus_back() {
    // 库单测会把 SCROLL_STATE 直接写成 RUNNING 再调这些命令。正式进程没有
    // cfg(test);测试里不能初始化 NSApp,否则进程会被降到后台。
    #[cfg(all(target_os = "macos", not(test)))]
    crate::native_overlay::restore_scroll_focus();
}

/// 收起控制窗并清理当前滚动状态。
fn dismiss_control_window_now() {
    if let Some(host) = active_host() {
        host.dismiss_scroll_control();
    }
    clear_status();
    #[cfg(target_os = "macos")]
    {
        crate::native_overlay::disarm_scroll_focus_restore();
        if let Some(host) = active_host() {
            host.demote_if_idle();
        }
    }
}

/// 释放状态:仅当全局代际仍属于本会话时才回到 IDLE,避免收尾线程把已经
/// 开始的新滚动会话状态清掉。
fn release_state(generation: u64) {
    if SCROLL_GENERATION.load(Ordering::SeqCst) == generation {
        SCROLL_STATE.store(STATE_IDLE, Ordering::SeqCst);
    }
}

/// 收起本会话的控制窗(代际不再匹配说明已被新会话接管/已由取消路径收起)。
fn dismiss_control_window(generation: u64) {
    if SCROLL_GENERATION.load(Ordering::SeqCst) == generation {
        dismiss_control_window_now();
    }
}

/// 新截取开始或应用退出:取消进行中的滚动会话(无输出);无会话时为 no-op。
pub fn interrupt() {
    let state = SCROLL_STATE.load(Ordering::SeqCst);
    if !matches!(
        state,
        STATE_RUNNING | STATE_PAUSED | STATE_FINISH | STATE_FINISHING
    ) {
        return;
    }
    SCROLL_STATE.store(STATE_CANCEL, Ordering::SeqCst);
    let generation = SCROLL_GENERATION.load(Ordering::SeqCst);
    dismiss_control_window_now();
    if let Some(host) = active_host() {
        host.cancel_scroll_session(generation);
    }
    SCROLL_STATE.store(STATE_IDLE, Ordering::SeqCst);
}

/// 控制窗被外部销毁(Alt+F4 等):按取消处理,不产出。
pub fn handle_window_destroyed() {
    if matches!(
        SCROLL_STATE.load(Ordering::SeqCst),
        STATE_RUNNING | STATE_PAUSED
    ) {
        interrupt();
    }
}

/// 应用退出时清理会话状态与控制窗。
pub fn shutdown() {
    interrupt();
    dismiss_control_window_now();
}

fn run_session(
    host: Arc<dyn ScrollHost>,
    monitor: MonitorGeom,
    region: RegionSelection,
    annotations: Vec<Annotation>,
    initial: Frame,
    axis: CaptureAxis,
    generation: u64,
) {
    let cap = stitch_cap(axis, &initial);
    let mut stitcher = Stitcher::new(initial, axis, cap);
    // 选区壳已经关掉。留一层点击穿透的范围框，让人看见正在截哪一块。
    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    let highlight = highlight::Guard::open(&monitor, &region, axis);
    #[cfg(target_os = "macos")]
    crate::native_overlay::raise_scroll_control();
    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    let mut painted_length = stitcher.axis_length();
    // 跨平台自动滚动开闸状态:控制窗就绪且方向选择落定后,本循环才允许
    // 自动滚动发送首个滚轮事件(见 `auto_scroll_start_allowed`)。
    let session_started = std::time::Instant::now();
    let mut control_ready_at: Option<std::time::Instant> = None;
    let mut auto_scroll_armed = false;
    let mut capture_session = platform::CaptureSession::new();
    loop {
        let state = SCROLL_STATE.load(Ordering::SeqCst);
        match state {
            STATE_FINISH => break,
            STATE_CANCEL | STATE_IDLE => {
                dismiss_control_window(generation);
                release_state(generation);
                return;
            }
            _ => {}
        }
        if !host.scroll_session_alive(generation) {
            // 会话被替换/取消:不产出,只收尾窗口与状态。
            dismiss_control_window(generation);
            release_state(generation);
            return;
        }
        // R2:回退请求按会话线程串行执行;回退成功则以最新尺寸/追加量
        // 推送一次状态,让控制卡的尺寸行与回退按钮同步回拨。
        let pending_undo = SCROLL_UNDO_REQUESTS.swap(0, Ordering::SeqCst);
        if pending_undo > 0 {
            let mut undone = false;
            for _ in 0..pending_undo {
                undone = stitcher.undo_last_segment() || undone;
            }
            if undone {
                update_preview(&stitcher);
                let label = if state == STATE_PAUSED {
                    "paused"
                } else if SCROLL_SESSION_STARTED.load(Ordering::SeqCst) {
                    "running"
                } else {
                    "ready"
                };
                emit_status(status_from(&stitcher, label));
            }
        }
        if state == STATE_PAUSED {
            // 暂停期间忽略所有画面滚动，让用户可手动滚过广告、弹窗或调整位置。
            emit_status(status_from(&stitcher, "paused"));
            std::thread::sleep(CAPTURE_INTERVAL);
            continue;
        }
        // R5:控制窗的方向选择在显式开始前自由切换;开始后锁定并把请求
        // 回退到实际方向,用状态事件把控制窗的选择回正。
        #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
        if !SCROLL_SESSION_STARTED.load(Ordering::SeqCst) {
            // 就绪期框内滚轮(Windows 低级钩子观察,不拦截):按滚轮方向推导轴向
            // 并开始;真实滚动由内容窗自己处理,本轮帧稍后兜底/拼接接管。
            if let Some(axis) = highlight::take_wheel_start_request() {
                mark_session_started(axis);
            }
        }
        let requested = CaptureAxis::from_u8(SCROLL_AXIS_REQUEST.load(Ordering::SeqCst));
        if requested != stitcher.axis() {
            if stitcher.set_axis(requested) {
                #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
                if let Some(frame) = highlight.as_ref() {
                    frame.set_axis(requested);
                }
            } else {
                SCROLL_AXIS_REQUEST.store(stitcher.axis().as_u8(), Ordering::SeqCst);
            }
            let label = if SCROLL_SESSION_STARTED.load(Ordering::SeqCst) {
                "running"
            } else {
                "ready"
            };
            emit_status(status_from(&stitcher, label));
        }
        if !auto_scroll_armed {
            // 方向请求先于开闸应用(上一段):用户点选后立即按新方向开闸,
            // 首个自动 nudge 不会用旧方向抢跑。
            if control_ready_at.is_none() && SCROLL_CONTROL_READY.load(Ordering::SeqCst) {
                control_ready_at = Some(std::time::Instant::now());
            }
            let chosen = SCROLL_AXIS_CHOSEN.load(Ordering::SeqCst);
            let since_ready = control_ready_at.map(|ready| ready.elapsed());
            let started = SCROLL_SESSION_STARTED.load(Ordering::SeqCst);
            if auto_scroll_start_allowed(started, chosen, session_started.elapsed(), since_ready) {
                #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
                if highlight.is_some() {
                    highlight::arm_auto_scroll();
                }
                auto_scroll_armed = true;
            }
        }
        std::thread::sleep(CAPTURE_INTERVAL);
        if SCROLL_STATE.load(Ordering::SeqCst) != STATE_RUNNING {
            continue;
        }
        let next = match capture_session.capture_region(
            &monitor,
            region.x,
            region.y,
            region.width,
            region.height,
            platform::CursorMode::Off,
        ) {
            Ok((frame, _)) => frame,
            Err(_) => {
                emit_status(status_from(&stitcher, "failed"));
                continue;
            }
        };
        if SCROLL_RESET_ANCHOR.swap(false, Ordering::SeqCst) {
            // 暂停后恢复：以当前画面重置对齐锚点，跳过本次差分拼接，无缝衔接后续滚动。
            stitcher.reset_anchor(next);
            emit_status(status_from(&stitcher, "running"));
            continue;
        }
        if !SCROLL_SESSION_STARTED.load(Ordering::SeqCst) {
            // 就绪期兜底:内容已变化(用户在框内滚了轮而钩子/范围框没接到,
            // 或非 Windows 平台直接手动滚动)即置 started 并锁方向,沿用
            // 当前方向开始拼接;未变化时保持 ready 提示,不拼接不滚动。
            if match_strip_adaptive(stitcher.anchor(), &next, stitcher.axis())
                .is_some_and(|matched| matched.delta >= MIN_APPEND_DELTA)
            {
                mark_session_started(stitcher.axis());
            } else {
                emit_status(status_from(&stitcher, "ready"));
                continue;
            }
        }
        match stitcher.tick(next) {
            ScrollTick::Unchanged { hint } => {
                if hint
                    && stitcher.scrolled()
                    && SCROLL_AUTO_FINISH.load(Ordering::SeqCst)
                    && stitcher.unchanged_ticks() >= AUTO_FINISH_UNCHANGED_AFTER
                {
                    emit_status(status_from(&stitcher, "bottom_reached"));
                    break;
                }
                let state_name = if hint && stitcher.scrolled() {
                    "bottom_reached"
                } else if hint {
                    "unchanged"
                } else {
                    "running"
                };
                emit_status(status_from(&stitcher, state_name));
            }
            ScrollTick::Appended { fast } => {
                update_preview(&stitcher);
                emit_status(status_from(&stitcher, if fast { "fast" } else { "running" }));
            }
            ScrollTick::NoMatch => emit_status(status_from(&stitcher, "no_match")),
            ScrollTick::LimitReached => {
                update_preview(&stitcher);
                emit_status(status_from(&stitcher, "limit"));
                break;
            }
        }
        #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
        if let Some(frame) = highlight.as_ref() {
            let stitched = stitcher.axis_length();
            if stitched != painted_length {
                frame.update(stitched);
                painted_length = stitched;
            }
        }
    }
    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    drop(highlight);
    SCROLL_STATE.store(STATE_FINISHING, Ordering::SeqCst);
    emit_status(status_from(&stitcher, "finishing"));
    finish_session(host.as_ref(), stitcher, &annotations, &region, generation);
}

/// 由拼接器当前状态构造控制窗状态载荷(方向与尺寸都以拼接器为准)。
fn status_from(stitcher: &Stitcher, state: &str) -> ScrollStatus {
    ScrollStatus::new(
        state,
        stitcher.axis(),
        stitcher.width(),
        stitcher.height(),
        stitcher.appended(),
        stitcher.can_undo(),
        stitcher.segment_count(),
    )
}

/// 完成会话:先置回 IDLE 再收起控制窗(窗口销毁事件在 IDLE 状态下不触发
/// 取消),未产生滚动内容时按「内容未变化」路径提示且不产出;达到上限时
/// 附加提示(按滚动方向给出高度/宽度文案)。结果走现有预览完成路径。
fn finish_session(
    host: &dyn ScrollHost,
    stitcher: Stitcher,
    annotations: &[Annotation],
    region: &RegionSelection,
    generation: u64,
) {
    let axis = stitcher.axis();
    let scrolled = stitcher.scrolled();
    let limit = stitcher.limit_reached();
    let watched_width = stitcher.width().to_string();
    let watched_height = stitcher.height().to_string();
    let frame = stitcher.into_frame();
    release_state(generation);
    dismiss_control_window(generation);
    if !scrolled {
        host.cancel_scroll_session(generation);
        let key = match axis {
            CaptureAxis::Vertical => "toast.scroll_no_change",
            CaptureAxis::Horizontal => "toast.scroll_no_change.horizontal",
        };
        host.show_toast_key_params(
            key,
            &[("width", &watched_width), ("height", &watched_height)],
        );
        return;
    }
    let finish_action = ScrollFinishAction::from_u8(SCROLL_FINISH_ACTION.load(Ordering::SeqCst));
    let outcome = match finish_action {
        ScrollFinishAction::Preview => {
            host.finish_scroll_frame(frame, annotations.to_vec(), region, generation)
        }
        ScrollFinishAction::Copy | ScrollFinishAction::QuickSave => {
            host.finish_scroll_frame_direct(
                frame,
                annotations.to_vec(),
                region,
                generation,
                finish_action,
            )
        }
    };
    match outcome {
        Ok(()) => {
            if limit {
                let key = match axis {
                    CaptureAxis::Vertical => "toast.scroll_limit",
                    CaptureAxis::Horizontal => "toast.scroll_limit.horizontal",
                };
                host.show_toast_key(key);
            }
        }
        Err(error) if !error.is_cancelled() => {
            host.show_toast(&error.user_message());
        }
        Err(_) => {}
    }
}

/// 控制窗前端消息:暂停滚动拼接（R7）；暂停期间忽略屏幕滚动并停止自动滚动。
pub fn pause_scroll_capture() -> Result<(), CaptureError> {
    if !SCROLL_SESSION_STARTED.load(Ordering::SeqCst) {
        return Err(CaptureError::api("error.capture.scroll_missing"));
    }
    match SCROLL_STATE.compare_exchange(
        STATE_RUNNING,
        STATE_PAUSED,
        Ordering::SeqCst,
        Ordering::SeqCst,
    ) {
        Ok(_) => {
            #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
            highlight::set_paused(true);
            if let Some(last) = get_scroll_status() {
                emit_status(ScrollStatus {
                    state: "paused".into(),
                    ..last
                });
            }
            Ok(())
        }
        Err(STATE_PAUSED) => Ok(()),
        Err(_) => Err(CaptureError::api("error.capture.scroll_missing")),
    }
}

/// 控制窗前端消息:从暂停恢复滚动拼接（R7）；恢复瞬间重置对齐锚点，无缝续接。
pub fn resume_scroll_capture() -> Result<(), CaptureError> {
    match SCROLL_STATE.compare_exchange(
        STATE_PAUSED,
        STATE_RUNNING,
        Ordering::SeqCst,
        Ordering::SeqCst,
    ) {
        Ok(_) => {
            SCROLL_RESET_ANCHOR.store(true, Ordering::SeqCst);
            #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
            highlight::set_paused(false);
            if let Some(last) = get_scroll_status() {
                emit_status(ScrollStatus {
                    state: "running".into(),
                    ..last
                });
            }
            hand_scroll_focus_back();
            Ok(())
        }
        Err(STATE_RUNNING) => Ok(()),
        Err(_) => Err(CaptureError::api("error.capture.scroll_missing")),
    }
}

/// 控制窗前端消息:显式开始。就绪态下置 started(方向随之锁定、拼接与
/// 自动 nudge 开始生效);已开始后是幂等 no-op。
pub fn start_scroll_capture() -> Result<(), CaptureError> {
    if SCROLL_STATE.load(Ordering::SeqCst) != STATE_RUNNING {
        return Err(CaptureError::api("error.capture.scroll_missing"));
    }
    let axis = CaptureAxis::from_u8(SCROLL_AXIS_REQUEST.load(Ordering::SeqCst));
    mark_session_started(axis);
    hand_scroll_focus_back();
    Ok(())
}

/// 控制窗前端消息确认:按指定出口（预览 / 直接复制 / 一键快存）完成拼接。
pub fn finish_scroll_capture_with(action: ScrollFinishAction) -> Result<(), CaptureError> {
    SCROLL_FINISH_ACTION.store(action.as_u8(), Ordering::SeqCst);
    loop {
        let current = SCROLL_STATE.load(Ordering::SeqCst);
        match current {
            STATE_RUNNING | STATE_PAUSED => {
                if SCROLL_STATE
                    .compare_exchange(current, STATE_FINISH, Ordering::SeqCst, Ordering::SeqCst)
                    .is_ok()
                {
                    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
                    highlight::set_paused(false);
                    let last = get_scroll_status().unwrap_or_else(|| {
                        ScrollStatus::new("running", CaptureAxis::default(), 0, 0, 0, false, 1)
                    });
                    emit_status(ScrollStatus {
                        state: "finishing".into(),
                        ..last
                    });
                    return Ok(());
                }
            }
            STATE_FINISH | STATE_FINISHING => return Ok(()),
            _ => return Err(CaptureError::api("error.capture.scroll_missing")),
        }
    }
}

/// 控制窗前端消息确认:请求完成(默认进入预览;合成期间界面会显示进行中)。
pub fn finish_scroll_capture() -> Result<(), CaptureError> {
    finish_scroll_capture_with(ScrollFinishAction::Preview)
}

/// 控制窗前端消息:回退最近一段拼接(仅运行中或暂停态且未进入完成流程可调;
/// 就绪态栈为空时为 no-op)。实际回退由会话线程在下一轮循环执行。
pub fn undo_scroll_segment() -> Result<(), CaptureError> {
    if !matches!(
        SCROLL_STATE.load(Ordering::SeqCst),
        STATE_RUNNING | STATE_PAUSED
    ) {
        return Err(CaptureError::api("error.capture.scroll_missing"));
    }
    SCROLL_UNDO_REQUESTS.fetch_add(1, Ordering::SeqCst);
    Ok(())
}

/// 控制窗前端消息:在显式开始前切换滚动方向;开始后(按钮/滚轮/内容
/// 变化兜底任一触发)拒绝,控制窗同时按状态事件里的 `axis` 锁定选择。
pub fn set_scroll_axis(axis: CaptureAxis) -> Result<(), CaptureError> {
    let running = SCROLL_STATE.load(Ordering::SeqCst) == STATE_RUNNING;
    let result = if !axis_switch_allowed(
        SCROLL_STATE.load(Ordering::SeqCst),
        SCROLL_SESSION_STARTED.load(Ordering::SeqCst),
    ) {
        Err(CaptureError::api("error.capture.scroll_axis_locked"))
    } else {
        SCROLL_AXIS_REQUEST.store(axis.as_u8(), Ordering::SeqCst);
        // 用户点选方向即视为窗口可交互:自动滚动不必再等宽限期(见
        // `auto_scroll_start_allowed`)。
        SCROLL_AXIS_CHOSEN.store(true, Ordering::SeqCst);
        Ok(())
    };
    // 点方向按钮会把本进程变成前台;会话还在时把焦点还给被截的窗口。
    if running {
        hand_scroll_focus_back();
    }
    result
}

/// 方向切换窗口:会话运行中且还没显式开始(锁定锚点从首个 append
/// 移到开始信号,就绪期内方向可自由切换)。
fn axis_switch_allowed(state: u8, started: bool) -> bool {
    state == STATE_RUNNING && !started
}

/// 控制窗前端消息:控制窗已挂载并渲染出可交互状态(方向按钮可用)。
/// Windows 自动滚动在此之前不发送首个 nudge,保证用户能先选方向。
pub fn scroll_control_ready() {
    SCROLL_CONTROL_READY.store(true, Ordering::SeqCst);
    hand_scroll_focus_back();
}

/// 控制窗前端消息:取消滚动会话,不写剪贴板、历史或磁盘。
pub fn cancel_scroll_capture() {
    interrupt();
}

/// 控制窗晚于事件挂载时补拉当前状态。
pub fn get_scroll_status() -> Option<ScrollStatus> {
    LAST_STATUS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(width: u32, height: u32, seed: u32) -> Frame {
        let mut rgba = vec![0u8; width as usize * height as usize * 4];
        for y in 0..height {
            let value = ((y * 53 + seed) % 251) as u8;
            for x in 0..width {
                let i = (y as usize * width as usize + x as usize) * 4;
                let jitter = (x % 3) as u8;
                rgba[i] = value.saturating_add(jitter);
                rgba[i + 1] = value;
                rgba[i + 2] = value.wrapping_sub(jitter);
                rgba[i + 3] = 255;
            }
        }
        Frame {
            width,
            height,
            rgba,
            scale: 1.0,
        }
    }

    fn wide_page(width: u32, height: u32, seed: u32) -> Frame {
        let mut rgba = vec![0u8; width as usize * height as usize * 4];
        for x in 0..width {
            let value = ((x * 53 + seed) % 251) as u8;
            for y in 0..height {
                let i = (y as usize * width as usize + x as usize) * 4;
                let jitter = (y % 3) as u8;
                rgba[i] = value.saturating_add(jitter);
                rgba[i + 1] = value;
                rgba[i + 2] = value.wrapping_sub(jitter);
                rgba[i + 3] = 255;
            }
        }
        Frame {
            width,
            height,
            rgba,
            scale: 1.0,
        }
    }

    fn flat(width: u32, height: u32, value: u8) -> Frame {
        let mut rgba = vec![0u8; width as usize * height as usize * 4];
        for px in rgba.chunks_exact_mut(4) {
            px[0] = value;
            px[1] = value;
            px[2] = value;
            px[3] = 255;
        }
        Frame {
            width,
            height,
            rgba,
            scale: 1.0,
        }
    }

    fn viewport(page: &Frame, top: u32, height: u32) -> Frame {
        crop_rgba(page, 0, top, page.width, height).unwrap()
    }

    fn horizontal_viewport(page: &Frame, left: u32, width: u32) -> Frame {
        crop_rgba(page, left, 0, width, page.height).unwrap()
    }

    fn with_sticky_header(mut frame: Frame, header_rows: u32, color: u8) -> Frame {
        for y in 0..header_rows.min(frame.height) as usize {
            for x in 0..frame.width as usize {
                let i = (y * frame.width as usize + x) * 4;
                frame.rgba[i] = color;
                frame.rgba[i + 1] = color;
                frame.rgba[i + 2] = color;
                frame.rgba[i + 3] = 255;
            }
        }
        frame
    }

    #[test]
    fn scroll_vertical_and_horizontal_stitching_with_sticky_margins() {
        // 1) Vertical stitching matches exact pixels and detects seam offset.
        let doc = page(160, 400, 17);
        let f0 = viewport(&doc, 0, 180);
        let f1 = viewport(&doc, 60, 180);
        let f2 = viewport(&doc, 120, 180);
        assert!(match_strip_offset(&f0, &f1, CaptureAxis::Vertical).is_some());
        let mut v = Stitcher::new(f0, CaptureAxis::Vertical, 2000);
        assert_eq!(v.tick(f1), ScrollTick::Appended { fast: false });
        assert_eq!(v.tick(f2), ScrollTick::Appended { fast: false });
        assert_eq!(v.height(), 300);
        assert!(v.scrolled());
        let stitched = v.into_frame();
        assert_eq!(stitched.rgba, viewport(&doc, 0, 300).rgba);

        // 2) Sticky fixed header does not corrupt vertical delta matching.
        let s0 = with_sticky_header(viewport(&doc, 0, 200), 24, 240);
        let s1 = with_sticky_header(viewport(&doc, 50, 200), 24, 240);
        let mut sticky = Stitcher::new(s0, CaptureAxis::Vertical, 2000);
        assert_eq!(sticky.tick(s1), ScrollTick::Appended { fast: false });
        assert_eq!(sticky.height(), 250);

        // 3) Horizontal stitching grows width, keeps height, and locks axis once scrolled.
        let wide = wide_page(400, 160, 9);
        let h0 = horizontal_viewport(&wide, 0, 180);
        let h1 = horizontal_viewport(&wide, 60, 180);
        let mut h = Stitcher::new(h0, CaptureAxis::Vertical, 2000);
        assert!(h.set_axis(CaptureAxis::Horizontal));
        assert_eq!(h.tick(h1), ScrollTick::Appended { fast: false });
        assert_eq!(h.width(), 240);
        assert_eq!(h.height(), 160);
        assert!(!h.set_axis(CaptureAxis::Vertical));
        let h_frame = h.into_frame();
        assert_eq!(h_frame.rgba, horizontal_viewport(&wide, 0, 240).rgba);

        // 4) Unrelated frames report NoMatch and resync after RESYNC_AFTER misses.
        let mut miss = Stitcher::new(viewport(&doc, 0, 180), CaptureAxis::Vertical, 2000);
        for _ in 0..RESYNC_AFTER {
            assert_eq!(miss.tick(flat(160, 180, 100)), ScrollTick::NoMatch);
        }
        assert!(!miss.scrolled());
    }

    #[test]
    fn scroll_stitcher_undo_limit_unchanged_and_auto_scroll_gate() {
        let doc = page(160, 600, 5);
        let f0 = viewport(&doc, 0, 180);
        let f1 = viewport(&doc, 60, 180);
        let f2 = viewport(&doc, 120, 180);
        let mut stitcher = Stitcher::new(f0.clone(), CaptureAxis::Vertical, 270);
        assert!(!stitcher.can_undo());
        assert_eq!(stitcher.segment_count(), 1);
        assert_eq!(stitcher.tick(f1.clone()), ScrollTick::Appended { fast: false });
        assert!(stitcher.can_undo());
        assert_eq!(stitcher.height(), 240);
        assert_eq!(stitcher.segment_count(), 2);

        // Undo restores prior segment length and anchor.
        assert!(stitcher.undo_last_segment());
        assert_eq!(stitcher.height(), 180);
        assert!(!stitcher.can_undo());
        assert_eq!(stitcher.segment_count(), 1);

        // Unchanged ticks emit hint once threshold is reached.
        let mut saw_hint = false;
        for _ in 0..UNCHANGED_HINT_AFTER {
            if stitcher.tick(f0.clone()) == (ScrollTick::Unchanged { hint: true }) {
                saw_hint = true;
            }
        }
        assert!(saw_hint);

        // Reset anchor after pause allows stitching from the new viewport.
        stitcher.reset_anchor(f1.clone());
        assert_eq!(stitcher.tick(f2), ScrollTick::Appended { fast: false });
        // Reaching stitch cap emits LimitReached.
        let f3 = viewport(&doc, 180, 180);
        assert_eq!(stitcher.tick(f3), ScrollTick::LimitReached);
        assert!(stitcher.limit_reached());
        assert!(stitcher.height() <= 270);

        // Auto-scroll gate & serde contract.
        assert!(!auto_scroll_start_allowed(false, true, Duration::from_secs(10), Some(Duration::from_secs(10))));
        assert!(auto_scroll_start_allowed(true, true, Duration::ZERO, None));
        assert!(!auto_scroll_start_allowed(true, false, Duration::from_millis(500), Some(Duration::from_millis(500))));
        assert!(auto_scroll_start_allowed(true, false, Duration::from_secs(3), Some(AUTO_SCROLL_GRACE)));
        assert!(auto_scroll_start_allowed(true, false, AUTO_SCROLL_READY_TIMEOUT, None));

        assert_eq!(serde_json::from_str::<CaptureAxis>("\"horizontal\"").unwrap(), CaptureAxis::Horizontal);
        let status = ScrollStatus::new("running", CaptureAxis::Vertical, 160, 240, 60, true, 2);
        let json = serde_json::to_value(&status).unwrap();
        assert_eq!(json["segmentCount"], 2);
        assert_eq!(json["canUndo"], true);
    }

    #[test]
    fn scroll_control_placement_disjoint_and_fallback_monitors() {
        let primary = MonitorGeom {
            id: "m1".into(),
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
        let secondary = MonitorGeom {
            id: "m2".into(),
            logical_x: 1920,
            logical_y: 0,
            logical_width: 1920,
            logical_height: 1080,
            physical_x: 1920,
            physical_y: 0,
            physical_width: 1920,
            physical_height: 1080,
            scale: 1.0,
        };
        let region = RegionSelection {
            x: 100,
            y: 100,
            width: 800,
            height: 600,
        };
        let placed = control_placement(
            std::slice::from_ref(&primary),
            &primary,
            &region,
            (CONTROL_WIDTH, CONTROL_HEIGHT),
        )
        .expect("must fit beside region");
        let placed_phys = physical_rect(&primary, placed.x, placed.y, placed.width, placed.height);
        let region_phys = (100.0, 100.0, 800.0, 600.0);
        assert!(!rects_intersect(placed_phys, region_phys));

        // Fullscreen region on primary falls back to secondary monitor, or None if alone.
        let full = RegionSelection {
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
        };
        assert!(control_placement(std::slice::from_ref(&primary), &primary, &full, (CONTROL_WIDTH, CONTROL_HEIGHT)).is_none());
        let fallback = control_placement(
            &[primary.clone(), secondary.clone()],
            &primary,
            &full,
            (CONTROL_WIDTH, CONTROL_HEIGHT),
        )
        .expect("must fall back to secondary monitor");
        assert!(fallback.physical_x >= secondary.physical_x as f64);
    }
}
