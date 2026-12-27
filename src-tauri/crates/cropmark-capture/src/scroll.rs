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

    /// 控制窗是否已启用平台防捕获保护（Windows `WDA_EXCLUDEFROMCAPTURE` / macOS
    /// `NSWindowSharingType::None`）。启用时单屏全屏长截图允许控制窗安全内嵌停靠，
    /// 不再报 `scroll_no_space`。
    fn control_window_protected(&self) -> bool {
        cfg!(any(windows, target_os = "macos"))
    }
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

/// 粗搜每行分桶数（每桶存平均亮度 + 水平边缘活跃度，共 32 字节/行）。
const COARSE_BINS: usize = 16;
/// 粗搜选入精验的局部最优候选数量上限。
const COARSE_TOP_K: usize = 6;
/// 采样点局部梯度超过该值视为前景/边缘活跃像素（用于白底黑字等高留白页面抗误匹配）。
const EDGE_GRAD_THRESHOLD: u8 = 16;
/// 单像素 RGB 通道最大差在此容差内视为匹配（吸收 ClearType / 亚像素抗锯齿抖动）。
const PIXEL_MATCH_TOL: u8 = 18;
/// 全重叠区平均单通道 RGB 差上限（×100 定点数，1200 = 12.0）。
const MATCH_MAX_MEAN_DIFF_X100: u64 = 1200;
/// 全重叠区活跃/边缘像素失配率上限（×1000，260 = 26%）。
const MATCH_MAX_ACTIVE_MISMATCH_X1000: u64 = 260;
/// 接缝邻域平均单通道 RGB 差上限（×100 定点数，1800 = 18.0）。
const SEAM_MAX_MEAN_DIFF_X100: u64 = 1800;
/// 接缝邻域活跃像素失配率上限（×1000，380 = 38%）。
const SEAM_MAX_ACTIVE_MISMATCH_X1000: u64 = 380;
/// 最优与次优综合评分最小绝对间隔（用于拒绝周期重复纹理与模糊匹配）。
const MATCH_DISTINCT_GAP: u64 = 220;
/// 小于这个位移不当作滚动。光标闪一下也会让相邻帧差几个像素。
const MIN_APPEND_DELTA: u32 = 4;
/// 内容未变化连续达到该次数后给出提示(提示不终止会话)。
pub(crate) const UNCHANGED_HINT_AFTER: u32 = 12;
/// 开启「触底自动完成」时，连续无变化达到该次数自动收尾（约 2.5 秒）。
pub(crate) const AUTO_FINISH_UNCHANGED_AFTER: u32 = 25;
/// 固定栏最小有效厚度（物理像素），避免 1–3px 巧合重合触发误判。
const MIN_STICKY_MARGIN: u32 = 4;
/// 接缝自动向重叠区内部回退寻找空白/低差行的最大深度（物理像素）。
const MAX_SEAM_TRIM: u32 = 48;
/// Windows 自动滚动在 `PostMessageW` 连续无变化达到该轮数后切换 `SendInput` 回退注入。
pub(crate) const SEND_INPUT_FALLBACK_AFTER: u32 = 6;
/// 沿滚动轴的拼接长度上限(物理像素):达到后自动完成并提示。
pub const MAX_STITCH_LENGTH: u32 = 30_000;
/// R2:可回退段数上限。每段多存一帧全选区尺寸锚点(2560×1400 选区约
/// 14MB/帧),上限过大会让长会话内存达 GB 级;只保留最近几步,溢出丢弃
/// 最旧段——回退深度受限是接受取舍,更早的已拼接内容留在图里不再可回退。
const MAX_UNDO_SEGMENTS: usize = 8;
/// 拼接像素总量上限:限制超长/超宽区域的内存占用(长度上限随之收紧防 OOM)。
pub const MAX_STITCH_PIXELS: u64 = 90_000_000;

/// 控制窗期望逻辑尺寸(含 R5 方向选择一行与开始按钮)。
pub const CONTROL_WIDTH: f64 = 320.0;
pub const CONTROL_HEIGHT: f64 = 232.0;
/// 收缩放置允许的最小可用逻辑尺寸(再小则改用其他显示器或明确失败)。
const MIN_CONTROL_WIDTH: f64 = 160.0;
const MIN_CONTROL_HEIGHT: f64 = 80.0;
/// 控制窗与选区之间的间距(逻辑像素)。
pub const CONTROL_GAP: f64 = 10.0;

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

/// 实时拼接尾部切片预览的目标宽度（物理像素）：双线性缩采样，固定合理宽度不坍缩。
pub const PREVIEW_MAX_EDGE: u32 = 280;

/// R8: 自动滚动速度档位（慢 / 中 / 快）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum AutoScrollSpeed {
    Slow,
    #[default]
    Medium,
    Fast,
}

impl AutoScrollSpeed {
    pub const ALL: [Self; 3] = [Self::Slow, Self::Medium, Self::Fast];

    pub(crate) fn as_u8(self) -> u8 {
        match self {
            Self::Slow => 0,
            Self::Medium => 1,
            Self::Fast => 2,
        }
    }

    pub(crate) fn from_u8(value: u8) -> Self {
        match value {
            0 => Self::Slow,
            2 => Self::Fast,
            _ => Self::Medium,
        }
    }

    /// 自动滚动节拍间隔（毫秒）。
    pub fn interval_ms(self) -> u64 {
        match self {
            Self::Slow => 650,
            Self::Medium => 400,
            Self::Fast => 220,
        }
    }

    /// 单次触发的滚轮步进倍率。
    pub fn wheel_steps(self) -> u32 {
        match self {
            Self::Slow => 1,
            Self::Medium => 1,
            Self::Fast => 2,
        }
    }

    pub fn i18n_key(self) -> &'static str {
        match self {
            Self::Slow => "scroll.speed.slow",
            Self::Medium => "scroll.speed.medium",
            Self::Fast => "scroll.speed.fast",
        }
    }
}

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
static LAST_CONTROL_LAYOUT: Mutex<Option<ControlLayoutContext>> = Mutex::new(None);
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
/// 自动滚动速度档位（R8）：默认中速（`AutoScrollSpeed::Medium`）。
static SCROLL_AUTO_SPEED: AtomicU8 = AtomicU8::new(1);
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

/// 按 DPI 缩放计算要剔除的滚动条留白宽度（高 DPI 屏滚动条可达 24–36px）。
fn scrollbar_gutter(scale: f64, cross_len: u32) -> u32 {
    let scale = if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    };
    let scaled = (20.0 * scale).round().clamp(16.0, 40.0) as u32;
    if cross_len > scaled + 32 {
        scaled
    } else if cross_len > 24 {
        16
    } else {
        0
    }
}

/// 跨轴自适应采样步长：中窄视口用 1–2px 防止细字体笔画混叠丢失，超宽屏用 3px 控制开销。
fn cross_sample_step(usable: u32) -> u32 {
    if usable <= 320 {
        1
    } else if usable <= 1280 {
        2
    } else {
        3
    }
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

/// 沿滚动轴逐线采样的 RGB + 粗搜特征 + 行梯度能量。
/// - `rgb`: 逐线保留三通道 RGB，避免纯灰度丢失彩色图标/链接/语法高亮区分度；
/// - `coarse`: 每行 `COARSE_BINS * 2` 字节（桶均亮度 + 桶水平边缘活跃度），
///   用于全重叠区 O(H) 极速粗搜，在白底黑字稀疏文本页上仍能形成清晰空间指纹；
/// - `line_energy`: 每行水平梯度总能量，用于接缝优选自动落入文本行间空白处。
#[derive(Debug, Clone)]
struct AxisSamples {
    n: usize,
    rgb: Vec<u8>,
    coarse: Vec<u8>,
    line_energy: Vec<u32>,
}

fn axis_samples(frame: &Frame, axis: CaptureAxis) -> AxisSamples {
    let (length, cross) = match axis {
        CaptureAxis::Vertical => (frame.height, frame.width),
        CaptureAxis::Horizontal => (frame.width, frame.height),
    };
    let gutter = scrollbar_gutter(frame.scale, cross);
    let usable = cross.saturating_sub(gutter).max(1);
    let step = cross_sample_step(usable);
    let n = usable.div_ceil(step).max(1) as usize;
    let len_usize = length as usize;
    let mut rgb = vec![0u8; len_usize * n * 3];
    let mut coarse = vec![0u8; len_usize * COARSE_BINS * 2];
    let mut line_energy = vec![0u32; len_usize];
    let stride = frame.width as usize * 4;

    for (line, energy_slot) in line_energy.iter_mut().enumerate() {
        let rgb_base = line * n * 3;
        let mut bin_luma = [0u32; COARSE_BINS];
        let mut bin_edge = [0u32; COARSE_BINS];
        let mut bin_count = [0u32; COARSE_BINS];
        let mut energy = 0u32;
        let mut prev_r = 0u8;
        let mut prev_g = 0u8;
        let mut prev_b = 0u8;

        for i in 0..n {
            let cross_pos = (i as u32 * step).min(usable - 1) as usize;
            let p = match axis {
                CaptureAxis::Vertical => line * stride + cross_pos * 4,
                CaptureAxis::Horizontal => cross_pos * stride + line * 4,
            };
            let r = frame.rgba[p];
            let g = frame.rgba[p + 1];
            let b = frame.rgba[p + 2];
            let dst = rgb_base + i * 3;
            rgb[dst] = r;
            rgb[dst + 1] = g;
            rgb[dst + 2] = b;

            let bin = (i * COARSE_BINS) / n;
            let y_luma = (u32::from(r) * 299 + u32::from(g) * 587 + u32::from(b) * 114) / 1000;
            bin_luma[bin] += y_luma;
            bin_count[bin] += 1;

            if i > 0 {
                let grad = (u32::from(r.abs_diff(prev_r))
                    + u32::from(g.abs_diff(prev_g))
                    + u32::from(b.abs_diff(prev_b)))
                    / 3;
                energy += grad;
                bin_edge[bin] += grad;
            }
            prev_r = r;
            prev_g = g;
            prev_b = b;
        }

        *energy_slot = energy;
        let coarse_base = line * COARSE_BINS * 2;
        for b in 0..COARSE_BINS {
            let cnt = bin_count[b].max(1);
            coarse[coarse_base + b * 2] = (bin_luma[b] / cnt).min(255) as u8;
            coarse[coarse_base + b * 2 + 1] = ((bin_edge[b] * 3) / cnt).min(255) as u8;
        }
    }

    AxisSamples {
        n,
        rgb,
        coarse,
        line_energy,
    }
}

/// 判定两帧同一位置的单线是否严格静止（用于固定顶/底栏检测）。
/// 同时约束平均通道差与明显变化采样点个数，防止宽屏上的短文本行被误判为固定栏。
fn line_is_static(prev: &AxisSamples, next: &AxisSamples, line: u32) -> bool {
    let n = prev.n;
    let base = line as usize * n * 3;
    let mut sum = 0u64;
    let mut changed = 0usize;
    for i in 0..n {
        let p = base + i * 3;
        let dr = prev.rgb[p].abs_diff(next.rgb[p]);
        let dg = prev.rgb[p + 1].abs_diff(next.rgb[p + 1]);
        let db = prev.rgb[p + 2].abs_diff(next.rgb[p + 2]);
        let max_d = dr.max(dg).max(db);
        sum += u64::from(dr) + u64::from(dg) + u64::from(db);
        if max_d > PIXEL_MATCH_TOL {
            changed += 1;
        }
    }
    let mean_x100 = (sum * 100) / ((n as u64) * 3).max(1);
    let max_changed = (n / 250).max(2);
    mean_x100 <= 200 && changed <= max_changed
}

/// 连续帧差分自适应识别沿滚动轴两端的候选固定悬浮栏（Sticky Header / Footer）。
/// 仅作为候选区间，后续须与全帧匹配结果对比，只有显著降低误差时才启用裁剪。
fn detect_sticky_margins(
    prev: &AxisSamples,
    next: &AxisSamples,
    length: u32,
) -> (u32, u32) {
    if length < 16 || prev.n == 0 || prev.n != next.n {
        return (0, 0);
    }
    let mut is_static = Vec::with_capacity(length as usize);
    for line in 0..length {
        is_static.push(line_is_static(prev, next, line));
    }
    let mut start = 0u32;
    while start < length && is_static[start as usize] {
        start += 1;
    }
    if start == length {
        return (0, 0);
    }
    let mut end = 0u32;
    while end < length.saturating_sub(start) && is_static[(length - 1 - end) as usize] {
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
    (sticky_start, sticky_end)
}

#[inline]
fn max_rgb_diff(buf: &[u8], a: usize, b: usize) -> u8 {
    buf[a]
        .abs_diff(buf[b])
        .max(buf[a + 1].abs_diff(buf[b + 1]))
        .max(buf[a + 2].abs_diff(buf[b + 2]))
}

/// 全重叠区精确 RGB 评分：兼顾全局平均差与前景/边缘活跃像素失配率。
#[derive(Debug, Clone, Copy)]
struct OverlapScore {
    mean_diff_x100: u64,
    active_mismatch_x1000: u64,
    active_samples: u64,
    total_samples: u64,
    combined_score: u64,
}

fn eval_overlap_rows(
    prev: &AxisSamples,
    next: &AxisSamples,
    prev_start: u32,
    next_start: u32,
    overlap: u32,
    row_step: u32,
) -> OverlapScore {
    let n = prev.n;
    let row_stride = n * 3;
    let step = row_step.max(1);
    let mut sum_diff = 0u64;
    let mut total_samples = 0u64;
    let mut active_samples = 0u64;
    let mut active_mismatch = 0u64;

    let mut k = 0u32;
    while k < overlap {
        let pl = (prev_start + k) as usize;
        let nl = (next_start + k) as usize;
        let pa_row = pl * row_stride;
        let nb_row = nl * row_stride;
        let has_above = pl > 0 && nl > 0;
        let pa_above = if has_above { (pl - 1) * row_stride } else { pa_row };
        let nb_above = if has_above { (nl - 1) * row_stride } else { nb_row };

        for i in 0..n {
            let off = i * 3;
            let pa = pa_row + off;
            let nb = nb_row + off;
            let dr = prev.rgb[pa].abs_diff(next.rgb[nb]);
            let dg = prev.rgb[pa + 1].abs_diff(next.rgb[nb + 1]);
            let db = prev.rgb[pa + 2].abs_diff(next.rgb[nb + 2]);
            let max_d = dr.max(dg).max(db);
            sum_diff += u64::from(dr) + u64::from(dg) + u64::from(db);

            let mismatched = max_d > PIXEL_MATCH_TOL;
            let active = if mismatched {
                true
            } else {
                let h_edge = i > 0
                    && (max_rgb_diff(&prev.rgb, pa, pa - 3) >= EDGE_GRAD_THRESHOLD
                        || max_rgb_diff(&next.rgb, nb, nb - 3) >= EDGE_GRAD_THRESHOLD);
                if h_edge {
                    true
                } else if has_above {
                    max_rgb_diff(&prev.rgb, pa, pa_above + off) >= EDGE_GRAD_THRESHOLD
                        || max_rgb_diff(&next.rgb, nb, nb_above + off) >= EDGE_GRAD_THRESHOLD
                } else {
                    false
                }
            };
            if active {
                active_samples += 1;
                if mismatched {
                    active_mismatch += 1;
                }
            }
        }
        total_samples += n as u64;
        k += step;
    }

    let mean_diff_x100 = (sum_diff * 100) / (total_samples * 3).max(1);
    let active_mismatch_x1000 = (active_mismatch * 1000)
        .checked_div(active_samples)
        .unwrap_or(0);
    let combined_score = mean_diff_x100.saturating_add(active_mismatch_x1000.saturating_mul(2));
    OverlapScore {
        mean_diff_x100,
        active_mismatch_x1000,
        active_samples,
        total_samples,
        combined_score,
    }
}

fn eval_overlap_delta(
    prev: &AxisSamples,
    next: &AxisSamples,
    range_start: u32,
    range_end: u32,
    delta: u32,
) -> OverlapScore {
    let overlap = range_end.saturating_sub(range_start).saturating_sub(delta);
    let row_step = if overlap > 120 {
        (overlap / 96).max(1)
    } else {
        1
    };
    eval_overlap_rows(
        prev,
        next,
        range_start + delta,
        range_start,
        overlap,
        row_step,
    )
}

/// 粗特征全重叠评分（使用 32 字节/行的分桶亮度+边缘指纹，单次全扫描 < 1ms）。
fn coarse_overlap_cost(
    prev: &AxisSamples,
    next: &AxisSamples,
    range_start: u32,
    range_end: u32,
    delta: u32,
) -> u64 {
    let overlap = range_end.saturating_sub(range_start).saturating_sub(delta);
    if overlap == 0 {
        return u64::MAX;
    }
    let width = COARSE_BINS * 2;
    let row_step = (overlap / 48).clamp(1, 6);
    let mut sum = 0u64;
    let mut rows = 0u64;
    let mut k = 0u32;
    while k < overlap {
        let pa = (range_start + delta + k) as usize * width;
        let nb = (range_start + k) as usize * width;
        for j in 0..width {
            sum += u64::from(prev.coarse[pa + j].abs_diff(next.coarse[nb + j]));
        }
        rows += 1;
        k += row_step;
    }
    (sum * 100) / (rows * width as u64).max(1)
}

/// 接缝邻域二次核验：确保接缝附近（略过最末 4px 视口边缘抗锯齿/淡出区）同样严丝合缝，
/// 既拒绝半屏渲染撕裂帧，又允许 `choose_seam_trim` 自动剔除视口最底端数像素的边缘裁剪瑕疵。
fn verify_seam_band(
    prev: &AxisSamples,
    next: &AxisSamples,
    range_start: u32,
    range_end: u32,
    delta: u32,
) -> bool {
    let overlap = range_end.saturating_sub(range_start).saturating_sub(delta);
    if overlap == 0 {
        return false;
    }
    let edge_skip = if overlap >= 24 { 4 } else { 0 };
    let usable = overlap - edge_skip;
    let band = usable.min(48);
    let prev_start = range_end - edge_skip - band;
    let next_start = range_end - delta - edge_skip - band;
    let seam = eval_overlap_rows(prev, next, prev_start, next_start, band, 1);
    if seam.mean_diff_x100 > SEAM_MAX_MEAN_DIFF_X100 {
        return false;
    }
    if seam.active_samples >= 16 && seam.active_mismatch_x1000 > SEAM_MAX_ACTIVE_MISMATCH_X1000 {
        return false;
    }
    true
}

#[derive(Debug, Clone, Copy)]
struct RangeMatch {
    delta: u32,
    score: OverlapScore,
    zero_stable: bool,
}

/// 在指定动态区 `[range_start, range_end)` 内执行两阶段全重叠区位移匹配：
/// 1. 粗特征（亮度+边缘桶）全范围扫描，筛选 Top-K 局部极小值候选；
/// 2. 精确 RGB 全重叠区复核 + ±3px 逐像素精修 + 前景失配率与接缝一致性校验。
fn match_delta_in_range(
    prev: &AxisSamples,
    next: &AxisSamples,
    range_start: u32,
    range_end: u32,
) -> Option<RangeMatch> {
    let dyn_len = range_end.saturating_sub(range_start);
    if dyn_len < 4 {
        return None;
    }

    // 1) 优先快速判定静止帧（delta = 0）。
    let zero = eval_overlap_delta(prev, next, range_start, range_end, 0);
    if zero.mean_diff_x100 <= 150
        && (zero.active_samples == 0 || zero.active_mismatch_x1000 <= 60)
    {
        return Some(RangeMatch {
            delta: 0,
            score: zero,
            zero_stable: true,
        });
    }

    let min_overlap = (dyn_len / 5).clamp(24, 96).min(dyn_len.saturating_sub(1)).max(1);
    let max_delta = dyn_len.saturating_sub(min_overlap);
    if max_delta == 0 {
        return None;
    }

    // 2) Stage 1：全范围粗搜。
    let delta_step = if max_delta > 240 { 2 } else { 1 };
    let mut coarse_samples: Vec<(u32, u64)> =
        Vec::with_capacity((max_delta / delta_step) as usize + 2);
    let mut d = 1u32;
    while d <= max_delta {
        coarse_samples.push((d, coarse_overlap_cost(prev, next, range_start, range_end, d)));
        d += delta_step;
    }

    // 提取局部极小值（及全局靠前候选），避免只看单一窄条带落入局部伪谷。
    let mut ranked: Vec<(u32, u64)> = Vec::with_capacity(coarse_samples.len());
    for i in 0..coarse_samples.len() {
        let (cd, cost) = coarse_samples[i];
        let left_ok = i == 0 || cost <= coarse_samples[i - 1].1;
        let right_ok = i + 1 == coarse_samples.len() || cost <= coarse_samples[i + 1].1;
        if left_ok && right_ok {
            ranked.push((cd, cost));
        }
    }
    if ranked.is_empty() {
        ranked.extend_from_slice(&coarse_samples);
    }
    ranked.sort_by_key(|&(_, cost)| cost);

    let mut candidates: Vec<u32> = Vec::with_capacity(COARSE_TOP_K + 8);
    for (cd, _) in ranked {
        if candidates.iter().all(|&existing| existing.abs_diff(cd) >= 4) {
            candidates.push(cd);
            if candidates.len() >= COARSE_TOP_K {
                break;
            }
        }
    }
    // 补充若干小位移探测点，防止步长为 2 时漏检极小平滑滚动。
    for probe in [4u32, 8, 12] {
        if probe <= max_delta && !candidates.contains(&probe) {
            candidates.push(probe);
        }
    }

    // 3) Stage 2：精确 RGB 全重叠区复核与 1px 精修。
    let mut eval_cache: Vec<Option<OverlapScore>> = vec![None; max_delta as usize + 1];
    let mut eval_at = |cand: u32| -> OverlapScore {
        let idx = cand as usize;
        if let Some(score) = eval_cache[idx] {
            return score;
        }
        let score = eval_overlap_delta(prev, next, range_start, range_end, cand);
        eval_cache[idx] = Some(score);
        score
    };

    let mut best_d = 0u32;
    let mut best_score: Option<OverlapScore> = None;
    for &cd in &candidates {
        let score = eval_at(cd);
        if best_score.is_none_or(|b| score.combined_score < b.combined_score) {
            best_score = Some(score);
            best_d = cd;
        }
    }
    if best_d == 0 {
        return None;
    }

    // 围绕最优候选 ±3px 做精确 1px 微调（同时在步长 > 1 时核验次优邻域，保证精确且不误放周期纹）。
    let refine_lo = best_d.saturating_sub(3).max(1);
    let refine_hi = (best_d + 3).min(max_delta);
    for probe in refine_lo..=refine_hi {
        let score = eval_at(probe);
        if best_score.is_none_or(|b| score.combined_score < b.combined_score) {
            best_score = Some(score);
            best_d = probe;
        }
    }
    let best = best_score?;

    // 4) 静止次优兜底：轻微局部动画导致 zero 未命中 fast-path 时，若无明显更优位移则判未滚动。
    if zero.mean_diff_x100 <= 800
        && (zero.active_samples == 0 || zero.active_mismatch_x1000 <= 160)
        && (best.combined_score.saturating_add(MATCH_DISTINCT_GAP) >= zero.combined_score
            || zero.combined_score < best.combined_score.saturating_mul(2))
    {
        return Some(RangeMatch {
            delta: 0,
            score: zero,
            zero_stable: false,
        });
    }

    // 5) 严格质量门槛：全局均值差 + 最低活跃纹理量 + 前景失配率 + 接缝邻域一致性。
    let min_active = (best.total_samples / 250).max(16);
    if best.mean_diff_x100 > MATCH_MAX_MEAN_DIFF_X100
        || best.active_samples < min_active
        || best.active_mismatch_x1000 > MATCH_MAX_ACTIVE_MISMATCH_X1000
    {
        return None;
    }
    if !verify_seam_band(prev, next, range_start, range_end, best_d) {
        return None;
    }

    // 6) 唯一性校验：与所有非邻近候选（|d - best_d| > 4）拉开明确差距，拒绝周期重复纹。
    let mut second = u64::MAX;
    for (idx, slot) in eval_cache.iter().enumerate() {
        if idx == 0 || (idx as u32).abs_diff(best_d) <= 4 {
            continue;
        }
        if let Some(score) = slot {
            second = second.min(score.combined_score);
        }
    }
    if second != u64::MAX {
        let gap = second.saturating_sub(best.combined_score);
        // 几乎逐像素全吻合（combined_score <= 15）时，次优只要高出 80+ 即为明确唯一谷底；
        // 否则要求绝对间隔 >= MATCH_DISTINCT_GAP 且次优至少为最优的 2 倍，彻底杜绝周期纹理与弱匹配误拼。
        let distinct = if best.combined_score <= 15 {
            gap >= 80
        } else {
            gap >= MATCH_DISTINCT_GAP && second >= best.combined_score.saturating_mul(2)
        };
        if !distinct {
            return None;
        }
    }

    Some(RangeMatch {
        delta: best_d,
        score: best,
        zero_stable: false,
    })
}

/// 在重叠区尾部寻找最优接缝回退深度 `seam_trim`：
/// 优先落入「两帧完全一致 + 水平梯度能量最低（文本行间空白）」的行，
/// 避免接缝切在字符笔画中间或选区边缘抗锯齿/阴影抖动处。
fn choose_seam_trim(
    prev: &AxisSamples,
    next: &AxisSamples,
    range_start: u32,
    range_end: u32,
    delta: u32,
) -> u32 {
    let overlap = range_end.saturating_sub(range_start).saturating_sub(delta);
    if delta == 0 || overlap < 16 || prev.n == 0 {
        return 0;
    }
    let max_trim = (overlap / 3).min(MAX_SEAM_TRIM);
    let n = prev.n;
    let row_stride = n * 3;
    let mut best_trim = 0u32;
    let mut best_cost = u64::MAX;
    for trim in 0..=max_trim {
        let prev_l = (range_end - 1 - trim) as usize;
        let next_l = (range_end - 1 - trim - delta) as usize;
        let pa = prev_l * row_stride;
        let nb = next_l * row_stride;
        let mut sum = 0u64;
        for j in 0..row_stride {
            sum += u64::from(prev.rgb[pa + j].abs_diff(next.rgb[nb + j]));
        }
        let line_diff_x100 = (sum * 100) / row_stride.max(1) as u64;
        let energy_avg =
            u64::from(prev.line_energy[prev_l] + next.line_energy[next_l]) / (2 * n as u64).max(1);
        let cost = line_diff_x100
            .saturating_mul(4)
            .saturating_add(energy_avg.saturating_mul(12))
            .saturating_add(u64::from(trim));
        if cost < best_cost {
            best_cost = cost;
            best_trim = trim;
            if best_cost == 0 {
                break;
            }
        }
    }
    best_trim
}

/// 自适应条带匹配结果：位移、尾部固定栏厚度、接缝回退深度与静止稳定标记。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct StripMatch {
    pub delta: u32,
    pub sticky_end: u32,
    pub seam_trim: u32,
    pub zero_stable: bool,
}

/// 带固定顶/底栏抗干扰与最优接缝定位的全重叠区匹配。
///
/// 策略：
/// 1. 优先尝试无裁剪全帧匹配，若已达到高精度（无固定栏干扰），直接采用并令 `sticky_end = 0`，
///    彻底杜绝普通白底留白或短文本行被误裁；
/// 2. 仅当全帧匹配失败或误差偏高时，才启用严格逐点静止检测分离固定顶/底栏；
/// 3. 若同时检测到顶/底静态边，优先验证“仅去顶栏”是否已足够干净，避免误把底端空白当固定底栏。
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
    if prev_length < 4 {
        return None;
    }
    let prev_samples = axis_samples(prev, axis);
    let next_samples = axis_samples(next, axis);

    // 1) 优先无裁剪全帧匹配。
    let full = match_delta_in_range(&prev_samples, &next_samples, 0, prev_length);
    if let Some(m) = full {
        if m.delta == 0 {
            return Some(StripMatch {
                delta: 0,
                sticky_end: 0,
                seam_trim: 0,
                zero_stable: m.zero_stable,
            });
        }
        if m.score.mean_diff_x100 <= 250 && m.score.active_mismatch_x1000 <= 80 {
            let seam_trim = choose_seam_trim(&prev_samples, &next_samples, 0, prev_length, m.delta);
            return Some(StripMatch {
                delta: m.delta,
                sticky_end: 0,
                seam_trim,
                zero_stable: false,
            });
        }
    }

    // 2) 存在潜在固定顶/底栏时，做严格静态边缘检测并按需回退裁剪匹配。
    let (sticky_start, sticky_end) =
        detect_sticky_margins(&prev_samples, &next_samples, prev_length);
    let beats_full = |cand: RangeMatch| -> bool {
        match full {
            None => true,
            Some(f) => {
                cand.score.combined_score.saturating_mul(3)
                    <= f.score.combined_score.saturating_mul(2)
                    && cand.score.combined_score.saturating_add(120) <= f.score.combined_score
            }
        }
    };

    // 2a) 若有固定顶栏，先验证“仅裁顶栏、保留底部”是否已能获得干净匹配，避免误裁底端留白。
    if sticky_start > 0 {
        if let Some(m) = match_delta_in_range(&prev_samples, &next_samples, sticky_start, prev_length)
        {
            if m.delta > 0
                && beats_full(m)
                && (sticky_end == 0
                    || (m.score.mean_diff_x100 <= 250 && m.score.active_mismatch_x1000 <= 80))
            {
                let seam_trim = choose_seam_trim(
                    &prev_samples,
                    &next_samples,
                    sticky_start,
                    prev_length,
                    m.delta,
                );
                return Some(StripMatch {
                    delta: m.delta,
                    sticky_end: 0,
                    seam_trim,
                    zero_stable: false,
                });
            }
        }
    }

    // 2b) 存在真正阻碍匹配的固定底/右栏时，裁剪 `[sticky_start, prev_length - sticky_end)`。
    if sticky_end > 0 {
        if let Some(m) = match_delta_in_range(
            &prev_samples,
            &next_samples,
            sticky_start,
            prev_length - sticky_end,
        ) {
            if m.delta > 0 && beats_full(m) {
                return Some(StripMatch {
                    delta: m.delta,
                    sticky_end,
                    seam_trim: 0,
                    zero_stable: false,
                });
            }
        }
    }

    // 3) 固定栏裁剪未显著更优时，回落到已通过校验的全帧匹配。
    full.map(|m| {
        let seam_trim = if m.delta > 0 {
            choose_seam_trim(&prev_samples, &next_samples, 0, prev_length, m.delta)
        } else {
            0
        };
        StripMatch {
            delta: m.delta,
            sticky_end: 0,
            seam_trim,
            zero_stable: m.zero_stable,
        }
    })
}

/// 在 `next` 中寻找 `prev` 末尾对应位置（仅供测试验证位移对齐准确性）。
#[cfg(test)]
pub(crate) fn match_strip_offset(prev: &Frame, next: &Frame, axis: CaptureAxis) -> Option<u32> {
    if prev.width == 0 || prev.height == 0 || next.width != prev.width || next.height != prev.height
    {
        return None;
    }
    let prev_length = axis_length(prev, axis);
    if prev_length < 4 {
        return None;
    }
    let matched = match_strip_adaptive(prev, next, axis)?;
    Some(prev_length.saturating_sub(matched.delta))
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

/// R2 回退段:一次 append 的像素量、固定尾栏/接缝回退元数据与追加前的锚帧。
#[derive(Debug)]
struct Segment {
    amount: u32,
    sticky_end: u32,
    /// 纵向模式下本次拼接覆盖替换的尾部行数（`sticky_end + seam_trim`），回退时从锚帧无损恢复。
    vertical_replace_tail: u32,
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
            // 始终保持 `self.prev` 与当前已拼接画布尾部严格对齐：绝不在失配时静默覆写锚点，
            // 避免丢失中间段落或产生半行截断接缝；待画面落稳或用户略微回滚即可无缝重锁。
            self.no_match_ticks = self.no_match_ticks.saturating_add(1);
            return ScrollTick::NoMatch;
        };
        self.no_match_ticks = 0;
        let delta = matched.delta;
        // 1–3px 多半是光标闪烁或抓屏抖动。记成一段会把「段数」打到几百，图也会错行。
        if delta < MIN_APPEND_DELTA {
            self.unchanged_ticks += 1;
            // 仅在画面几乎逐像素一致时刷新锚帧；存在微小漂移时保留原锚，等待累积满阈值再拼。
            if delta == 0 && matched.zero_stable {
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
        let seam_trim = if self.axis == CaptureAxis::Vertical && sticky_end == 0 && append == delta
        {
            matched
                .seam_trim
                .min(prev_length.saturating_sub(append))
                .min(self.height)
        } else {
            0
        };
        let vertical_replace_tail = sticky_end.saturating_add(seam_trim);
        if self.segments.len() >= MAX_UNDO_SEGMENTS {
            // 栈满丢弃最旧段:回退深度受限,更早已拼接的内容留在图里。
            self.segments.remove(0);
        }
        self.strips += 1;
        let (horiz_trimmed, horiz_prev_tail) =
            self.append_axis(&next, append, sticky_end, seam_trim);
        let fast = delta > (prev_length * 45) / 100;
        // 上一帧此后只供撤销使用,直接转移所有权,不逐段复制整幅选区。
        self.segments.push(Segment {
            amount: append,
            sticky_end,
            vertical_replace_tail,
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

    /// 沿滚动轴追加 `next` 新增的 `amount` 像素（若检测到尾部固定栏 `sticky_end`
    /// 或优选接缝回退 `seam_trim`，则以 `next` 中更干净的对应尾部行无缝覆盖替换）。
    fn append_axis(
        &mut self,
        next: &Frame,
        amount: u32,
        sticky_end: u32,
        seam_trim: u32,
    ) -> (Vec<(usize, u32)>, Option<HorizontalChunk>) {
        if amount == 0 {
            return (Vec::new(), None);
        }
        let result = match self.axis {
            CaptureAxis::Vertical => {
                let stride = self.width as usize * 4;
                let replace_tail = sticky_end.saturating_add(seam_trim);
                if replace_tail > 0 {
                    let drop_bytes = replace_tail as usize * stride;
                    if self.rgba.len() >= drop_bytes {
                        self.rgba.truncate(self.rgba.len() - drop_bytes);
                    }
                    let take_rows = (amount + replace_tail) as usize;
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
                let replace_tail = segment.vertical_replace_tail;
                if replace_tail > 0 {
                    let remove = (segment.amount + replace_tail) as usize * stride;
                    self.rgba.truncate(self.rgba.len().saturating_sub(remove));
                    let tail_start = (segment.anchor.height - replace_tail) as usize * stride;
                    let tail_len = replace_tail as usize * stride;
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

    /// 增量产出实时拼接尾部切片双线性预览（R8）：
    /// - 纵向拼接：保持固定合理宽度（`<= target_width`），当拼接高度超出预览视口比例时自动切片
    ///   跟踪最新拼接尾部（最底端区域），双线性缩采样避免超长图坍缩成细线；
    /// - 横向拼接：保持合理高度并切片跟踪最右端最新拼接尾部，跨列块双线性采样，不拼装整幅原图。
    pub(crate) fn preview_thumbnail(&self, target_width: u32) -> ScrollPreviewThumbnail {
        let max_w = target_width.max(1);
        let max_h = (max_w * 3 / 4).max(1);
        match self.axis {
            CaptureAxis::Vertical => {
                downsample_tail_viewport_rgba(&self.rgba, self.width, self.height, max_w, max_h, 0)
            }
            CaptureAxis::Horizontal => {
                let sw = self.width.max(1);
                let sh = self.height.max(1);
                let dst_h = sh.min(max_h).max(1);
                let scale = f64::from(dst_h) / f64::from(sh);
                let full_scaled_w = (f64::from(sw) * scale).round().max(1.0) as u32;
                let (src_x0, slice_w, dst_w) = if full_scaled_w <= max_w {
                    (0u32, sw, full_scaled_w)
                } else {
                    let slice_w = (f64::from(max_w) / scale)
                        .round()
                        .clamp(1.0, f64::from(sw)) as u32;
                    (sw.saturating_sub(slice_w), slice_w, max_w)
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
                let sample_px = |gx: u32, gy: u32| -> [u8; 4] {
                    if chunks.is_empty() {
                        return [0, 0, 0, 0];
                    }
                    let gx = gx.min(sw - 1);
                    let gy = gy.min(sh - 1) as usize;
                    let ci = offsets.partition_point(|&off| off <= gx).saturating_sub(1);
                    let chunk = chunks[ci.min(chunks.len() - 1)];
                    let lx = gx.saturating_sub(offsets[ci]).min(chunk.width - 1) as usize;
                    let idx = gy * (chunk.stride_width as usize * 4) + lx * 4;
                    if idx + 4 <= chunk.rgba.len() {
                        [
                            chunk.rgba[idx],
                            chunk.rgba[idx + 1],
                            chunk.rgba[idx + 2],
                            chunk.rgba[idx + 3],
                        ]
                    } else {
                        [0, 0, 0, 0]
                    }
                };
                let mut out = vec![0u8; dst_w as usize * dst_h as usize * 4];
                if !chunks.is_empty() {
                    let x_ratio = f64::from(slice_w) / f64::from(dst_w);
                    let y_ratio = f64::from(sh) / f64::from(dst_h);
                    for dy in 0..dst_h {
                        let fy_src = ((f64::from(dy) + 0.5) * y_ratio - 0.5)
                            .clamp(0.0, f64::from(sh.saturating_sub(1)));
                        let y0 = fy_src.floor() as u32;
                        let y1 = (y0 + 1).min(sh - 1);
                        let wy = fy_src - f64::from(y0);
                        let row_off = dy as usize * dst_w as usize * 4;
                        for dx in 0..dst_w {
                            let fx_src = ((f64::from(dx) + 0.5) * x_ratio - 0.5)
                                .clamp(0.0, f64::from(slice_w.saturating_sub(1)));
                            let lx0 = fx_src.floor() as u32;
                            let lx1 = (lx0 + 1).min(slice_w - 1);
                            let wx = fx_src - f64::from(lx0);
                            let gx0 = src_x0 + lx0;
                            let gx1 = src_x0 + lx1;
                            let p00 = sample_px(gx0, y0);
                            let p10 = sample_px(gx1, y0);
                            let p01 = sample_px(gx0, y1);
                            let p11 = sample_px(gx1, y1);
                            let dst = row_off + dx as usize * 4;
                            out[dst..dst + 4]
                                .copy_from_slice(&bilerp_rgba(p00, p10, p01, p11, wx, wy));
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

#[inline]
fn bilerp_rgba(p00: [u8; 4], p10: [u8; 4], p01: [u8; 4], p11: [u8; 4], wx: f64, wy: f64) -> [u8; 4] {
    let w00 = (1.0 - wx) * (1.0 - wy);
    let w10 = wx * (1.0 - wy);
    let w01 = (1.0 - wx) * wy;
    let w11 = wx * wy;
    let mut out = [0u8; 4];
    for c in 0..4 {
        let v = f64::from(p00[c]) * w00
            + f64::from(p10[c]) * w10
            + f64::from(p01[c]) * w01
            + f64::from(p11[c]) * w11;
        out[c] = v.round().clamp(0.0, 255.0) as u8;
    }
    out
}

/// 纵向尾部切片双线性降采样：保持宽度贴近 `max_w`，超出 `max_h` 比例时自动跟踪最底端接缝区域。
fn downsample_tail_viewport_rgba(
    rgba: &[u8],
    src_w: u32,
    src_h: u32,
    max_w: u32,
    max_h: u32,
    revision: u64,
) -> ScrollPreviewThumbnail {
    let max_w = max_w.max(1);
    let max_h = max_h.max(1);
    let sw = src_w.max(1);
    let sh = src_h.max(1);
    let dst_w = sw.min(max_w).max(1);
    let scale = f64::from(dst_w) / f64::from(sw);
    let full_scaled_h = (f64::from(sh) * scale).round().max(1.0) as u32;
    let (src_y0, slice_h, dst_h) = if full_scaled_h <= max_h {
        (0u32, sh, full_scaled_h)
    } else {
        let slice_h = (f64::from(max_h) / scale)
            .round()
            .clamp(1.0, f64::from(sh)) as u32;
        (sh.saturating_sub(slice_h), slice_h, max_h)
    };
    let mut out = vec![0u8; dst_w as usize * dst_h as usize * 4];
    let expected = sw as usize * sh as usize * 4;
    if rgba.len() >= expected {
        let stride = sw as usize * 4;
        let x_ratio = f64::from(sw) / f64::from(dst_w);
        let y_ratio = f64::from(slice_h) / f64::from(dst_h);
        for dy in 0..dst_h {
            let fy_src = ((f64::from(dy) + 0.5) * y_ratio - 0.5)
                .clamp(0.0, f64::from(slice_h.saturating_sub(1)));
            let ly0 = fy_src.floor() as u32;
            let ly1 = (ly0 + 1).min(slice_h - 1);
            let wy = fy_src - f64::from(ly0);
            let row0 = (src_y0 + ly0) as usize * stride;
            let row1 = (src_y0 + ly1) as usize * stride;
            let dst_row = dy as usize * dst_w as usize * 4;
            for dx in 0..dst_w {
                let fx_src = ((f64::from(dx) + 0.5) * x_ratio - 0.5)
                    .clamp(0.0, f64::from(sw.saturating_sub(1)));
                let x0 = fx_src.floor() as usize;
                let x1 = (x0 + 1).min(sw as usize - 1);
                let wx = fx_src - x0 as f64;
                let i00 = row0 + x0 * 4;
                let i10 = row0 + x1 * 4;
                let i01 = row1 + x0 * 4;
                let i11 = row1 + x1 * 4;
                let p00 = [rgba[i00], rgba[i00 + 1], rgba[i00 + 2], rgba[i00 + 3]];
                let p10 = [rgba[i10], rgba[i10 + 1], rgba[i10 + 2], rgba[i10 + 3]];
                let p01 = [rgba[i01], rgba[i01 + 1], rgba[i01 + 2], rgba[i01 + 3]];
                let p11 = [rgba[i11], rgba[i11 + 1], rgba[i11 + 2], rgba[i11 + 3]];
                let d = dst_row + dx as usize * 4;
                out[d..d + 4].copy_from_slice(&bilerp_rgba(p00, p10, p01, p11, wx, wy));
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

/// 控制窗动态重算外框所需的布局上下文：记录显示器集合、选区显示器、选区矩形、
/// 防捕获内嵌权限与初始安全放置，确保 232→308→396 增高与收起时既不溢出屏幕底边，
/// 也不在非防捕获平台上侵入截取区域。
#[derive(Debug, Clone, PartialEq)]
pub struct ControlLayoutContext {
    pub monitors: Vec<MonitorGeom>,
    pub region_monitor: MonitorGeom,
    pub region: RegionSelection,
    pub allow_inside: bool,
    pub initial: ControlPlacement,
    /// 初始放置实际所在的显示器（可能为选区屏或其他显示器）。
    pub control_monitor: MonitorGeom,
}

fn control_placement_with_monitor(
    monitors: &[MonitorGeom],
    region_monitor: &MonitorGeom,
    region: &RegionSelection,
    window: (f64, f64),
    allow_inside: bool,
) -> Option<(ControlPlacement, MonitorGeom)> {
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
            return Some((
                placement_on(region_monitor, x, y, ww, wh),
                region_monitor.clone(),
            ));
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
            return Some((placement_on(other, x, y, ww, wh), other.clone()));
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
            return Some((
                placement_on(region_monitor, x, y, width / scale, wh),
                region_monitor.clone(),
            ));
        }
    }
    // 左侧。
    let width = (rx - mrect.0 - gap).min(full_w);
    if width >= min_w && full_h >= min_h && full_h + 2.0 * gap <= mrect.3 {
        let x = rx - gap - width;
        let y = ry.clamp(mrect.1 + gap, mrect.1 + mrect.3 - full_h - gap);
        if fits((x, y, width, full_h)) {
            return Some((
                placement_on(region_monitor, x, y, width / scale, wh),
                region_monitor.clone(),
            ));
        }
    }
    // 下方:高度受选区下边界限制。
    let height = (mrect.1 + mrect.3 - (ry + rh) - gap).min(full_h);
    let width = full_w.min(mrect.2 - 2.0 * gap);
    if height >= min_h && width >= min_w {
        let y = ry + rh + gap;
        let x = rx.clamp(mrect.0 + gap, mrect.0 + mrect.2 - width - gap);
        if fits((x, y, width, height)) {
            return Some((
                placement_on(region_monitor, x, y, width / scale, height / scale),
                region_monitor.clone(),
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
            return Some((
                placement_on(region_monitor, x, y, width / scale, height / scale),
                region_monitor.clone(),
            ));
        }
    }

    // 4) R8: 防捕获平台允许在单屏全屏/近全屏选区内部右下角安全停靠。
    if allow_inside {
        let avail_w = (mrect.2 - 2.0 * gap).max(0.0);
        let avail_h = (mrect.3 - 2.0 * gap).max(0.0);
        let dock_w = full_w.min(avail_w);
        let dock_h = full_h.min(avail_h);
        if dock_w >= min_w && dock_h >= min_h {
            let margin = gap * 2.0;
            let min_x = mrect.0 + gap;
            let max_x = (mrect.0 + mrect.2 - dock_w - gap).max(min_x);
            let min_y = mrect.1 + gap;
            let max_y = (mrect.1 + mrect.3 - dock_h - gap).max(min_y);
            let x = (rx + rw - dock_w - margin).clamp(min_x, max_x);
            let y = (ry + rh - dock_h - margin).clamp(min_y, max_y);
            let inner_rect = (x, y, dock_w, dock_h);
            if rect_contains(mrect, inner_rect) {
                return Some((
                    placement_on(region_monitor, x, y, dock_w / scale, dock_h / scale),
                    region_monitor.clone(),
                ));
            }
        }
    }
    None
}

/// 控制窗放置:优先贴选区右侧,右侧放不下改左侧、下侧、上侧;都放不下时
/// 放到其他显示器;仍放不下则在本显示器上收缩到可用下限以上贴边。
///
/// 当 `allow_inside == true`（Windows `WDA_EXCLUDEFROMCAPTURE` / macOS
/// `NSWindowSharingType::None` 防捕获保护平台）且选区外部无任何合法空间时，
/// 允许退回选区内部右下角安全停靠（控制窗自身已被平台排除出抓取，不污染拼接图）；
/// 当 `allow_inside == false`（无防捕获保证的平台）时仍严格要求与选区不相交，
/// 放不下返回 `None`。
pub fn control_placement(
    monitors: &[MonitorGeom],
    region_monitor: &MonitorGeom,
    region: &RegionSelection,
    window: (f64, f64),
    allow_inside: bool,
) -> Option<ControlPlacement> {
    control_placement_with_monitor(monitors, region_monitor, region, window, allow_inside)
        .map(|(placement, _)| placement)
}

/// 计算控制窗初始安全放置并构建布局上下文，供后续动态增高/收起安全重定位复用。
pub fn control_layout_context(
    monitors: &[MonitorGeom],
    region_monitor: &MonitorGeom,
    region: &RegionSelection,
    window: (f64, f64),
    allow_inside: bool,
) -> Option<ControlLayoutContext> {
    let (initial, control_monitor) =
        control_placement_with_monitor(monitors, region_monitor, region, window, allow_inside)?;
    Some(ControlLayoutContext {
        monitors: monitors.to_vec(),
        region_monitor: region_monitor.clone(),
        region: *region,
        allow_inside,
        initial,
        control_monitor,
    })
}

fn monitor_for_physical_point<'a>(
    monitors: &'a [MonitorGeom],
    fallback: &'a MonitorGeom,
    point: (f64, f64),
) -> &'a MonitorGeom {
    monitors
        .iter()
        .find(|m| {
            let r = monitor_rect(m);
            point.0 >= r.0 && point.0 < r.0 + r.2 && point.1 >= r.1 && point.1 < r.1 + r.3
        })
        .unwrap_or(fallback)
}

fn clamp_cross_span(
    min_edge: f64,
    span: f64,
    gap: f64,
    base_start: f64,
    base_len: f64,
    desired_len: f64,
) -> (f64, f64) {
    let span = span.max(1.0);
    let avail = if span >= 2.0 * gap + base_len.min(desired_len) {
        (span - 2.0 * gap).max(1.0)
    } else {
        span
    };
    let len = desired_len.min(avail).min(span).max(1.0);
    let pad = gap.min((span - len).max(0.0) / 2.0);
    let lo = if base_start < min_edge + pad {
        base_start.max(min_edge)
    } else {
        min_edge + pad
    };
    let hi = (min_edge + span - len - pad)
        .min(min_edge + span - len)
        .max(lo);
    (base_start.clamp(lo, hi), len)
}

/// R8: 按目标逻辑宽高 `(desired_width, desired_height)` 为长截图控制窗计算安全外框
/// （物理原点 + 逻辑宽高）：
/// - `allow_inside == true`（Win/macOS 防捕获平台）：钳制目标宽高在所在显示器可用空间内
///   （扣除上下/左右 `CONTROL_GAP`），确保 `y >= monitor_top + gap` 且底边严格
///   `<= monitor_bottom - gap`；底边不足时自动向上平移 `y`，保障 232→308→396 底部操作栏始终可见；
/// - `allow_inside == false`（Linux 等非防捕获平台）：严格满足显示器边界内且与 `region_rect`
///   零相交；优先在当前不相交侧保持锚点并按安全空间钳制（上方向上延展、左侧向左延展、
///   右侧/下方严格不越界），若当前侧放不下完整期望尺寸且未手动拖动，则尝试按目标尺寸重算
///   `control_placement(..., false)` 寻找可容纳完整尺寸的新安全位置，否则保持当前安全不相交空间。
pub fn resize_control_placement(
    ctx: &ControlLayoutContext,
    desired_width: f64,
    desired_height: f64,
    manual_physical_origin: Option<(f64, f64)>,
) -> ControlPlacement {
    let desired_w = if desired_width.is_finite() && desired_width > 0.0 {
        desired_width
    } else {
        ctx.initial.width.max(1.0)
    };
    let desired_h = if desired_height.is_finite() && desired_height > 0.0 {
        desired_height
    } else {
        ctx.initial.height.max(1.0)
    };
    let region_rect: PhysicalRect = (
        ctx.region_monitor.physical_x as f64 + ctx.region.x as f64,
        ctx.region_monitor.physical_y as f64 + ctx.region.y as f64,
        ctx.region.width as f64,
        ctx.region.height as f64,
    );

    if ctx.allow_inside {
        let monitor = manual_physical_origin
            .map(|pt| monitor_for_physical_point(&ctx.monitors, &ctx.control_monitor, pt))
            .unwrap_or(&ctx.control_monitor);
        let scale = monitor_scale(monitor);
        let mrect = monitor_rect(monitor);
        let gap = CONTROL_GAP * scale;
        let avail_w = (mrect.2 - 2.0 * gap).max(1.0).min(mrect.2.max(1.0));
        let avail_h = (mrect.3 - 2.0 * gap).max(1.0).min(mrect.3.max(1.0));
        let target_w = (desired_w * scale).min(avail_w);
        let target_h = (desired_h * scale).min(avail_h);
        let pad_x = gap.min((mrect.2 - target_w).max(0.0) / 2.0);
        let pad_y = gap.min((mrect.3 - target_h).max(0.0) / 2.0);
        let min_x = mrect.0 + pad_x;
        let max_x = (mrect.0 + mrect.2 - target_w - pad_x).max(min_x);
        let min_y = mrect.1 + pad_y;
        let max_y = (mrect.1 + mrect.3 - target_h - pad_y).max(min_y);

        let (x, y) = if let Some((mx, my)) = manual_physical_origin {
            (mx.clamp(min_x, max_x), my.clamp(min_y, max_y))
        } else {
            let init_scale = monitor_scale(&ctx.control_monitor);
            let init_bottom = ctx.initial.physical_y + ctx.initial.height * init_scale;
            let placed_above_region = monitor_rect(monitor) == monitor_rect(&ctx.region_monitor)
                && init_bottom <= region_rect.1 + 0.5;
            let desired_y = if placed_above_region {
                init_bottom - target_h
            } else {
                ctx.initial.physical_y
            };
            (
                ctx.initial.physical_x.clamp(min_x, max_x),
                desired_y.clamp(min_y, max_y),
            )
        };
        return placement_on(monitor, x, y, target_w / scale, target_h / scale);
    }

    // 非防捕获平台（allow_inside == false）：绝不得与 region_rect 相交或越出显示器。
    let (base_monitor, base_rect) = if let Some((mx, my)) = manual_physical_origin {
        let mon = monitor_for_physical_point(&ctx.monitors, &ctx.control_monitor, (mx, my));
        let s = monitor_scale(mon);
        let probe = (mx, my, ctx.initial.width * s, ctx.initial.height * s);
        if !rects_intersect(probe, region_rect) {
            (mon, probe)
        } else {
            let s0 = monitor_scale(&ctx.control_monitor);
            (
                &ctx.control_monitor,
                (
                    ctx.initial.physical_x,
                    ctx.initial.physical_y,
                    ctx.initial.width * s0,
                    ctx.initial.height * s0,
                ),
            )
        }
    } else {
        let s0 = monitor_scale(&ctx.control_monitor);
        (
            &ctx.control_monitor,
            (
                ctx.initial.physical_x,
                ctx.initial.physical_y,
                ctx.initial.width * s0,
                ctx.initial.height * s0,
            ),
        )
    };

    let scale = monitor_scale(base_monitor);
    let mrect = monitor_rect(base_monitor);
    let gap = CONTROL_GAP * scale;
    let des_w = desired_w * scale;
    let des_h = desired_h * scale;
    let (rx, ry, rw, rh) = region_rect;

    let in_place: Option<PhysicalRect> = if !rects_intersect(mrect, region_rect) {
        let (x, w) = clamp_cross_span(mrect.0, mrect.2, gap, base_rect.0, base_rect.2, des_w);
        let (y, h) = clamp_cross_span(mrect.1, mrect.3, gap, base_rect.1, base_rect.3, des_h);
        Some((x, y, w, h))
    } else if base_rect.0 >= rx + rw {
        // 位于选区右侧：绝不向左越过 rx + rw (+ gap)，绝不超出显示器右缘。
        let min_safe_left = rx + rw + gap;
        let safe_left = if base_rect.0 >= min_safe_left {
            min_safe_left
        } else {
            base_rect.0
        };
        let avail_w = (mrect.0 + mrect.2 - safe_left).max(0.0);
        if avail_w >= 1.0 {
            let w = des_w.min(avail_w);
            let max_x = (mrect.0 + mrect.2 - w).max(safe_left);
            let x = base_rect.0.clamp(safe_left, max_x);
            let (y, h) = clamp_cross_span(mrect.1, mrect.3, gap, base_rect.1, base_rect.3, des_h);
            Some((x, y, w, h))
        } else {
            None
        }
    } else if base_rect.0 + base_rect.2 <= rx {
        // 位于选区左侧：锚定右侧边界向左延展，绝不向右越过 rx (- gap)。
        let max_safe_right = rx - gap;
        let base_right = base_rect.0 + base_rect.2;
        let safe_right = if base_right <= max_safe_right {
            max_safe_right
        } else {
            base_right
        };
        let avail_w = (safe_right - mrect.0).max(0.0);
        if avail_w >= 1.0 {
            let w = des_w.min(avail_w);
            let anchor_right = base_right.min(safe_right);
            let max_x = (safe_right - w).max(mrect.0);
            let x = (anchor_right - w).clamp(mrect.0, max_x);
            let (y, h) = clamp_cross_span(mrect.1, mrect.3, gap, base_rect.1, base_rect.3, des_h);
            Some((x, y, w, h))
        } else {
            None
        }
    } else if base_rect.1 + base_rect.3 <= ry {
        // 位于选区上方：锚定底边向上延展，绝不向下侵入选区。
        let max_safe_bottom = ry - gap;
        let base_bottom = base_rect.1 + base_rect.3;
        let safe_bottom = if base_bottom <= max_safe_bottom {
            max_safe_bottom
        } else {
            base_bottom
        };
        let avail_h = (safe_bottom - mrect.1).max(0.0);
        if avail_h >= 1.0 {
            let h = des_h.min(avail_h);
            let anchor_bottom = base_bottom.min(safe_bottom);
            let max_y = (safe_bottom - h).max(mrect.1);
            let y = (anchor_bottom - h).clamp(mrect.1, max_y);
            let (x, w) = clamp_cross_span(mrect.0, mrect.2, gap, base_rect.0, base_rect.2, des_w);
            Some((x, y, w, h))
        } else {
            None
        }
    } else if base_rect.1 >= ry + rh {
        // 位于选区下方：绝不向上侵入选区，绝不超出显示器底边。
        let min_safe_top = ry + rh + gap;
        let safe_top = if base_rect.1 >= min_safe_top {
            min_safe_top
        } else {
            base_rect.1
        };
        let avail_h = (mrect.1 + mrect.3 - safe_top).max(0.0);
        if avail_h >= 1.0 {
            let h = des_h.min(avail_h);
            let max_y = (mrect.1 + mrect.3 - h).max(safe_top);
            let y = base_rect.1.clamp(safe_top, max_y);
            let (x, w) = clamp_cross_span(mrect.0, mrect.2, gap, base_rect.0, base_rect.2, des_w);
            Some((x, y, w, h))
        } else {
            None
        }
    } else {
        None
    };

    let valid_in_place = in_place
        .filter(|&r| rect_contains(mrect, r) && !rects_intersect(r, region_rect))
        .map(|r| placement_on(base_monitor, r.0, r.1, r.2 / scale, r.3 / scale));

    if let Some(candidate) = valid_in_place {
        let fits_full = candidate.width + 0.5 >= desired_w && candidate.height + 0.5 >= desired_h;
        if fits_full || manual_physical_origin.is_some() {
            return candidate;
        }
        // 当前安全侧无法容纳完整期望尺寸时，仅当存在另一侧或其他显示器可完整容纳
        // (desired_w, desired_h) 且零相交时才迁移；否则保留当前锚点与安全钳制尺寸。
        if let Some((recomputed, _)) = control_placement_with_monitor(
            &ctx.monitors,
            &ctx.region_monitor,
            &ctx.region,
            (desired_w, desired_h),
            false,
        ) {
            if recomputed.width + 0.5 >= desired_w && recomputed.height + 0.5 >= desired_h {
                return recomputed;
            }
        }
        return candidate;
    }

    control_placement(
        &ctx.monitors,
        &ctx.region_monitor,
        &ctx.region,
        (desired_w, desired_h),
        false,
    )
    .unwrap_or(ctx.initial)
}

fn set_control_layout(layout: Option<ControlLayoutContext>) {
    *LAST_CONTROL_LAYOUT
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = layout;
}

/// 读取当前活跃长截图控制窗的布局上下文。
pub fn control_layout() -> Option<ControlLayoutContext> {
    LAST_CONTROL_LAYOUT
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
}

/// 按当前活跃长截图控制窗布局上下文计算目标逻辑尺寸下的安全外框。
pub fn current_control_placement_for_size(
    desired_width: f64,
    desired_height: f64,
    manual_physical_origin: Option<(f64, f64)>,
) -> Option<ControlPlacement> {
    let ctx = control_layout()?;
    Some(resize_control_placement(
        &ctx,
        desired_width,
        desired_height,
        manual_physical_origin,
    ))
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
    let max_h = (PREVIEW_MAX_EDGE * 3 / 4).max(1);
    let thumb = downsample_tail_viewport_rgba(rgba, width, height, PREVIEW_MAX_EDGE, max_h, rev);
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

/// 当前自动滚动速度档位（R8）。
pub fn auto_scroll_speed() -> AutoScrollSpeed {
    AutoScrollSpeed::from_u8(SCROLL_AUTO_SPEED.load(Ordering::SeqCst))
}

/// 切换自动滚动速度档位（慢 / 中 / 快，会话中实时生效）。
pub fn set_auto_scroll_speed(speed: AutoScrollSpeed) {
    SCROLL_AUTO_SPEED.store(speed.as_u8(), Ordering::SeqCst);
    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    highlight::set_auto_scroll_speed(speed);
}

/// Windows 自动滚动 `PostMessageW` 无画面变化时是否应切换至 `SendInput` 回退注入。
pub(crate) fn should_enable_send_input_fallback(
    auto_active: bool,
    unchanged_while_auto: u32,
    already_enabled: bool,
) -> bool {
    auto_active && !already_enabled && unchanged_while_auto >= SEND_INPUT_FALLBACK_AFTER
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
        highlight::set_auto_scroll_speed(auto_scroll_speed());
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
    let layout = control_layout_context(
        monitors,
        monitor,
        region,
        (CONTROL_WIDTH, CONTROL_HEIGHT),
        host.control_window_protected(),
    )
    .ok_or_else(|| CaptureError::unavailable("error.capture.scroll_no_space"))?;
    set_control_layout(Some(layout.clone()));
    host.open_scroll_control(&layout.initial)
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
    set_control_layout(None);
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
    let mut auto_scroll_cooldown: u8 = 0;
    let mut unchanged_while_auto: u32 = 0;
    let mut send_input_fallback_enabled = false;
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
                auto_scroll_cooldown = 0;
                #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
                highlight::set_auto_scroll_hold(false);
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
            auto_scroll_cooldown = 0;
            #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
            highlight::set_auto_scroll_hold(false);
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
                let auto_active = auto_scroll_armed
                    && SCROLL_AUTO_ENABLED.load(Ordering::SeqCst)
                    && auto_scroll_cooldown == 0;
                if auto_active {
                    unchanged_while_auto = unchanged_while_auto.saturating_add(1);
                    if should_enable_send_input_fallback(
                        auto_active,
                        unchanged_while_auto,
                        send_input_fallback_enabled,
                    ) {
                        send_input_fallback_enabled = true;
                        #[cfg(windows)]
                        highlight::set_send_input_fallback(true);
                    }
                } else {
                    unchanged_while_auto = 0;
                }
                auto_scroll_cooldown = auto_scroll_cooldown.saturating_sub(1);
                #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
                highlight::set_auto_scroll_hold(auto_scroll_cooldown > 0);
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
                unchanged_while_auto = 0;
                if fast {
                    // 单步位移较大时短暂停顿自动滚轮 2 拍，让平滑滚动动画彻底落稳再滚下一格。
                    auto_scroll_cooldown = 2;
                } else {
                    auto_scroll_cooldown = auto_scroll_cooldown.saturating_sub(1);
                }
                #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
                highlight::set_auto_scroll_hold(auto_scroll_cooldown > 0);
                update_preview(&stitcher);
                emit_status(status_from(&stitcher, if fast { "fast" } else { "running" }));
            }
            ScrollTick::NoMatch => {
                // 画面未对齐期间立即暂停自动滚轮，防止越滚越远永久丢段。
                #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
                highlight::set_auto_scroll_hold(true);
                emit_status(status_from(&stitcher, "no_match"));
            }
            ScrollTick::LimitReached => {
                #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
                highlight::set_auto_scroll_hold(true);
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

    fn with_sticky_footer(mut frame: Frame, footer_rows: u32, color: u8) -> Frame {
        let start = frame.height.saturating_sub(footer_rows) as usize;
        for y in start..frame.height as usize {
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

    /// 构造高留白白底文档（模拟终端/对话/代码页）：绝大部分为纯白，仅左侧稀疏分布短标题、
    /// 重复前缀（模拟 `• Thought for ...` / `• Ran (...)`）以及大段空白行间距。
    fn sparse_light_document(width: u32, height: u32) -> Frame {
        let mut rgba = vec![255u8; width as usize * height as usize * 4];
        let mut draw_glyph_block = |x0: u32, y0: u32, w: u32, h: u32, rgb: [u8; 3]| {
            for y in y0..(y0 + h).min(height) {
                for x in x0..(x0 + w).min(width) {
                    let i = (y as usize * width as usize + x as usize) * 4;
                    rgba[i] = rgb[0];
                    rgba[i + 1] = rgb[1];
                    rgba[i + 2] = rgb[2];
                }
            }
        };
        // 每 38px 放一行稀疏文本（含 24px 空白间距），部分行共享相同左侧前缀但右侧内容不同。
        let mut y = 20u32;
        let mut idx = 0u32;
        while y + 14 < height {
            // 重复前缀（类似 `• Thought for` / `• Ran`）
            let accent = if idx % 3 == 0 {
                [0x22, 0x8B, 0x22]
            } else {
                [0x40, 0x48, 0x58]
            };
            draw_glyph_block(16, y + 3, 6, 6, accent);
            for c in 0..10u32 {
                draw_glyph_block(28 + c * 9, y + 1 + (c % 2), 5, 10, [48, 52, 60]);
            }
            // 每行独特的文本指纹（长短不一，包含仅有少量字的短标题）
            let words = if idx % 5 == 0 { 3 } else { 8 + (idx % 12) };
            for w_idx in 0..words {
                let seed = idx.wrapping_mul(37).wrapping_add(w_idx.wrapping_mul(19));
                let bx = 130 + w_idx * 26 + (seed % 5);
                if bx + 18 >= width {
                    break;
                }
                let bh = 6 + (seed % 7);
                let bw = 4 + (seed % 11);
                let ink = [
                    (30 + (seed % 40)) as u8,
                    (35 + ((seed * 3) % 45)) as u8,
                    (40 + ((seed * 7) % 90)) as u8,
                ];
                draw_glyph_block(bx, y + (12 - bh) / 2, bw, bh, ink);
            }
            y += if idx % 4 == 0 { 52 } else { 36 };
            idx += 1;
        }
        Frame {
            width,
            height,
            rgba,
            scale: 1.0,
        }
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

        // 2) Sticky fixed header & footer do not corrupt vertical delta matching.
        let s0 = with_sticky_header(viewport(&doc, 0, 200), 24, 240);
        let s1 = with_sticky_header(viewport(&doc, 50, 200), 24, 240);
        let mut sticky = Stitcher::new(s0, CaptureAxis::Vertical, 2000);
        assert_eq!(sticky.tick(s1), ScrollTick::Appended { fast: false });
        assert_eq!(sticky.height(), 250);

        let sf0 = with_sticky_footer(viewport(&doc, 0, 200), 28, 220);
        let sf1 = with_sticky_footer(viewport(&doc, 50, 200), 28, 220);
        let mut sticky_footer = Stitcher::new(sf0, CaptureAxis::Vertical, 2000);
        assert_eq!(sticky_footer.tick(sf1), ScrollTick::Appended { fast: false });
        assert_eq!(sticky_footer.height(), 250);
        assert!(sticky_footer.undo_last_segment());
        assert_eq!(sticky_footer.height(), 200);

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

        // 4) Unrelated frames report NoMatch without corrupting anchor; resuming from an
        // overlapping continuation stitches seamlessly with zero missing content.
        let mut miss = Stitcher::new(viewport(&doc, 0, 180), CaptureAxis::Vertical, 2000);
        for _ in 0..6 {
            assert_eq!(miss.tick(flat(160, 180, 100)), ScrollTick::NoMatch);
        }
        assert!(!miss.scrolled());
        assert_eq!(
            miss.tick(viewport(&doc, 60, 180)),
            ScrollTick::Appended { fast: false }
        );
        assert_eq!(miss.into_frame().rgba, viewport(&doc, 0, 240).rgba);

        // 5) Sparse light-background text page with repeated prefixes, short headings,
        // transient unmatchable jumps, and noisy bottom edge stitches bit-exact without
        // false matches, line slicing, or dropped paragraphs.
        let sparse = sparse_light_document(960, 1400);
        let mut s = Stitcher::new(viewport(&sparse, 0, 420), CaptureAxis::Vertical, 4000);
        // Step 1: normal scroll across repeated prefixes & blank margins.
        assert_eq!(
            s.tick(viewport(&sparse, 140, 420)),
            ScrollTick::Appended { fast: false }
        );
        // Step 2: huge unmatchable jump (no overlap with y=140..560) must be rejected repeatedly
        // and must NOT overwrite the anchor or drop the middle section!
        for _ in 0..5 {
            assert_eq!(s.tick(viewport(&sparse, 920, 420)), ScrollTick::NoMatch);
        }
        // Step 3: once scroll settles back into overlap (even large ~60% jump), resumes cleanly!
        assert_eq!(
            s.tick(viewport(&sparse, 390, 420)),
            ScrollTick::Appended { fast: true }
        );
        // Step 4: continue to y=580 and verify the entire 1000px stitched document is bit-exact.
        assert_eq!(
            s.tick(viewport(&sparse, 580, 420)),
            ScrollTick::Appended { fast: true }
        );
        let final_sparse = s.into_frame();
        assert_eq!(final_sparse.height, 1000);
        assert_eq!(final_sparse.rgba, viewport(&sparse, 0, 1000).rgba);

        // Step 5: seam snapping replaces a slightly corrupted/clipped 2px bottom edge of prev
        // with the clean interior pixels from next, and undo restores cleanly.
        let mut noisy_f0 = viewport(&sparse, 0, 420);
        let row_bytes = noisy_f0.width as usize * 4;
        for y in 418..420 {
            for x in 0..noisy_f0.width as usize {
                let p = y * row_bytes + x * 4;
                noisy_f0.rgba[p] = 220;
                noisy_f0.rgba[p + 1] = 220;
                noisy_f0.rgba[p + 2] = 220;
            }
        }
        let mut seam_s = Stitcher::new(noisy_f0, CaptureAxis::Vertical, 4000);
        assert_eq!(
            seam_s.tick(viewport(&sparse, 140, 420)),
            ScrollTick::Appended { fast: false }
        );
        let cleaned = seam_s.into_frame();
        assert_eq!(cleaned.height, 560);
        assert_eq!(cleaned.rgba, viewport(&sparse, 0, 560).rgba);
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
            false,
        )
        .expect("must fit beside region");
        let placed_phys = physical_rect(&primary, placed.x, placed.y, placed.width, placed.height);
        let region_phys = (100.0, 100.0, 800.0, 600.0);
        assert!(!rects_intersect(placed_phys, region_phys));

        // Fullscreen region on primary falls back to secondary monitor, or None if alone and allow_inside=false.
        let full = RegionSelection {
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
        };
        assert!(control_placement(
            std::slice::from_ref(&primary),
            &primary,
            &full,
            (CONTROL_WIDTH, CONTROL_HEIGHT),
            false
        )
        .is_none());

        // R8: allow_inside=true allows safe inner docking on single fullscreen monitor (protected platforms).
        let docked = control_placement(
            std::slice::from_ref(&primary),
            &primary,
            &full,
            (CONTROL_WIDTH, CONTROL_HEIGHT),
            true,
        )
        .expect("protected platform must dock inside fullscreen region");
        let docked_phys = physical_rect(&primary, docked.x, docked.y, docked.width, docked.height);
        assert!(rect_contains(monitor_rect(&primary), docked_phys));
        assert!(docked.width >= MIN_CONTROL_WIDTH && docked.height >= MIN_CONTROL_HEIGHT);

        let fallback = control_placement(
            &[primary.clone(), secondary.clone()],
            &primary,
            &full,
            (CONTROL_WIDTH, CONTROL_HEIGHT),
            false,
        )
        .expect("must fall back to secondary monitor");
        assert!(fallback.physical_x >= secondary.physical_x as f64);
    }

    #[test]
    fn scroll_tail_viewport_preview_caps_and_auto_scroll_speed() {
        // 1) R8: MAX_STITCH_LENGTH >= 30_000 and pixel cap protects ultra-wide captures.
        const { assert!(MAX_STITCH_LENGTH >= 30_000) };
        assert_eq!(stitch_cap_height(1920), 30_000);
        assert!(stitch_cap_height(3840) > 12_000 && stitch_cap_height(3840) < 30_000);

        // 2) R8: AutoScrollSpeed ordering & SendInput fallback trigger policy.
        assert!(AutoScrollSpeed::Slow.interval_ms() > AutoScrollSpeed::Medium.interval_ms());
        assert!(AutoScrollSpeed::Medium.interval_ms() > AutoScrollSpeed::Fast.interval_ms());
        assert!(AutoScrollSpeed::Fast.wheel_steps() >= AutoScrollSpeed::Medium.wheel_steps());
        assert!(!should_enable_send_input_fallback(false, 10, false));
        assert!(!should_enable_send_input_fallback(true, SEND_INPUT_FALLBACK_AFTER - 1, false));
        assert!(should_enable_send_input_fallback(true, SEND_INPUT_FALLBACK_AFTER, false));
        assert!(!should_enable_send_input_fallback(true, SEND_INPUT_FALLBACK_AFTER, true));

        // 3) R8: Vertical tail-slice preview stays fixed target width (no thin-sliver collapse)
        // and displays the bottommost tail region rather than the top.
        let (w, h) = (600u32, 2400u32);
        let mut rgba = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            // Top half bright red, bottom half bright blue so tail vs head is unmistakable.
            let color = if y < h / 2 {
                [230, 30, 30, 255]
            } else {
                [30, 80, 235, 255]
            };
            for x in 0..w {
                let p = (y as usize * w as usize + x as usize) * 4;
                rgba[p..p + 4].copy_from_slice(&color);
            }
        }
        let tall = Frame {
            width: w,
            height: h,
            rgba,
            scale: 1.0,
        };
        let stitcher = Stitcher::new(tall, CaptureAxis::Vertical, MAX_STITCH_LENGTH);
        let thumb = stitcher.preview_thumbnail(PREVIEW_MAX_EDGE);
        assert_eq!(thumb.width, PREVIEW_MAX_EDGE);
        assert!(thumb.height >= 120 && thumb.height <= PREVIEW_MAX_EDGE);
        let mid = ((thumb.height / 2) * thumb.width + thumb.width / 2) as usize * 4;
        assert!(
            thumb.rgba[mid + 2] > 200 && thumb.rgba[mid] < 60,
            "vertical tail preview should show bottom blue tail, got {:?}",
            &thumb.rgba[mid..mid + 4]
        );

        // 4) Horizontal tail-slice preview tracks the rightmost tail without collapsing height.
        let (hw, hh) = (2400u32, 300u32);
        let mut hrgba = vec![0u8; (hw * hh * 4) as usize];
        for y in 0..hh {
            for x in 0..hw {
                let color = if x < hw / 2 {
                    [230, 30, 30, 255]
                } else {
                    [30, 210, 80, 255]
                };
                let p = (y as usize * hw as usize + x as usize) * 4;
                hrgba[p..p + 4].copy_from_slice(&color);
            }
        }
        let wide = Frame {
            width: hw,
            height: hh,
            rgba: hrgba,
            scale: 1.0,
        };
        let h_stitcher = Stitcher::new(wide, CaptureAxis::Horizontal, MAX_STITCH_LENGTH);
        let h_thumb = h_stitcher.preview_thumbnail(PREVIEW_MAX_EDGE);
        assert_eq!(h_thumb.width, PREVIEW_MAX_EDGE);
        assert!(h_thumb.height >= 120);
        let hmid = ((h_thumb.height / 2) * h_thumb.width + h_thumb.width / 2) as usize * 4;
        assert!(
            h_thumb.rgba[hmid + 1] > 180 && h_thumb.rgba[hmid] < 60,
            "horizontal tail preview should show rightmost green tail, got {:?}",
            &h_thumb.rgba[hmid..hmid + 4]
        );
    }

    #[test]
    fn scroll_control_dynamic_resize_clamps_fullscreen_dock_and_keeps_disjoint_safe() {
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
        let retina = MonitorGeom {
            id: "m-retina".into(),
            logical_x: 0,
            logical_y: 0,
            logical_width: 1440,
            logical_height: 900,
            physical_x: 0,
            physical_y: 0,
            physical_width: 2880,
            physical_height: 1800,
            scale: 2.0,
        };

        // (a) R8: Win/macOS 防捕获平台全屏右下角停靠，232 → 308 → 396 向上平移且底边严格 <= monitor_bottom - gap。
        let full = RegionSelection {
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
        };
        let ctx_full = control_layout_context(
            std::slice::from_ref(&primary),
            &primary,
            &full,
            (CONTROL_WIDTH, CONTROL_HEIGHT),
            true,
        )
        .expect("fullscreen protected dock layout");
        let p232 = resize_control_placement(&ctx_full, CONTROL_WIDTH, 232.0, None);
        let p308 = resize_control_placement(&ctx_full, CONTROL_WIDTH, 308.0, None);
        let p396 = resize_control_placement(&ctx_full, CONTROL_WIDTH, 396.0, None);
        let gap = CONTROL_GAP * primary.scale;
        let mon_top = primary.physical_y as f64;
        let mon_bottom = (primary.physical_y + primary.physical_height as i32) as f64;
        assert!(p308.physical_y < p232.physical_y, "308 must shift upward from 232");
        assert!(p396.physical_y < p308.physical_y, "396 must shift upward from 308");
        for (label, p, expected_h) in [("232", p232, 232.0), ("308", p308, 308.0), ("396", p396, 396.0)] {
            assert_eq!(p.width, CONTROL_WIDTH, "{label} width");
            assert_eq!(p.height, expected_h, "{label} height");
            assert!(p.physical_y >= mon_top + gap, "{label} top inside monitor + gap");
            assert!(
                p.physical_y + p.height * primary.scale <= mon_bottom - gap + 1e-6,
                "{label} bottom must stay <= monitor_bottom - gap, got {}",
                p.physical_y + p.height * primary.scale
            );
            assert!(rect_contains(
                monitor_rect(&primary),
                (p.physical_x, p.physical_y, p.width, p.height)
            ));
        }

        // Retina 2x 全屏右下角停靠同样满足物理像素边界与 gap 约束。
        let full_retina = RegionSelection {
            x: 0,
            y: 0,
            width: 2880,
            height: 1800,
        };
        let ctx_retina = control_layout_context(
            std::slice::from_ref(&retina),
            &retina,
            &full_retina,
            (CONTROL_WIDTH, CONTROL_HEIGHT),
            true,
        )
        .expect("retina fullscreen dock");
        let r396 = resize_control_placement(&ctx_retina, CONTROL_WIDTH, 396.0, None);
        let rgap = CONTROL_GAP * retina.scale;
        assert!(r396.physical_y >= rgap);
        assert!(r396.physical_y + r396.height * retina.scale <= 1800.0 - rgap + 1e-6);

        // 矮屏（360px）防捕获模式下目标高度 396 被安全钳制在可用高度内。
        let short_mon = MonitorGeom {
            id: "short".into(),
            logical_x: 0,
            logical_y: 0,
            logical_width: 800,
            logical_height: 360,
            physical_x: 0,
            physical_y: 0,
            physical_width: 800,
            physical_height: 360,
            scale: 1.0,
        };
        let short_full = RegionSelection {
            x: 0,
            y: 0,
            width: 800,
            height: 360,
        };
        let ctx_short = control_layout_context(
            std::slice::from_ref(&short_mon),
            &short_mon,
            &short_full,
            (CONTROL_WIDTH, CONTROL_HEIGHT),
            true,
        )
        .expect("short monitor dock");
        let s396 = resize_control_placement(&ctx_short, CONTROL_WIDTH, 396.0, None);
        assert!(s396.height <= 340.0 + 1e-6);
        assert!(s396.physical_y >= CONTROL_GAP);
        assert!(s396.physical_y + s396.height <= 360.0 - CONTROL_GAP + 1e-6);

        // (b-1) 非防捕获平台（allow_inside=false）置于选区上方（宽裕空间与紧缩空间）：
        // 增高至 308/396 必须向上延展或钳制，绝不向下侵入选区或越出屏幕顶边。
        let region_below_roomy = RegionSelection {
            x: 0,
            y: 420,
            width: 1920,
            height: 660,
        };
        let ctx_above_roomy = control_layout_context(
            std::slice::from_ref(&primary),
            &primary,
            &region_below_roomy,
            (CONTROL_WIDTH, CONTROL_HEIGHT),
            false,
        )
        .expect("placed above region");
        assert!(ctx_above_roomy.initial.physical_y + ctx_above_roomy.initial.height <= 420.0);
        let region_roomy_rect = (0.0, 420.0, 1920.0, 660.0);
        for target_h in [308.0, 396.0] {
            let resized = resize_control_placement(&ctx_above_roomy, CONTROL_WIDTH, target_h, None);
            let rect = (resized.physical_x, resized.physical_y, resized.width, resized.height);
            assert_eq!(resized.height, target_h);
            assert!(rect_contains(monitor_rect(&primary), rect));
            assert!(
                !rects_intersect(rect, region_roomy_rect),
                "expanded control above region must never intersect region: {rect:?}"
            );
            assert!(resized.physical_y + resized.height <= 420.0 - CONTROL_GAP + 1e-6);
        }

        let region_below_tight = RegionSelection {
            x: 0,
            y: 260,
            width: 1920,
            height: 820,
        };
        let ctx_above_tight = control_layout_context(
            std::slice::from_ref(&primary),
            &primary,
            &region_below_tight,
            (CONTROL_WIDTH, CONTROL_HEIGHT),
            false,
        )
        .expect("placed above tight region");
        let region_tight_rect = (0.0, 260.0, 1920.0, 820.0);
        for target_h in [308.0, 396.0] {
            let resized = resize_control_placement(&ctx_above_tight, CONTROL_WIDTH, target_h, None);
            let rect = (resized.physical_x, resized.physical_y, resized.width, resized.height);
            assert!(rect_contains(monitor_rect(&primary), rect));
            assert!(
                !rects_intersect(rect, region_tight_rect),
                "tight above region must clamp instead of intruding into region: {rect:?}"
            );
            assert!(resized.physical_y + resized.height <= 260.0 - CONTROL_GAP + 1e-6);
        }

        // (b-2) 非防捕获平台（allow_inside=false）置于选区右侧窄缝（width < 320）：
        // 扩高至 308/396 时不得强行扩宽到 320，也不得与选区相交或越出屏底。
        let region_narrow_right = RegionSelection {
            x: 0,
            y: 0,
            width: 1650,
            height: 1080,
        };
        let ctx_narrow_right = control_layout_context(
            std::slice::from_ref(&primary),
            &primary,
            &region_narrow_right,
            (CONTROL_WIDTH, CONTROL_HEIGHT),
            false,
        )
        .expect("placed in narrow right gap");
        assert!(
            ctx_narrow_right.initial.width < CONTROL_WIDTH,
            "narrow right gap initial width should be < 320, got {}",
            ctx_narrow_right.initial.width
        );
        let region_narrow_rect = (0.0, 0.0, 1650.0, 1080.0);
        for target_h in [308.0, 396.0] {
            let resized =
                resize_control_placement(&ctx_narrow_right, CONTROL_WIDTH, target_h, None);
            let rect = (resized.physical_x, resized.physical_y, resized.width, resized.height);
            assert!(
                resized.width <= 260.0 + 1e-6,
                "narrow right gap must not expand width to 320, got {}",
                resized.width
            );
            assert_eq!(resized.height, target_h);
            assert!(rect_contains(monitor_rect(&primary), rect));
            assert!(
                !rects_intersect(rect, region_narrow_rect),
                "narrow right gap resize must never intersect region: {rect:?}"
            );
            assert!(resized.physical_x >= 1650.0 + CONTROL_GAP - 1e-6);

            // 若用户将右侧窄缝控制窗拖至贴近屏底，扩高时同样向上平移保底且绝不扩宽侵入选区。
            let dragged = resize_control_placement(
                &ctx_narrow_right,
                CONTROL_WIDTH,
                target_h,
                Some((1660.0, 840.0)),
            );
            let drect = (dragged.physical_x, dragged.physical_y, dragged.width, dragged.height);
            assert!(dragged.width <= 260.0 + 1e-6);
            assert!(rect_contains(monitor_rect(&primary), drect));
            assert!(!rects_intersect(drect, region_narrow_rect));
            assert!(dragged.physical_y + dragged.height <= 1080.0 - CONTROL_GAP + 1e-6);
        }

        // (b-3) 非防捕获平台置于选区左侧窄缝（width < 320）：绝不向右扩宽侵入选区。
        let region_narrow_left = RegionSelection {
            x: 270,
            y: 0,
            width: 1650,
            height: 1080,
        };
        let ctx_narrow_left = control_layout_context(
            std::slice::from_ref(&primary),
            &primary,
            &region_narrow_left,
            (CONTROL_WIDTH, CONTROL_HEIGHT),
            false,
        )
        .expect("placed in narrow left gap");
        let region_left_rect = (270.0, 0.0, 1650.0, 1080.0);
        let resized_left = resize_control_placement(&ctx_narrow_left, CONTROL_WIDTH, 396.0, None);
        let lrect = (
            resized_left.physical_x,
            resized_left.physical_y,
            resized_left.width,
            resized_left.height,
        );
        assert!(resized_left.width <= 260.0 + 1e-6);
        assert!(rect_contains(monitor_rect(&primary), lrect));
        assert!(!rects_intersect(lrect, region_left_rect));
        assert!(resized_left.physical_x + resized_left.width <= 270.0 - CONTROL_GAP + 1e-6);
    }
}
