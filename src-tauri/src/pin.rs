use std::collections::VecDeque;
#[cfg(test)]
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::Serialize;

use crate::capture::buffer::{rotate_frame_cw, Frame};
use crate::capture::error::CaptureError;
use crate::clipboard::text_render::TextRenderStyle;
use crate::i18n;
use crate::pin_store::{self, PinRecord, PinSourceKind};
use crate::settings::{
    PinDoubleClickAction, PinPixelMode, PinSettings, PinTextSize, PinTextTheme,
};

/// 同时存在的贴图上限:标签 pin-1..pin-N 轮转复用空闲槽位。
pub const PIN_MAX: usize = 24;
pub const PIN_LABEL_PREFIX: &str = "pin-";
/// 缩略图折叠模式边长（逻辑像素）。
pub const PIN_THUMBNAIL_SIZE: f64 = 64.0;
/// 最近关闭贴图恢复栈上限（会话内保留，不落盘）。
pub const CLOSED_PIN_CAP: usize = 16;
/// 缩放上下限:与前端滚轮步进一致,越界在 Rust 侧钳制。
pub const MIN_ZOOM: f64 = 0.2;
pub const MAX_ZOOM: f64 = 5.0;

/// 贴图窗口的 OS 最小尺寸：随 1x 逻辑尺寸和 [`MIN_ZOOM`] 变化，而不是固定
/// 80×60。固定下限会把小图创建/重置时强行放大，导致永远回不到 1:1。
pub(crate) fn pin_min_size(logical_width: f64, logical_height: f64) -> (f64, f64) {
    let min = |logical: f64| (logical * MIN_ZOOM).floor().max(1.0);
    (min(logical_width), min(logical_height))
}

/// 按当前贴图状态返回最小尺寸：缩略图折叠态允许收至 64×64，展开态沿用 [`pin_min_size`]。
pub(crate) fn pin_min_size_for_state(state: &PinState) -> (f64, f64) {
    if state.collapsed {
        (PIN_THUMBNAIL_SIZE, PIN_THUMBNAIL_SIZE)
    } else {
        pin_min_size(state.logical_width, state.logical_height)
    }
}

/// 拖拽缩放时的严格等比联算（纯函数，可单测）：按相对变化更大的轴推导缩放倍率，
/// 钳制到 `[MIN_ZOOM, MAX_ZOOM]` 后按原始宽高比还原目标宽高，消除拉伸变形。
pub(crate) fn aspect_locked_size(
    logical_width: f64,
    logical_height: f64,
    current_width: f64,
    current_height: f64,
    requested_width: f64,
    requested_height: f64,
) -> (f64, f64) {
    let lw = logical_width.max(f64::EPSILON);
    let lh = logical_height.max(f64::EPSILON);
    let cw = current_width.max(f64::EPSILON);
    let ch = current_height.max(f64::EPSILON);
    let dw_rel = ((requested_width - cw) / cw).abs();
    let dh_rel = ((requested_height - ch) / ch).abs();
    let raw_zoom = if dw_rel >= dh_rel {
        requested_width / lw
    } else {
        requested_height / lh
    };
    let zoom = raw_zoom.clamp(MIN_ZOOM, MAX_ZOOM);
    ((lw * zoom).max(1.0), (lh * zoom).max(1.0))
}

/// 透明度下限:0 会让贴图完全不可见且难以再选中。
pub const MIN_OPACITY: f32 = pin_store::MIN_PIN_OPACITY;
/// 几何/变换变更的合并写盘窗口。
const PERSIST_DEBOUNCE: Duration = Duration::from_millis(400);
/// 小于该值的位置变化视为回执噪声(窗口移动事件与自身移动互相触发)。
const MOVE_EPSILON: f64 = 0.5;
/// 每格滚轮的缩放倍率。
const ZOOM_STEP: f64 = 1.1;

/// 满员时的说明。
pub fn pin_full_message() -> String {
    i18n::t("pin.full")
}

/// 轮转游标:下一次分配从上一次分配槽位之后开始找空闲标签。
static NEXT_SLOT: AtomicUsize = AtomicUsize::new(0);
/// 贴图与分组 id 的进程内递增序号(与毫秒时间戳组合,避免槽位复用撞名)。
static NEXT_TOKEN: AtomicU64 = AtomicU64::new(1);

/// 贴图源内容与增强状态(R2/R5):源图常驻供复制/保存/旋转/翻转/再标注共用;
/// 透明度仅作窗口/GPU 合成显示参数,绝不改写源图像素。
/// R8/R5:文本贴图与色块贴图的原始文本保留在 `text`,复制回剪贴板用原文而不是渲染像素。
#[derive(Debug, Clone)]
struct PinEntry {
    id: String,
    rgba: Vec<u8>,
    width: u32,
    height: u32,
    scale: f64,
    /// 当前旋转取向下 1x 的逻辑基准尺寸(窗口尺寸 = 基准 × 缩放)。
    logical_width: f64,
    logical_height: f64,
    /// 窗口逻辑位置与尺寸,随移动/缩放/旋转更新并持久化。
    position: (f64, f64),
    window_width: f64,
    window_height: f64,
    rotation: u32,
    flip_h: bool,
    flip_v: bool,
    opacity: f32,
    group: Option<String>,
    /// 锁定态：锁定后禁止误拖动、误缩放、方向键微调与双击动作。
    locked: bool,
    /// 像素最近邻渲染覆盖：`None` 跟随设置（默认 >=200% 自动像素模式）。
    pixel_grid: Option<bool>,
    source_kind: PinSourceKind,
    text_theme: PinTextTheme,
    text_size: PinTextSize,
    /// 文本/色块贴图的完整原文;图片贴图为 None。
    text: Option<String>,
    /// 穿透是会话内状态:不持久化,重启后一律恢复为可交互。
    click_through: bool,
    /// 缩略图折叠态（会话内状态，不改动 pin_store v1 架构）：持久化仍记录展开态几何。
    collapsed: bool,
    expanded_size: Option<(f64, f64)>,
    expanded_position: Option<(f64, f64)>,
    /// 内容版本自增,用于判断哪些贴图的 PNG 需要重写。
    content_seq: u64,
    /// 已落盘的 content_seq。
    persisted_seq: u64,
}

impl PinEntry {
    fn new(
        id: String,
        frame: Frame,
        logical_width: f64,
        logical_height: f64,
        position: (f64, f64),
    ) -> Self {
        Self {
            id,
            rgba: frame.rgba,
            width: frame.width,
            height: frame.height,
            scale: frame.scale,
            logical_width,
            logical_height,
            position,
            window_width: logical_width,
            window_height: logical_height,
            rotation: 0,
            flip_h: false,
            flip_v: false,
            opacity: 1.0,
            group: None,
            locked: false,
            pixel_grid: None,
            source_kind: PinSourceKind::Image,
            text_theme: PinTextTheme::Light,
            text_size: PinTextSize::Normal,
            text: None,
            click_through: false,
            collapsed: false,
            expanded_size: None,
            expanded_position: None,
            content_seq: 1,
            persisted_seq: 0,
        }
    }

    fn record(&self) -> PinRecord {
        let (x, y) = if self.collapsed {
            self.expanded_position.unwrap_or(self.position)
        } else {
            self.position
        };
        let (width, height) = if self.collapsed {
            self.expanded_size
                .unwrap_or((self.window_width, self.window_height))
        } else {
            (self.window_width, self.window_height)
        };
        PinRecord {
            id: self.id.clone(),
            x,
            y,
            width,
            height,
            scale: self.scale,
            rotation: self.rotation,
            flip_h: self.flip_h,
            flip_v: self.flip_v,
            opacity: self.opacity,
            group: self.group.clone(),
            locked: self.locked,
            pixel_grid: self.pixel_grid,
            source_kind: self.source_kind,
            text_theme: self.text_theme,
            text_size: self.text_size,
        }
    }

    fn zoom(&self) -> f64 {
        let w = if self.collapsed {
            self.expanded_size
                .map(|(w, _)| w)
                .unwrap_or(self.window_width)
        } else {
            self.window_width
        };
        w / self.logical_width.max(f64::EPSILON)
    }
}

/// 最近关闭贴图的会话内恢复快照（保存原像素、几何与变换，有界保留）。
#[derive(Debug, Clone)]
struct ClosedPinSnapshot {
    frame: Frame,
    text: Option<String>,
    source_kind: PinSourceKind,
    text_theme: PinTextTheme,
    text_size: PinTextSize,
    logical_width: f64,
    logical_height: f64,
    position: LogicalPoint,
    window_width: f64,
    window_height: f64,
    rotation: u32,
    flip_h: bool,
    flip_v: bool,
    opacity: f32,
    locked: bool,
    pixel_grid: Option<bool>,
}

impl ClosedPinSnapshot {
    fn from_entry(entry: &PinEntry) -> Self {
        let position = if entry.collapsed {
            entry.expanded_position.unwrap_or(entry.position)
        } else {
            entry.position
        };
        let (window_width, window_height) = if entry.collapsed {
            entry
                .expanded_size
                .unwrap_or((entry.window_width, entry.window_height))
        } else {
            (entry.window_width, entry.window_height)
        };
        Self {
            frame: source_frame(entry),
            text: entry.text.clone(),
            source_kind: entry.source_kind,
            text_theme: entry.text_theme,
            text_size: entry.text_size,
            logical_width: entry.logical_width,
            logical_height: entry.logical_height,
            position,
            window_width,
            window_height,
            rotation: entry.rotation,
            flip_h: entry.flip_h,
            flip_v: entry.flip_v,
            opacity: entry.opacity,
            locked: entry.locked,
            pixel_grid: entry.pixel_grid,
        }
    }
}

const EMPTY_PIN: Option<PinEntry> = None;

/// 按槽位保存的源图与状态仓库。
static STORE: Mutex<[Option<PinEntry>; PIN_MAX]> = Mutex::new([EMPTY_PIN; PIN_MAX]);

/// 会话内最近关闭贴图栈（尾部为最新关闭，超上限从头部淘汰最旧）。
static CLOSED_PINS: Mutex<VecDeque<ClosedPinSnapshot>> = Mutex::new(VecDeque::new());

fn with_closed_pins<R>(f: impl FnOnce(&mut VecDeque<ClosedPinSnapshot>) -> R) -> R {
    let mut guard = CLOSED_PINS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    f(&mut guard)
}

fn push_closed_pin(entry: &PinEntry) {
    let snapshot = ClosedPinSnapshot::from_entry(entry);
    with_closed_pins(|stack| {
        while stack.len() >= CLOSED_PIN_CAP {
            stack.pop_front();
        }
        stack.push_back(snapshot);
    });
}

/// 是否存在可恢复的最近关闭贴图。
pub fn has_closed_pins() -> bool {
    with_closed_pins(|stack| !stack.is_empty())
}

/// 当前可恢复的最近关闭贴图数量。
#[allow(dead_code)]
pub fn closed_pin_count() -> usize {
    with_closed_pins(|stack| stack.len())
}

fn with_store<R>(f: impl FnOnce(&mut [Option<PinEntry>; PIN_MAX]) -> R) -> R {
    let mut guard = STORE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    f(&mut guard)
}

fn with_entry<R>(label: &str, f: impl FnOnce(&mut PinEntry) -> R) -> Result<R, String> {
    let slot = slot_from_label(label).ok_or_else(|| i18n::t("error.pin.window_unknown"))?;
    with_store(|slots| match slots[slot].as_mut() {
        Some(entry) => Ok(f(entry)),
        None => Err(i18n::t("error.pin.source_gone")),
    })
}

fn entry_snapshot(label: &str) -> Result<PinEntry, String> {
    with_entry(label, |entry| entry.clone())
}

pub fn slot_label(slot: usize) -> String {
    format!("{PIN_LABEL_PREFIX}{}", slot + 1)
}

/// 仅接受 pin-1..pin-N;其它标签(含 pin-0/pin-99)一律拒绝。
pub fn slot_from_label(label: &str) -> Option<usize> {
    let rest = label.strip_prefix(PIN_LABEL_PREFIX)?;
    let slot: usize = rest.parse().ok()?;
    if (1..=PIN_MAX).contains(&slot) {
        Some(slot - 1)
    } else {
        None
    }
}

/// lib.rs 的窗口事件只对贴图窗口走增强分支(DPI 变化钳制等)。
pub fn is_pin_label(label: &str) -> bool {
    slot_from_label(label).is_some()
}

/// 纯分配逻辑(可单测):从游标起轮转找第一个空闲槽,全部占用返回 None。
fn pick_slot(cursor: usize, occupied: impl Fn(usize) -> bool) -> Option<usize> {
    for step in 0..PIN_MAX {
        let slot = (cursor + step) % PIN_MAX;
        if !occupied(slot) {
            return Some(slot);
        }
    }
    None
}

/// id 统一为 `p<hex 毫秒>-<hex 序号>` 形态,满足持久化层 token 校验。
fn next_token(prefix: char) -> String {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis());
    let counter = NEXT_TOKEN.fetch_add(1, Ordering::SeqCst);
    format!("{prefix}{millis:x}-{counter:x}")
}

fn fail(err: CaptureError) -> String {
    let message = err.user_message();
    if message.is_empty() {
        i18n::t("error.pin.failed")
    } else {
        message
    }
}

/// 角度归一化:只接受 90° 的整数倍,其余按整除取模(前端只发 0/90/180/270)。
fn quarter_turns(rotation: u32) -> u32 {
    (rotation / 90) % 4
}

/// 水平镜像:像素 (x, y) → (w-1-x, y)。
fn flip_frame_horizontal(frame: &Frame) -> Frame {
    let (width, height) = (frame.width as usize, frame.height as usize);
    if width == 0 || height == 0 {
        return frame.clone();
    }
    let mut out = frame.clone();
    for y in 0..height {
        for x in 0..width {
            let src = (y * width + x) * 4;
            let dst = (y * width + (width - 1 - x)) * 4;
            out.rgba[dst..dst + 4].copy_from_slice(&frame.rgba[src..src + 4]);
        }
    }
    out
}

/// 垂直镜像:整行逆序,像素 (x, y) → (x, h-1-y)。
fn flip_frame_vertical(frame: &Frame) -> Frame {
    let (width, height) = (frame.width as usize, frame.height as usize);
    if width == 0 || height == 0 {
        return frame.clone();
    }
    let mut out = frame.clone();
    for y in 0..height {
        let src_row = y * width * 4;
        let dst_row = (height - 1 - y) * width * 4;
        out.rgba[dst_row..dst_row + width * 4]
            .copy_from_slice(&frame.rgba[src_row..src_row + width * 4]);
    }
    out
}

/// 当前显示内容:源图依次应用旋转、水平/垂直翻转;
/// R5:透明度由原生窗口/GPU 透明表面合成,不再通过 CPU 改写源图像素 Alpha,
/// 从而保证复制、保存与再标注始终读取完整不透明原图。
fn transformed_frame(entry: &PinEntry) -> Frame {
    let mut frame = source_frame(entry);
    for _ in 0..quarter_turns(entry.rotation) {
        frame = rotate_frame_cw(&frame);
    }
    if entry.flip_h {
        frame = flip_frame_horizontal(&frame);
    }
    if entry.flip_v {
        frame = flip_frame_vertical(&frame);
    }
    frame
}

/// 源图(未应用任何变换);持久化与再标注回写使用。
fn source_frame(entry: &PinEntry) -> Frame {
    Frame {
        width: entry.width,
        height: entry.height,
        rgba: entry.rgba.clone(),
        scale: entry.scale,
    }
}

/// 再标注回写(R5):渲染结果替换源像素，旋转/翻转归零（渲染帧已含当前朝向），
/// 完整保留用户原有的 `opacity` 与显示缩放比例 `zoom`，并围绕原中心平滑调整几何。
fn replace_source_content(entry: &mut PinEntry, rendered: Frame) {
    let prev_zoom = entry.zoom().clamp(MIN_ZOOM, MAX_ZOOM);
    let prev_center = if entry.collapsed {
        let pos = entry.expanded_position.unwrap_or(entry.position);
        let size = entry
            .expanded_size
            .unwrap_or((entry.window_width, entry.window_height));
        (pos.0 + size.0 / 2.0, pos.1 + size.1 / 2.0)
    } else {
        (
            entry.position.0 + entry.window_width / 2.0,
            entry.position.1 + entry.window_height / 2.0,
        )
    };
    let scale = rendered.scale.max(f64::EPSILON);
    entry.logical_width = (rendered.width.max(1) as f64 / scale).max(f64::EPSILON);
    entry.logical_height = (rendered.height.max(1) as f64 / scale).max(f64::EPSILON);
    entry.rgba = rendered.rgba;
    entry.width = rendered.width;
    entry.height = rendered.height;
    entry.scale = rendered.scale;
    entry.rotation = 0;
    entry.flip_h = false;
    entry.flip_v = false;
    // R5: 保留用户原有透明度与缩放比例，写回标注后成为图片贴图。
    let next_w = (entry.logical_width * prev_zoom).max(1.0);
    let next_h = (entry.logical_height * prev_zoom).max(1.0);
    let next_pos = (prev_center.0 - next_w / 2.0, prev_center.1 - next_h / 2.0);
    if entry.collapsed {
        entry.expanded_size = Some((next_w, next_h));
        entry.expanded_position = Some(next_pos);
    } else {
        entry.window_width = next_w;
        entry.window_height = next_h;
        entry.position = next_pos;
    }
    entry.source_kind = PinSourceKind::Image;
    entry.text = None;
    entry.content_seq += 1;
}

/// 保存路径统一为 PNG 后缀:无扩展名追加,其它扩展名替换,避免内容与名称不符。
#[cfg(test)]
pub(crate) fn ensure_png_extension(path: PathBuf) -> PathBuf {
    let is_png = path
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("png"));
    if is_png {
        return path;
    }
    let mut adjusted = path;
    adjusted.set_extension("png");
    adjusted
}

type LogicalPoint = (f64, f64);
type LogicalRect = (f64, f64, f64, f64);

/// 贴图窗口原点(纯逻辑,可单测):以光标为中心,钳制在工作区内;
/// 无光标信息时取工作区中心,无显示器信息时退到固定边距。
fn pin_origin(
    cursor: Option<LogicalPoint>,
    work: Option<LogicalRect>,
    width: f64,
    height: f64,
) -> LogicalPoint {
    const MARGIN: f64 = 24.0;
    match (cursor, work) {
        (Some((cx, cy)), Some((wx, wy, ww, wh))) => (
            clamp_origin(cx - width / 2.0, wx, ww - width),
            clamp_origin(cy - height / 2.0, wy, wh - height),
        ),
        (None, Some((wx, wy, ww, wh))) => (
            wx + (ww - width).max(0.0) / 2.0,
            wy + (wh - height).max(0.0) / 2.0,
        ),
        _ => (MARGIN, MARGIN),
    }
}

/// 窗口比工作区更宽/更高时钳制区间为空(min>max),此时贴齐原点不产生负偏移。
fn clamp_origin(desired: f64, origin: f64, available: f64) -> f64 {
    if available <= 0.0 {
        origin
    } else {
        desired.clamp(origin, origin + available)
    }
}

/// 贴图初始逻辑尺寸(纯逻辑,可单测):物理帧换算为逻辑尺寸,超过工作区
/// 80% 时等比缩小,不放大。
fn pin_logical_size(width: u32, height: u32, scale: f64, work_w: f64, work_h: f64) -> (f64, f64) {
    let scale = scale.max(f64::EPSILON);
    let w = width.max(1) as f64 / scale;
    let h = height.max(1) as f64 / scale;
    let fit = (((work_w * 0.8) / w).min((work_h * 0.8) / h)).min(1.0);
    (w * fit, h * fit)
}

/// 恢复时的 1x 逻辑基准尺寸:源图按旋转取向换算,翻转不改变尺寸。
fn rotated_logical_size(width: u32, height: u32, scale: f64, rotation: u32) -> (f64, f64) {
    let scale = scale.max(f64::EPSILON);
    let w = (width.max(1) as f64 / scale).max(f64::EPSILON);
    let h = (height.max(1) as f64 / scale).max(f64::EPSILON);
    if quarter_turns(rotation) % 2 == 1 {
        (h, w)
    } else {
        (w, h)
    }
}

/// 恢复的窗口尺寸:索引缺失/非法时退回逻辑基准,避免 0 尺寸窗口。
fn sanitize_window_size(width: f64, height: f64, logical: (f64, f64)) -> (f64, f64) {
    let w = if width.is_finite() && width > 0.0 {
        width
    } else {
        logical.0
    };
    let h = if height.is_finite() && height > 0.0 {
        height
    } else {
        logical.1
    };
    (w.max(1.0), h.max(1.0))
}

/// 与显示器矩形的重叠面积(纯逻辑,可单测)。
fn overlap_area(position: LogicalPoint, size: (f64, f64), area: LogicalRect) -> f64 {
    let left = position.0.max(area.0);
    let top = position.1.max(area.1);
    let right = (position.0 + size.0).min(area.0 + area.2);
    let bottom = (position.1 + size.1).min(area.1 + area.3);
    (right - left).max(0.0) * (bottom - top).max(0.0)
}

/// 选目标显示器:优先与贴图重叠面积最大的,无重叠时取中心最近的。
fn pick_monitor(
    position: LogicalPoint,
    size: (f64, f64),
    areas: &[LogicalRect],
) -> Option<LogicalRect> {
    let mut best_overlap: Option<(f64, LogicalRect)> = None;
    for area in areas {
        let overlap = overlap_area(position, size, *area);
        if overlap <= 0.0 {
            continue;
        }
        let better = match best_overlap {
            Some((best, _)) => overlap > best,
            None => true,
        };
        if better {
            best_overlap = Some((overlap, *area));
        }
    }
    if let Some((_, area)) = best_overlap {
        return Some(area);
    }
    let center = (
        position.0 + size.0.max(1.0) / 2.0,
        position.1 + size.1.max(1.0) / 2.0,
    );
    let mut nearest: Option<(f64, LogicalRect)> = None;
    for area in areas {
        let area_center = (area.0 + area.2 / 2.0, area.1 + area.3 / 2.0);
        let distance = (center.0 - area_center.0).abs() + (center.1 - area_center.1).abs();
        let better = match nearest {
            Some((best, _)) => distance < best,
            None => true,
        };
        if better {
            nearest = Some((distance, *area));
        }
    }
    nearest.map(|(_, area)| area)
}

/// 显示器变化后的可见区钳制(纯逻辑,可单测):窗口大于显示器时贴齐原点,
/// 其余钳入区间,保证贴图整体回到可见区域。
fn clamp_pin_position(
    position: LogicalPoint,
    size: (f64, f64),
    areas: &[LogicalRect],
) -> LogicalPoint {
    let Some((mx, my, mw, mh)) = pick_monitor(position, size, areas) else {
        return position;
    };
    let (w, h) = (size.0.max(1.0), size.1.max(1.0));
    let x = if w >= mw {
        mx
    } else {
        position.0.clamp(mx, mx + (mw - w))
    };
    let y = if h >= mh {
        my
    } else {
        position.1.clamp(my, my + (mh - h))
    };
    (x, y)
}

/// 旋转时的窗口几何(纯逻辑,可单测):尺寸换向,以中心为不动点。
fn rotated_geometry(position: LogicalPoint, window: (f64, f64)) -> (LogicalPoint, (f64, f64)) {
    let (w, h) = window;
    (
        (position.0 + (w - h) / 2.0, position.1 + (h - w) / 2.0),
        (h, w),
    )
}

/// 缩放时的窗口几何(纯逻辑,可单测):尺寸按倍率,位置绕锚点缩放。
fn scaled_geometry(
    position: LogicalPoint,
    window: (f64, f64),
    factor: f64,
    anchor: LogicalPoint,
) -> (LogicalPoint, (f64, f64)) {
    (
        (
            anchor.0 + (position.0 - anchor.0) * factor,
            anchor.1 + (position.1 - anchor.1) * factor,
        ),
        ((window.0 * factor).max(1.0), (window.1 * factor).max(1.0)),
    )
}

// ---------------------------------------------------------------------------
// R8/R5 剪贴板贴图:托盘入口与可选全局快捷键共用。
// ---------------------------------------------------------------------------

struct ClipboardPinPrepare {
    frame: Frame,
    /// 文本/色块贴图的完整原文;图片贴图为 None。
    text: Option<String>,
    source_kind: PinSourceKind,
    text_theme: PinTextTheme,
    text_size: PinTextSize,
    truncated: bool,
    downsampled: bool,
}

/// 剪贴板内容 → 贴图内容:图片与图片文件直接贴;整段色值生成色块并保留色值原文;
/// 其余文本按目标显示器缩放与样式排版为文本贴图。空/不支持格式返回提示文案。
fn prepare_clipboard_pin(
    scale: f64,
    text_style: TextRenderStyle,
) -> Result<ClipboardPinPrepare, String> {
    use crate::clipboard::read::read_content;
    prepare_clipboard_content(read_content()?, scale, text_style)
}

/// 剪贴板内容分类后的纯排版步骤；读取剪贴板与建窗分离，便于单测覆盖
/// 图片/图片文件/色值/文本/空内容分支。
fn prepare_clipboard_content(
    content: crate::clipboard::read::ClipboardContent,
    scale: f64,
    text_style: TextRenderStyle,
) -> Result<ClipboardPinPrepare, String> {
    use crate::clipboard::read::ClipboardContent;
    use crate::clipboard::text_render;

    match content {
        ClipboardContent::Image(frame) => Ok(ClipboardPinPrepare {
            frame,
            text: None,
            source_kind: PinSourceKind::Image,
            text_theme: text_style.theme,
            text_size: text_style.size,
            truncated: false,
            downsampled: false,
        }),
        ClipboardContent::ImageFile { frame, downsampled } => Ok(ClipboardPinPrepare {
            frame,
            text: None,
            source_kind: PinSourceKind::Image,
            text_theme: text_style.theme,
            text_size: text_style.size,
            truncated: false,
            downsampled,
        }),
        ClipboardContent::Text(text) => {
            if let Some(color) = text_render::parse_color(&text) {
                return Ok(ClipboardPinPrepare {
                    frame: text_render::render_color_block(color, scale),
                    // R1/R5: 色块贴图保留原色值文本，复制时还原色值字符串而非 PNG。
                    text: Some(text.trim().to_owned()),
                    source_kind: PinSourceKind::Color,
                    text_theme: text_style.theme,
                    text_size: text_style.size,
                    truncated: false,
                    downsampled: false,
                });
            }
            let rendered = text_render::render_text_styled(&text, scale, text_style).map_err(fail)?;
            Ok(ClipboardPinPrepare {
                frame: rendered.frame,
                text: Some(rendered.text),
                source_kind: PinSourceKind::Text,
                text_theme: text_style.theme,
                text_size: text_style.size,
                truncated: rendered.truncated,
                downsampled: false,
            })
        }
        ClipboardContent::Empty => Err(i18n::t("clipboard.hint.empty")),
        ClipboardContent::Unsupported => Err(i18n::t("clipboard.hint.unsupported")),
    }
}

/// native 宿主从剪贴板创建贴图的结果：窗口由运行时打开，`truncated` 用于
/// 文本贴图超长时的提示，`downsampled` 用于 >8K 本地图片降采样提示。
pub(crate) struct NativeClipboardPin {
    pub pin: NativePin,
    pub truncated: bool,
    pub downsampled: bool,
}

/// native 剪贴板贴图入口：读取剪贴板图片/图片文件/色值/文本并创建贴图。
pub(crate) fn native_pin_from_clipboard(
    scale: f64,
    cursor: Option<LogicalPoint>,
    work: Option<LogicalRect>,
    text_style: TextRenderStyle,
) -> Result<NativeClipboardPin, String> {
    let prepared = prepare_clipboard_pin(scale, text_style)?;
    native_pin_from_prepared(prepared, cursor, work)
}

fn native_pin_from_prepared(
    prepared: ClipboardPinPrepare,
    cursor: Option<LogicalPoint>,
    work: Option<LogicalRect>,
) -> Result<NativeClipboardPin, String> {
    let pin = native_open_pin_with_meta(
        prepared.frame,
        prepared.text,
        prepared.source_kind,
        prepared.text_theme,
        prepared.text_size,
        cursor,
        work,
    )?;
    Ok(NativeClipboardPin {
        pin,
        truncated: prepared.truncated,
        downsampled: prepared.downsampled,
    })
}

// ---------------------------------------------------------------------------
// 持久化(ADR-6):变更防抖写盘,关闭立即删除。
// ---------------------------------------------------------------------------

#[derive(Default)]
struct PersistState {
    dirty: bool,
    worker: bool,
}

fn persist_slot() -> &'static (Mutex<PersistState>, Condvar) {
    static SLOT: OnceLock<(Mutex<PersistState>, Condvar)> = OnceLock::new();
    SLOT.get_or_init(|| (Mutex::new(PersistState::default()), Condvar::new()))
}

struct PendingContent {
    id: String,
    seq: u64,
    frame: Frame,
    /// R8:文本贴图的原文,写盘时以内嵌 PNG 元数据保存。
    text: Option<String>,
}

fn snapshot_records() -> Vec<PinRecord> {
    with_store(|slots| slots.iter().flatten().map(PinEntry::record).collect())
}

fn snapshot_pending_content() -> Vec<PendingContent> {
    with_store(|slots| {
        slots
            .iter()
            .flatten()
            .filter(|entry| entry.persisted_seq != entry.content_seq)
            .map(|entry| PendingContent {
                id: entry.id.clone(),
                seq: entry.content_seq,
                frame: source_frame(entry),
                text: entry.text.clone(),
            })
            .collect()
    })
}

/// 内容写盘成功后推进版本;期间又有内容变更的贴图保持待写状态。
fn mark_persisted(written: &[(String, u64)]) {
    with_store(|slots| {
        for entry in slots.iter_mut().flatten() {
            if let Some((_, seq)) = written.iter().find(|(id, _)| id == &entry.id) {
                if entry.content_seq == *seq {
                    entry.persisted_seq = *seq;
                }
            }
        }
    });
}

// ---------------------------------------------------------------------------
// 退出闸门与命令状态。
// ---------------------------------------------------------------------------

/// 退出闸门:置位后后台防抖写入停止,只允许退出路径的同步落盘。
static EXITING: AtomicBool = AtomicBool::new(false);

// ---------------------------------------------------------------------------
// 命令:状态、变换、穿透、编组、几何。
// ---------------------------------------------------------------------------

/// R8:复制回剪贴板的内容种类(文本/色块贴图复制原文,其余复制图像)。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum PinCopyKind {
    Text,
    Image,
}

/// 解析多组命名 `g1`..`g4` 对应的组编号（1..=4）。
pub fn parse_group_number(group: Option<&str>) -> Option<u32> {
    let raw = group?.strip_prefix('g')?;
    let num: u32 = raw.parse().ok()?;
    (1..=4).contains(&num).then_some(num)
}

/// 贴图增强状态(前端只做显示同步)。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PinState {
    pub label: String,
    pub rotation: u32,
    pub flip_h: bool,
    pub flip_v: bool,
    pub opacity: f32,
    /// 组内成员数大于 1 时才算编组(联动与整组关闭都以此为准)。
    pub grouped: bool,
    pub group_size: usize,
    pub group: Option<String>,
    pub group_number: Option<u32>,
    pub click_through: bool,
    pub collapsed: bool,
    pub locked: bool,
    pub pixel_grid: Option<bool>,
    pub source_kind: PinSourceKind,
    pub text_theme: PinTextTheme,
    pub text_size: PinTextSize,
    pub copy_kind: PinCopyKind,
    pub logical_width: f64,
    pub logical_height: f64,
    pub window_width: f64,
    pub window_height: f64,
}

/// 入口可用性:贴图增强常开标记、重启恢复、双击/像素/文本偏好、平台能力与托盘退出路径。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PinOptions {
    pub enhance: bool,
    pub restore: bool,
    pub double_click_action: PinDoubleClickAction,
    pub pixel_mode: PinPixelMode,
    pub text_theme: PinTextTheme,
    pub text_size: PinTextSize,
    pub click_through_supported: bool,
    pub click_through_reason: Option<String>,
    pub tray_available: bool,
}

fn group_size(slots: &[Option<PinEntry>; PIN_MAX], group: &Option<String>) -> usize {
    let Some(group) = group.as_deref() else {
        return 0;
    };
    slots
        .iter()
        .flatten()
        .filter(|entry| entry.group.as_deref() == Some(group))
        .count()
}

fn state_from(slots: &[Option<PinEntry>; PIN_MAX], label: &str, entry: &PinEntry) -> PinState {
    let members = group_size(slots, &entry.group);
    PinState {
        label: label.to_string(),
        rotation: entry.rotation,
        flip_h: entry.flip_h,
        flip_v: entry.flip_v,
        opacity: entry.opacity,
        grouped: members > 1,
        group_size: members,
        group: entry.group.clone(),
        group_number: parse_group_number(entry.group.as_deref()),
        click_through: entry.click_through,
        collapsed: entry.collapsed,
        locked: entry.locked,
        pixel_grid: entry.pixel_grid,
        source_kind: entry.source_kind,
        text_theme: entry.text_theme,
        text_size: entry.text_size,
        copy_kind: if entry.text.is_some() {
            PinCopyKind::Text
        } else {
            PinCopyKind::Image
        },
        logical_width: entry.logical_width,
        logical_height: entry.logical_height,
        window_width: entry.window_width,
        window_height: entry.window_height,
    }
}

/// 平台能力：Linux 仅在 X11 会话下可用（GTK 输入区在 Wayland 无对应语义）；
/// Windows/macOS 走原生窗口属性。判定逻辑集中在
/// [`crate::platform::window_effects`]，native 与 legacy 共用同一结论。
pub fn click_through_supported() -> bool {
    crate::platform::window_effects::click_through_supported()
}

/// Wayland 会话检测（保留给单测与平台分支的可读性；实际判定在 platform 模块）。
#[allow(dead_code)]
fn wayland_session(xdg_session_type: Option<&str>, wayland_display: bool) -> bool {
    crate::platform::window_effects::wayland_session(xdg_session_type, wayland_display)
}

pub fn has_click_through() -> bool {
    with_store(|slots| slots.iter().flatten().any(|entry| entry.click_through))
}

/// 组内成员少于 2 的组按未分组处理,避免留下无法联动的孤立组 id。
fn normalize_groups() {
    with_store(|slots| {
        for index in 0..PIN_MAX {
            let Some(group) = slots[index].as_ref().and_then(|entry| entry.group.clone()) else {
                continue;
            };
            if group_size(slots, &Some(group)) > 1 {
                continue;
            }
            if let Some(entry) = slots[index].as_mut() {
                entry.group = None;
            }
        }
    });
}

/// 组内成员联动目标:R9 贴图增强常开后,已编组(成员数 > 1)的贴图始终
/// 整组联动;未编组只返回自己。
fn group_targets(slots: &[Option<PinEntry>; PIN_MAX], slot: usize) -> Vec<usize> {
    let mut targets = vec![slot];
    let Some(entry) = slots[slot].as_ref() else {
        return targets;
    };
    if group_size(slots, &entry.group) <= 1 {
        return targets;
    }
    let group = entry.group.clone();
    for (index, member) in slots.iter().enumerate() {
        if index != slot && member.as_ref().is_some_and(|member| member.group == group) {
            targets.push(index);
        }
    }
    targets
}

// ---------------------------------------------------------------------------
// 命令:复制、保存、再标注、关闭。
// ---------------------------------------------------------------------------

/// 贴图保存写盘(ADR-6):目标已存在时按 ` (n)` 追加非覆盖(复用 unique_path,
/// 不套文件名模板——模板只管保存对话框默认名);先写同目录临时文件再改名,
/// 写入中断或改名失败不留目标路径半成品(对齐 export::write_export 模式)。
#[cfg(test)]
fn write_pin_png(path: &Path, bytes: &[u8]) -> Result<PathBuf, String> {
    let path = crate::filename_template::unique_path(path);
    let partial = pin_partial_path(&path);
    std::fs::write(&partial, bytes).map_err(|error| {
        log::warn!("save failed kind=io");
        pin_save_error(&path, &error)
    })?;
    if let Err(error) = std::fs::rename(&partial, &path) {
        let _ = std::fs::remove_file(&partial);
        log::warn!("save failed kind=io");
        return Err(pin_save_error(&path, &error));
    }
    Ok(path)
}

#[cfg(test)]
fn pin_save_error(path: &Path, error: &std::io::Error) -> String {
    i18n::tp(
        "error.pin.save_to_path",
        &[
            ("path", &path.display().to_string()),
            ("error", &error.to_string()),
        ],
    )
}

#[cfg(test)]
fn pin_partial_path(path: &Path) -> PathBuf {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("cropmark-pin");
    path.with_file_name(format!(".{name}.{}.cropmark-part", std::process::id()))
}

/// 关闭目标:编组(成员 ≥ 2)时返回整组标签;否则只有自己。
fn close_targets(label: &str) -> Vec<String> {
    with_store(|slots| close_target_labels(slots, label))
}

fn close_target_labels(slots: &[Option<PinEntry>; PIN_MAX], label: &str) -> Vec<String> {
    let Some(slot) = slot_from_label(label) else {
        return Vec::new();
    };
    let Some(entry) = slots[slot].as_ref() else {
        return Vec::new();
    };
    if group_size(slots, &entry.group) <= 1 {
        return vec![label.to_string()];
    }
    let group = entry.group.clone();
    slots
        .iter()
        .enumerate()
        .filter(|(_, member)| member.as_ref().is_some_and(|member| member.group == group))
        .map(|(index, _)| slot_label(index))
        .collect()
}

// ---------------------------------------------------------------------------
// native 宿主接口(R7)。
//
// 状态、几何、变换、分组与磁盘仍由本模块维护；窗口/事件循环在
// `ui::pin` 与 `ui::runtime`。legacy WebView 适配器(`pin::webview`)与 native
// 共用同一份 STORE 与 `pin_store` 磁盘格式，因此「关闭即删除、防抖落盘、
// 重启恢复」在两条宿主上语义一致；同一进程只会运行其中一条。
// ---------------------------------------------------------------------------

/// native 宿主需要的一张时贴图快照。窗口尺寸/缩放比例都在 `state` 里。
#[derive(Debug, Clone)]
pub(crate) struct NativePin {
    pub slot: usize,
    pub state: PinState,
    pub position: LogicalPoint,
}

impl NativePin {
    pub fn label(&self) -> &str {
        &self.state.label
    }
}

fn native_from(slots: &[Option<PinEntry>; PIN_MAX], slot: usize) -> Option<NativePin> {
    let entry = slots[slot].as_ref()?;
    let label = slot_label(slot);
    Some(NativePin {
        slot,
        state: state_from(slots, &label, entry),
        position: entry.position,
    })
}

/// 指定 label 的当前状态；窗口已关闭或 label 非法时返回 `None`。
pub(crate) fn native_pin(label: &str) -> Option<NativePin> {
    with_store(|slots| {
        let slot = slot_from_label(label)?;
        native_from(slots, slot)
    })
}

/// 当前所有贴图快照，按槽位顺序。
pub(crate) fn native_pins() -> Vec<NativePin> {
    with_store(|slots| {
        (0..PIN_MAX)
            .filter_map(|slot| native_from(slots, slot))
            .collect()
    })
}

pub(crate) fn native_pin_count() -> usize {
    with_store(|slots| slots.iter().filter(|entry| entry.is_some()).count())
}

/// 打开一张贴图：按轮转游标分配空闲槽位，位置以光标为中心钳入工作区。
/// 逻辑尺寸沿用 `pin_logical_size`（物理帧 ÷ scale，超工作区 80% 等比缩小）。
pub(crate) fn native_open_pin(
    frame: Frame,
    text: Option<String>,
    cursor: Option<LogicalPoint>,
    work: Option<LogicalRect>,
) -> Result<NativePin, String> {
    let source_kind = if text.is_some() {
        PinSourceKind::Text
    } else {
        PinSourceKind::Image
    };
    native_open_pin_with_meta(
        frame,
        text,
        source_kind,
        PinTextTheme::Light,
        PinTextSize::Normal,
        cursor,
        work,
    )
}

pub(crate) fn native_open_pin_with_meta(
    frame: Frame,
    text: Option<String>,
    source_kind: PinSourceKind,
    text_theme: PinTextTheme,
    text_size: PinTextSize,
    cursor: Option<LogicalPoint>,
    work: Option<LogicalRect>,
) -> Result<NativePin, String> {
    let cursor_slot = NEXT_SLOT.load(Ordering::SeqCst);
    let slot = with_store(|slots| pick_slot(cursor_slot, |slot| slots[slot].is_some()))
        .ok_or_else(|| {
            log::warn!("pin create failed kind=full");
            pin_full_message()
        })?;
    NEXT_SLOT.store((slot + 1) % PIN_MAX, Ordering::SeqCst);

    let (work_w, work_h) = work
        .map(|(.., width, height)| (width, height))
        .unwrap_or((1920.0, 1080.0));
    let (logical_w, logical_h) =
        pin_logical_size(frame.width, frame.height, frame.scale, work_w, work_h);
    let position = pin_origin(cursor, work, logical_w, logical_h);
    let pixel = (frame.width, frame.height);

    let pin = with_store(|slots| {
        let mut entry = PinEntry::new(next_token('p'), frame, logical_w, logical_h, position);
        entry.text = text;
        entry.source_kind = source_kind;
        entry.text_theme = text_theme;
        entry.text_size = text_size;
        slots[slot] = Some(entry);
        native_from(slots, slot)
    })
    .ok_or_else(|| i18n::t("error.pin.failed"))?;
    schedule_native_persist();
    log::info!(
        "pin created host=native label={} size={}x{}",
        pin.label(),
        pixel.0,
        pixel.1
    );
    Ok(pin)
}

/// 从历史记录等外部 PNG 打开贴图：按工作区适配逻辑尺寸（与旧壳
/// `open_pin_from_frame` 同一规则）。索引记录的 scale 优先于 PNG 内嵌值，
/// 避免旧文件缺少 DPI 元数据时逻辑尺寸与历史列表不一致。
pub(crate) fn native_open_png(
    png: Vec<u8>,
    scale: f64,
    cursor: Option<LogicalPoint>,
    work: Option<LogicalRect>,
) -> Result<NativePin, String> {
    let mut frame = crate::capture::buffer::decode_png(&png).map_err(fail)?;
    if scale.is_finite() && scale > 0.0 {
        frame.scale = scale;
    }
    native_open_pin(frame, None, cursor, work)
}

/// 关闭贴图：已编组时整组关闭。返回实际关闭的 label（用于销毁窗口）。
/// 关闭即从索引与磁盘删除，不会在下次恢复时重现。
pub(crate) fn native_close_pin(label: &str) -> Vec<String> {
    let targets = close_targets(label);
    let targets = if targets.is_empty() {
        vec![label.to_string()]
    } else {
        targets
    };
    let mut ids = Vec::new();
    let mut closed = Vec::new();
    for target in targets {
        let Some(slot) = slot_from_label(&target) else {
            continue;
        };
        let removed = with_store(|slots| slots[slot].take());
        let Some(entry) = removed else {
            continue;
        };
        push_closed_pin(&entry);
        ids.push(entry.id);
        closed.push(target);
    }
    if closed.is_empty() {
        return closed;
    }
    normalize_groups();
    if let Err(error) = delete_native_entries(&ids) {
        log::warn!("pin index update failed: {error}");
        crate::host::show_capture_toast(&i18n::t("toast.pin_index_failed"));
    }
    log::info!("pin closed host=native count={}", closed.len());
    closed
}

fn delete_native_entries(ids: &[String]) -> Result<(), String> {
    if ids.is_empty() {
        return Ok(());
    }
    let dir = pin_store::dir();
    let _io = pin_store::io_lock();
    for id in ids {
        pin_store::remove_files(&dir, id);
    }
    let records = snapshot_records();
    pin_store::write_index_to_dir(&dir, &records)
}

/// 启动恢复：仅在设置开启时由宿主调用。内容缺失的记录被剔除，位置按当前
/// 显示器可见区钳制；已关闭的贴图早已从索引删除，不会重现。
pub(crate) fn native_restore_pins(areas: &[LogicalRect]) -> Vec<NativePin> {
    let dir = pin_store::dir();
    let records = pin_store::load_from_dir(&dir);
    if records.is_empty() {
        return Vec::new();
    }
    let mut kept: Vec<(NativePin, PinRecord)> = Vec::new();
    let mut cursor = NEXT_SLOT.load(Ordering::SeqCst);
    for record in records {
        if kept.len() >= PIN_MAX {
            break;
        }
        let Some(frame) = pin_store::read_frame_from_dir(&dir, &record) else {
            log::warn!("pin restore skipped id={} kind=missing", record.id);
            continue;
        };
        // R8：文本贴图的原文随 PNG 元数据恢复，复制语义与本次会话一致。
        let text = std::fs::read(dir.join(record.file_name()))
            .ok()
            .and_then(|bytes| crate::clipboard::text_render::extract_text(&bytes));
        let Some(slot) = with_store(|slots| pick_slot(cursor, |slot| slots[slot].is_some())) else {
            break;
        };
        cursor = (slot + 1) % PIN_MAX;
        let logical =
            rotated_logical_size(frame.width, frame.height, record.scale, record.rotation);
        let size = sanitize_window_size(record.width, record.height, logical);
        let position = clamp_pin_position((record.x, record.y), size, areas);
        let source_kind = match (record.source_kind, text.as_deref()) {
            (PinSourceKind::Image, Some(raw)) => {
                if crate::clipboard::text_render::parse_color(raw).is_some() {
                    PinSourceKind::Color
                } else {
                    PinSourceKind::Text
                }
            }
            (kind, _) => kind,
        };
        let restored = with_store(|slots| {
            let mut entry = PinEntry::new(record.id.clone(), frame, logical.0, logical.1, position);
            entry.window_width = size.0;
            entry.window_height = size.1;
            entry.rotation = record.rotation;
            entry.flip_h = record.flip_h;
            entry.flip_v = record.flip_v;
            entry.opacity = record.opacity;
            entry.group = record.group.clone();
            entry.locked = record.locked;
            entry.pixel_grid = record.pixel_grid;
            entry.source_kind = source_kind;
            entry.text_theme = record.text_theme;
            entry.text_size = record.text_size;
            entry.text = text;
            // 内容直接来自磁盘，无需再写一次 PNG。
            entry.persisted_seq = entry.content_seq;
            slots[slot] = Some(entry);
            let record = slots[slot].as_ref().map(PinEntry::record)?;
            let pin = native_from(slots, slot)?;
            Some((pin, record))
        });
        if let Some((pin, record)) = restored {
            kept.push((pin, record));
        }
    }
    NEXT_SLOT.store(cursor, Ordering::SeqCst);
    let written: Vec<PinRecord> = kept.iter().map(|(_, record)| record.clone()).collect();
    let _io = pin_store::io_lock();
    if let Err(error) = pin_store::write_index_to_dir(&dir, &written) {
        log::warn!("pin restore index update failed: {error}");
        crate::host::show_capture_toast(&i18n::t("toast.pin_index_failed"));
    }
    log::info!("pin restore host=native count={}", kept.len());
    kept.into_iter().map(|(pin, _)| pin).collect()
}

/// 恢复最近关闭的一张贴图（LIFO）：先校验栈非空与存在空闲槽位再出栈，
/// 满员时返回满员提示且保留恢复栈不丢失；位置按当前显示器工作区钳制。
pub(crate) fn native_restore_last_closed_pin(areas: &[LogicalRect]) -> Result<NativePin, String> {
    if !has_closed_pins() {
        return Err(i18n::t("pin.error.no_closed"));
    }
    let cursor_slot = NEXT_SLOT.load(Ordering::SeqCst);
    let slot = with_store(|slots| pick_slot(cursor_slot, |slot| slots[slot].is_some()))
        .ok_or_else(|| {
            log::warn!("pin restore-closed failed kind=full");
            pin_full_message()
        })?;
    let snapshot = with_closed_pins(|stack| stack.pop_back())
        .ok_or_else(|| i18n::t("pin.error.no_closed"))?;
    NEXT_SLOT.store((slot + 1) % PIN_MAX, Ordering::SeqCst);

    let size = sanitize_window_size(
        snapshot.window_width,
        snapshot.window_height,
        (snapshot.logical_width, snapshot.logical_height),
    );
    let position = clamp_pin_position(snapshot.position, size, areas);
    let pin = with_store(|slots| {
        let mut entry = PinEntry::new(
            next_token('p'),
            snapshot.frame,
            snapshot.logical_width,
            snapshot.logical_height,
            position,
        );
        entry.window_width = size.0;
        entry.window_height = size.1;
        entry.rotation = snapshot.rotation;
        entry.flip_h = snapshot.flip_h;
        entry.flip_v = snapshot.flip_v;
        entry.opacity = snapshot.opacity;
        entry.locked = snapshot.locked;
        entry.pixel_grid = snapshot.pixel_grid;
        entry.source_kind = snapshot.source_kind;
        entry.text_theme = snapshot.text_theme;
        entry.text_size = snapshot.text_size;
        entry.text = snapshot.text;
        slots[slot] = Some(entry);
        native_from(slots, slot)
    })
    .ok_or_else(|| i18n::t("error.pin.failed"))?;
    schedule_native_persist();
    log::info!("pin restored from closed stack label={}", pin.label());
    Ok(pin)
}

/// 顺时针旋转 90°：窗口尺寸换向、以中心为不动点；缩略图折叠态同步换向展开态尺寸并保持 64×64。
pub(crate) fn native_rotate_pin(label: &str) -> Result<NativePin, String> {
    native_rotate_pin_step(label, 90)
}

/// 逆时针旋转 90°（Shift+R）：窗口尺寸换向、以中心为不动点。
pub(crate) fn native_rotate_pin_ccw(label: &str) -> Result<NativePin, String> {
    native_rotate_pin_step(label, 270)
}

fn native_rotate_pin_step(label: &str, delta_deg: u32) -> Result<NativePin, String> {
    with_entry(label, |entry| {
        entry.rotation = (entry.rotation + delta_deg) % 360;
        std::mem::swap(&mut entry.logical_width, &mut entry.logical_height);
        if entry.collapsed {
            if let Some(size) = entry.expanded_size {
                let pos = entry.expanded_position.unwrap_or(entry.position);
                let (next_pos, next_size) = rotated_geometry(pos, size);
                entry.expanded_position = Some(next_pos);
                entry.expanded_size = Some(next_size);
            }
        } else {
            let (position, size) =
                rotated_geometry(entry.position, (entry.window_width, entry.window_height));
            entry.position = position;
            entry.window_width = size.0;
            entry.window_height = size.1;
        }
    })?;
    schedule_native_persist();
    native_pin(label).ok_or_else(|| i18n::t("error.pin.source_gone"))
}

/// 切换贴图锁定状态（锁定后禁止误拖动、误缩放、方向键微调与双击动作）。
pub(crate) fn native_toggle_lock(label: &str) -> Result<NativePin, String> {
    with_entry(label, |entry| entry.locked = !entry.locked)?;
    schedule_native_persist();
    native_pin(label).ok_or_else(|| i18n::t("error.pin.source_gone"))
}

/// 切换单张贴图的像素最近邻渲染覆盖状态。
pub(crate) fn native_toggle_pixel_grid(
    label: &str,
    currently_nearest: bool,
) -> Result<NativePin, String> {
    with_entry(label, |entry| {
        entry.pixel_grid = Some(!currently_nearest);
    })?;
    schedule_native_persist();
    native_pin(label).ok_or_else(|| i18n::t("error.pin.source_gone"))
}

/// 切换文本贴图的深浅主题或字号档位并重排版像素，保持原中心、缩放比例与透明度。
pub(crate) fn native_set_text_style(
    label: &str,
    theme: PinTextTheme,
    size: PinTextSize,
) -> Result<NativePin, String> {
    let (raw_text, scale) = with_entry(label, |entry| {
        if entry.source_kind != PinSourceKind::Text {
            return Err(i18n::t("error.pin.failed"));
        }
        let Some(text) = entry.text.clone() else {
            return Err(i18n::t("error.pin.failed"));
        };
        Ok((text, entry.scale))
    })??;
    let rendered = crate::clipboard::text_render::render_text_styled(
        &raw_text,
        scale,
        TextRenderStyle { theme, size },
    )
    .map_err(fail)?;
    with_entry(label, |entry| {
        let prev_zoom = entry.zoom().clamp(MIN_ZOOM, MAX_ZOOM);
        let prev_center = if entry.collapsed {
            let pos = entry.expanded_position.unwrap_or(entry.position);
            let sz = entry
                .expanded_size
                .unwrap_or((entry.window_width, entry.window_height));
            (pos.0 + sz.0 / 2.0, pos.1 + sz.1 / 2.0)
        } else {
            (
                entry.position.0 + entry.window_width / 2.0,
                entry.position.1 + entry.window_height / 2.0,
            )
        };
        let eff_scale = rendered.frame.scale.max(f64::EPSILON);
        let mut lw = (rendered.frame.width.max(1) as f64 / eff_scale).max(f64::EPSILON);
        let mut lh = (rendered.frame.height.max(1) as f64 / eff_scale).max(f64::EPSILON);
        if quarter_turns(entry.rotation) % 2 == 1 {
            std::mem::swap(&mut lw, &mut lh);
        }
        entry.logical_width = lw;
        entry.logical_height = lh;
        entry.rgba = rendered.frame.rgba;
        entry.width = rendered.frame.width;
        entry.height = rendered.frame.height;
        entry.scale = rendered.frame.scale;
        entry.text_theme = theme;
        entry.text_size = size;
        let next_w = (lw * prev_zoom).max(1.0);
        let next_h = (lh * prev_zoom).max(1.0);
        let next_pos = (prev_center.0 - next_w / 2.0, prev_center.1 - next_h / 2.0);
        if entry.collapsed {
            entry.expanded_size = Some((next_w, next_h));
            entry.expanded_position = Some(next_pos);
        } else {
            entry.window_width = next_w;
            entry.window_height = next_h;
            entry.position = next_pos;
        }
        entry.content_seq += 1;
    })?;
    schedule_native_persist();
    native_pin(label).ok_or_else(|| i18n::t("error.pin.source_gone"))
}

/// 将指定贴图加入多组编号 `1..=4`（再次选择同组则移出），支持多组并行独立联动。
pub(crate) fn native_join_group(label: &str, group_num: u32) -> Result<NativePin, String> {
    if !(1..=4).contains(&group_num) {
        return Err(i18n::t("error.pin.group"));
    }
    let token = format!("g{group_num}");
    with_entry(label, |entry| {
        if entry.group.as_deref() == Some(token.as_str()) {
            entry.group = None;
        } else {
            entry.group = Some(token);
        }
    })?;
    schedule_native_persist();
    native_pin(label).ok_or_else(|| i18n::t("error.pin.source_gone"))
}

/// 返回指定贴图所在有效编组（成员数 >= 2）的全部成员 label；未成组返回空列表。
pub(crate) fn native_group_members(label: &str) -> Vec<String> {
    with_store(|slots| {
        let Some(slot) = slot_from_label(label) else {
            return Vec::new();
        };
        let Some(entry) = slots[slot].as_ref() else {
            return Vec::new();
        };
        if group_size(slots, &entry.group) <= 1 {
            return Vec::new();
        }
        let group = entry.group.clone();
        slots
            .iter()
            .enumerate()
            .filter(|(_, member)| member.as_ref().is_some_and(|m| m.group == group))
            .map(|(index, _)| slot_label(index))
            .collect()
    })
}

/// 键盘方向键微调贴图位置（1px / Shift+10px）；锁定贴图不可微调，编组时跳过锁定成员。
pub(crate) fn native_nudge_pin(label: &str, dx: f64, dy: f64) -> Vec<NativePin> {
    if !dx.is_finite() || !dy.is_finite() || (dx == 0.0 && dy == 0.0) {
        return Vec::new();
    }
    let targets = with_store(|slots| {
        let Some(slot) = slot_from_label(label) else {
            return Vec::new();
        };
        let Some(entry) = slots[slot].as_ref() else {
            return Vec::new();
        };
        if entry.locked {
            return Vec::new();
        }
        group_targets(slots, slot)
    });
    if targets.is_empty() {
        return Vec::new();
    }
    let moved = with_store(|slots| {
        let mut updated = Vec::new();
        for &slot in &targets {
            let Some(entry) = slots[slot].as_mut() else {
                continue;
            };
            if entry.locked {
                continue;
            }
            entry.position.0 += dx;
            entry.position.1 += dy;
            updated.push(slot);
        }
        updated
            .into_iter()
            .filter_map(|slot| native_from(slots, slot))
            .collect::<Vec<_>>()
    });
    if !moved.is_empty() {
        schedule_native_persist();
    }
    moved
}

/// 切换 64×64 缩略图折叠态与无损还原（恢复折叠前的尺寸与位置）。
pub(crate) fn native_toggle_thumbnail(label: &str) -> Result<NativePin, String> {
    with_entry(label, |entry| {
        if entry.collapsed {
            entry.collapsed = false;
            let (width, height) = entry
                .expanded_size
                .take()
                .unwrap_or((entry.logical_width, entry.logical_height));
            let position = entry.expanded_position.take().unwrap_or(entry.position);
            entry.window_width = width;
            entry.window_height = height;
            entry.position = position;
        } else {
            entry.expanded_size = Some((entry.window_width, entry.window_height));
            entry.expanded_position = Some(entry.position);
            entry.collapsed = true;
            entry.window_width = PIN_THUMBNAIL_SIZE;
            entry.window_height = PIN_THUMBNAIL_SIZE;
        }
    })?;
    native_pin(label).ok_or_else(|| i18n::t("error.pin.source_gone"))
}

/// 水平/垂直翻转：只改显示变换，复制/保存/再标注走同一变换。
pub(crate) fn native_flip_pin(label: &str, horizontal: bool) -> Result<NativePin, String> {
    with_entry(label, |entry| {
        if horizontal {
            entry.flip_h = !entry.flip_h;
        } else {
            entry.flip_v = !entry.flip_v;
        }
    })?;
    schedule_native_persist();
    native_pin(label).ok_or_else(|| i18n::t("error.pin.source_gone"))
}

pub(crate) fn native_set_opacity(label: &str, opacity: f32) -> Result<NativePin, String> {
    let opacity = opacity.clamp(MIN_OPACITY, 1.0);
    with_entry(label, |entry| entry.opacity = opacity)?;
    schedule_native_persist();
    native_pin(label).ok_or_else(|| i18n::t("error.pin.source_gone"))
}

/// 只更新穿透状态；窗口属性由宿主调用平台实现后再调用本函数。
pub(crate) fn native_set_click_through(label: &str, enabled: bool) -> Result<NativePin, String> {
    with_entry(label, |entry| entry.click_through = enabled)?;
    native_pin(label).ok_or_else(|| i18n::t("error.pin.source_gone"))
}

/// 托盘「退出贴图穿透」：清掉所有贴图的穿透标记，返回受影响的 label。
pub(crate) fn native_exit_click_through() -> Vec<String> {
    with_store(|slots| {
        let mut changed = Vec::new();
        for (slot, entry) in slots.iter_mut().enumerate() {
            let Some(entry) = entry else {
                continue;
            };
            if std::mem::replace(&mut entry.click_through, false) {
                changed.push(slot_label(slot));
            }
        }
        changed
    })
}

/// 编组全部贴图（至少两张）；组 id 随索引持久化。
pub(crate) fn native_group_all_pins() -> Result<usize, String> {
    let count = native_pin_count();
    if count < 2 {
        return Err(i18n::t("pin.error.group_need_two"));
    }
    let group = next_token('g');
    with_store(|slots| {
        for entry in slots.iter_mut().flatten() {
            entry.group = Some(group.clone());
        }
    });
    schedule_native_persist();
    Ok(count)
}

/// 从编组中解组当前贴图；只剩一个成员的组自动消散。
pub(crate) fn native_ungroup_pin(label: &str) -> Result<NativePin, String> {
    with_entry(label, |entry| entry.group = None)?;
    normalize_groups();
    schedule_native_persist();
    native_pin(label).ok_or_else(|| i18n::t("error.pin.source_gone"))
}

/// 窗口移动回执：以自身为增量起点，编组时同步移动其它未锁定成员。返回所有被
/// 移动的贴图（含自身），宿主据此更新其它窗口位置。
pub(crate) fn native_move_pin(label: &str, position: LogicalPoint) -> Vec<NativePin> {
    if !position.0.is_finite() || !position.1.is_finite() {
        return Vec::new();
    }
    let plan = with_store(|slots| {
        let slot = slot_from_label(label)?;
        let entry = slots[slot].as_ref()?;
        if entry.locked {
            return None;
        }
        Some((
            position.0 - entry.position.0,
            position.1 - entry.position.1,
            group_targets(slots, slot),
        ))
    });
    let Some((dx, dy, targets)) = plan else {
        return Vec::new();
    };
    if dx.abs() < MOVE_EPSILON && dy.abs() < MOVE_EPSILON {
        return Vec::new();
    }
    let moved = with_store(|slots| {
        let mut updated = Vec::new();
        for &slot in &targets {
            let Some(entry) = slots[slot].as_mut() else {
                continue;
            };
            if entry.locked {
                continue;
            }
            entry.position.0 += dx;
            entry.position.1 += dy;
            updated.push(slot);
        }
        updated
            .into_iter()
            .filter_map(|slot| native_from(slots, slot))
            .collect::<Vec<_>>()
    });
    if !moved.is_empty() {
        schedule_native_persist();
    }
    moved
}

/// 用户拖动窗口边缘/右下角手柄改变尺寸：严格锁定原始宽高比，钳制到缩放范围；
/// 缩略图折叠态与锁定态不接受自由拉伸。
pub(crate) fn native_resize_pin(label: &str, size: (f64, f64)) -> Option<NativePin> {
    if !size.0.is_finite() || !size.1.is_finite() {
        return None;
    }
    let (req_w, req_h) = (size.0.max(1.0), size.1.max(1.0));
    let changed = with_entry(label, |entry| {
        if entry.collapsed || entry.locked {
            return false;
        }
        if (entry.window_width - req_w).abs() < MOVE_EPSILON
            && (entry.window_height - req_h).abs() < MOVE_EPSILON
        {
            return false;
        }
        let (width, height) = aspect_locked_size(
            entry.logical_width,
            entry.logical_height,
            entry.window_width,
            entry.window_height,
            req_w,
            req_h,
        );
        if (entry.window_width - width).abs() < MOVE_EPSILON
            && (entry.window_height - height).abs() < MOVE_EPSILON
        {
            return false;
        }
        entry.window_width = width;
        entry.window_height = height;
        true
    })
    .ok()?;
    if !changed {
        return None;
    }
    schedule_native_persist();
    native_pin(label)
}

/// 滚轮缩放一步（±10%，越界钳制）；编组成员以同一锚点等比缩放。
/// `anchor` 为屏幕逻辑坐标，`None` 时以窗口中心为锚点。
pub(crate) fn native_zoom_pin(
    label: &str,
    zoom_in: bool,
    anchor: Option<LogicalPoint>,
) -> Result<Vec<NativePin>, String> {
    let (collapsed, locked, current) =
        with_entry(label, |entry| (entry.collapsed, entry.locked, entry.zoom()))?;
    if collapsed || locked {
        return Ok(Vec::new());
    }
    let target = if zoom_in {
        current * ZOOM_STEP
    } else {
        current / ZOOM_STEP
    };
    let target = target.clamp(MIN_ZOOM, MAX_ZOOM);
    let factor = target / current.max(f64::EPSILON);
    if (factor - 1.0).abs() < 1e-9 {
        // 已到缩放上下限：不产生无意义的几何变更与落盘。
        return Ok(Vec::new());
    }
    match anchor {
        Some(anchor) => native_scale_pin_at(label, factor, anchor),
        None => native_scale_pin(label, factor),
    }
}

/// 缩放重置为 1x，严格复原 `(logical_width, logical_height)` 并以窗口中心为不动点；
/// 若当前处于缩略图折叠态则同步展开至 1:1。
pub(crate) fn native_reset_zoom(label: &str) -> Result<Vec<NativePin>, String> {
    let targets = with_store(|slots| -> Result<Vec<usize>, String> {
        let slot = slot_from_label(label).ok_or_else(|| i18n::t("error.pin.window_unknown"))?;
        if slots[slot].is_none() {
            return Err(i18n::t("error.pin.source_gone"));
        }
        Ok(group_targets(slots, slot))
    })?;
    let reset = with_store(|slots| {
        let mut changed = Vec::new();
        for &slot in &targets {
            let Some(entry) = slots[slot].as_mut() else {
                continue;
            };
            if entry.locked {
                continue;
            }
            let (base_pos, base_size) = if entry.collapsed {
                entry.collapsed = false;
                let pos = entry.expanded_position.take().unwrap_or(entry.position);
                let size = entry
                    .expanded_size
                    .take()
                    .unwrap_or((entry.logical_width, entry.logical_height));
                (pos, size)
            } else {
                (entry.position, (entry.window_width, entry.window_height))
            };
            let center = (
                base_pos.0 + base_size.0 / 2.0,
                base_pos.1 + base_size.1 / 2.0,
            );
            entry.window_width = entry.logical_width.max(1.0);
            entry.window_height = entry.logical_height.max(1.0);
            entry.position = (
                center.0 - entry.window_width / 2.0,
                center.1 - entry.window_height / 2.0,
            );
            changed.push(slot);
        }
        changed
            .iter()
            .filter_map(|&slot| native_from(slots, slot))
            .collect::<Vec<_>>()
    });
    if !reset.is_empty() {
        schedule_native_persist();
    }
    Ok(reset)
}

fn native_scale_pin(label: &str, factor: f64) -> Result<Vec<NativePin>, String> {
    let anchor = with_entry(label, |entry| {
        (
            entry.position.0 + entry.window_width / 2.0,
            entry.position.1 + entry.window_height / 2.0,
        )
    })?;
    native_scale_pin_at(label, factor, anchor)
}

fn native_scale_pin_at(
    label: &str,
    factor: f64,
    anchor: LogicalPoint,
) -> Result<Vec<NativePin>, String> {
    if !factor.is_finite() || factor <= 0.0 {
        return Ok(Vec::new());
    }
    let targets = with_store(|slots| -> Result<Vec<usize>, String> {
        let slot = slot_from_label(label).ok_or_else(|| i18n::t("error.pin.window_unknown"))?;
        if slots[slot].is_none() {
            return Err(i18n::t("error.pin.source_gone"));
        }
        Ok(group_targets(slots, slot))
    })?;
    let scaled = with_store(|slots| {
        for &slot in &targets {
            let Some(entry) = slots[slot].as_mut() else {
                continue;
            };
            if entry.collapsed || entry.locked {
                continue;
            }
            let (position, size) = scaled_geometry(
                entry.position,
                (entry.window_width, entry.window_height),
                factor,
                anchor,
            );
            entry.position = position;
            entry.window_width = size.0;
            entry.window_height = size.1;
        }
        targets
            .iter()
            .filter_map(|&slot| native_from(slots, slot))
            .collect::<Vec<_>>()
    });
    if !scaled.is_empty() {
        schedule_native_persist();
    }
    Ok(scaled)
}

/// 显示器布局变化后把越界贴图钳回可见区；返回被调整的贴图。
pub(crate) fn native_clamp_pins(areas: &[LogicalRect]) -> Vec<NativePin> {
    if areas.is_empty() {
        return Vec::new();
    }
    let updates = with_store(|slots| {
        let mut moved = Vec::new();
        for (slot, entry) in slots.iter_mut().enumerate() {
            let Some(entry) = entry else {
                continue;
            };
            let clamped = clamp_pin_position(
                entry.position,
                (entry.window_width, entry.window_height),
                areas,
            );
            if (clamped.0 - entry.position.0).abs() < MOVE_EPSILON
                && (clamped.1 - entry.position.1).abs() < MOVE_EPSILON
            {
                continue;
            }
            entry.position = clamped;
            moved.push(slot);
        }
        moved
            .iter()
            .filter_map(|&slot| native_from(slots, slot))
            .collect::<Vec<_>>()
    });
    if !updates.is_empty() {
        schedule_native_persist();
    }
    updates
}

/// 当前显示内容（旋转/翻转/透明度已应用）；画面、复制、保存、再标注同源。
pub(crate) fn native_frame(label: &str) -> Result<Frame, String> {
    let entry = entry_snapshot(label)?;
    Ok(transformed_frame(&entry))
}

/// R8 文本贴图的原文；图片贴图为 `None`。
pub(crate) fn native_text(label: &str) -> Option<String> {
    with_entry(label, |entry| entry.text.clone()).ok().flatten()
}

/// 再标注回写：渲染结果替换源像素，变换归零（渲染帧已含旋转/翻转/透明度）。
/// 预览编辑器任务确认时调用；当前 native 预览仍是骨架，先把入口备好。
#[allow(dead_code)]
pub(crate) fn native_replace_content(label: &str, rendered: Frame) -> Result<NativePin, String> {
    let size = (rendered.width, rendered.height);
    with_entry(label, |entry| replace_source_content(entry, rendered))?;
    schedule_native_persist();
    log::info!("pin writeback label={label} size={}x{}", size.0, size.1);
    native_pin(label).ok_or_else(|| i18n::t("error.pin.source_gone"))
}

/// 贴图入口能力：增强常开；穿透能力按平台与托盘退出路径判定。
pub(crate) fn native_options(settings: &PinSettings, tray_available: bool) -> PinOptions {
    let supported = click_through_supported();
    let reason = if !supported {
        Some(i18n::t("pin.click_through.unsupported"))
    } else if !tray_available {
        Some(i18n::t("pin.click_through.no_tray"))
    } else {
        None
    };
    PinOptions {
        // R9：贴图增强去门控常开，增强动作入口固定可用。
        enhance: true,
        restore: settings.restore,
        double_click_action: settings.double_click_action,
        pixel_mode: settings.pixel_mode,
        text_theme: settings.text_theme,
        text_size: settings.text_size,
        click_through_supported: supported,
        click_through_reason: reason,
        tray_available,
    }
}

/// 退出清理：先同步落盘（防抖窗口内的变化不丢），再清空内存。退出不删除
/// 存储，下次启动由「重启后恢复」决定是否恢复。
///
/// `io_lock` 覆盖「置 EXITING → 写快照 → 清内存」整段：后台 worker 在同一
/// 把锁内复查 EXITING，因此不会在清空内存后把空索引写回并 prune 掉 PNG。
pub(crate) fn native_shutdown() {
    let _io = pin_store::io_lock();
    let already_exiting = EXITING.swap(true, Ordering::SeqCst);
    if !already_exiting {
        if let Err(error) = write_native_snapshot_locked() {
            log::warn!("pin persist on exit failed: {error}");
        }
    }
    with_store(|slots| {
        for slot in slots.iter_mut() {
            *slot = None;
        }
    });
    with_closed_pins(|stack| stack.clear());
}

/// 后台 worker 的落盘入口：在 `io_lock` 内复查退出闸门。返回 `Ok(false)`
/// 表示进程已进入退出流程，调用方不应再写盘或提示。
fn write_worker_snapshot() -> Result<bool, String> {
    write_worker_snapshot_with_gate(&EXITING)
}

/// 与 [`write_worker_snapshot`] 相同，但闸门显式传入，便于单测覆盖
/// 「shutdown 置位后晚到的 worker 不得再写空快照」这一策略。
fn write_worker_snapshot_with_gate(exiting: &AtomicBool) -> Result<bool, String> {
    let _io = pin_store::io_lock();
    if exiting.load(Ordering::SeqCst) {
        return Ok(false);
    }
    write_native_snapshot_locked()?;
    Ok(true)
}

#[cfg(test)]
fn write_native_snapshot() -> Result<(), String> {
    let _io = pin_store::io_lock();
    write_native_snapshot_locked()
}

/// 调用方必须持有 [`pin_store::io_lock`]：索引与内存状态在同一把锁下快照，
/// 避免与「关闭删除」或退出清空交错写回旧/空记录。
fn write_native_snapshot_locked() -> Result<(), String> {
    let dir = pin_store::dir();
    let records = snapshot_records();
    let mut contents = Vec::new();
    let mut written = Vec::new();
    for item in snapshot_pending_content() {
        let encoded = match item.text.as_deref() {
            Some(text) => crate::clipboard::text_render::encode_png_with_text(&item.frame, text),
            None => crate::capture::buffer::encode_png(&item.frame),
        };
        match encoded {
            Ok(png) => {
                contents.push((item.id.clone(), png));
                written.push((item.id, item.seq));
            }
            Err(error) => log::warn!("pin content encode failed: {}", error.user_message()),
        }
    }
    pin_store::persist_to_dir(&dir, &records, &contents)?;
    mark_persisted(&written);
    Ok(())
}

/// 防抖落盘：静默 `PERSIST_DEBOUNCE` 后写盘，期间再次变更重新计时。
fn schedule_native_persist() {
    let (lock, cv) = persist_slot();
    {
        let mut state = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        state.dirty = true;
        if state.worker {
            cv.notify_all();
            return;
        }
        state.worker = true;
        cv.notify_all();
    }
    let spawned = std::thread::Builder::new()
        .name("cropmark-pin-persist".into())
        .spawn(native_persist_worker);
    if let Err(error) = spawned {
        log::warn!("pin persist worker failed to start: {error}");
        let (lock, _) = persist_slot();
        lock.lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .worker = false;
    }
}

fn native_persist_worker() {
    loop {
        let (lock, cv) = persist_slot();
        let mut state = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        while !state.dirty {
            state = cv
                .wait(state)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        }
        state.dirty = false;
        drop(state);
        std::thread::sleep(PERSIST_DEBOUNCE);
        let dirty_again = {
            let state = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            state.dirty
        };
        if dirty_again {
            continue;
        }
        {
            let mut state = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            state.worker = false;
        }
        match write_worker_snapshot() {
            Ok(_) => {}
            Err(error) => {
                log::warn!("pin persist failed: {error}");
                crate::host::show_capture_toast(&i18n::t("toast.pin_persist_failed"));
            }
        }
        return;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(width: u32, height: u32, rgba: Vec<u8>) -> Frame {
        Frame {
            width,
            height,
            rgba,
            scale: 1.0,
        }
    }

    fn entry(frame: Frame) -> PinEntry {
        PinEntry::new("p1".into(), frame, 40.0, 20.0, (10.0, 20.0))
    }

    fn slots_with(entries: Vec<(usize, PinEntry)>) -> [Option<PinEntry>; PIN_MAX] {
        let mut slots: [Option<PinEntry>; PIN_MAX] = Default::default();
        for (slot, entry) in entries {
            slots[slot] = Some(entry);
        }
        slots
    }

    #[test]
    fn labels_round_trip_for_slots_1_to_pin_max() {
        for slot in 0..PIN_MAX {
            assert_eq!(slot_from_label(&slot_label(slot)), Some(slot));
        }
        assert_eq!(slot_from_label("pin-0"), None);
        assert_eq!(slot_from_label(&format!("pin-{}", PIN_MAX + 1)), None);
        assert_eq!(slot_from_label("pin-x"), None);
        assert_eq!(slot_from_label("preview"), None);
        assert_eq!(slot_from_label("pin-"), None);
    }

    #[test]
    fn pick_slot_rotates_from_cursor() {
        let all_free = |_| false;
        // 全空闲:从游标处取槽。
        assert_eq!(pick_slot(0, all_free), Some(0));
        assert_eq!(pick_slot(3, all_free), Some(3));
        assert_eq!(pick_slot(PIN_MAX, all_free), Some(0));
    }

    #[test]
    fn pick_slot_reuses_freed_labels_round_robin() {
        // 游标 3,槽 3..PIN_MAX 被占用:轮转到 0。
        assert_eq!(pick_slot(3, |slot| (3..PIN_MAX).contains(&slot)), Some(0));
        // 游标 0,只有 0 号占用:顺延到 1。
        assert_eq!(pick_slot(0, |slot| slot == 0), Some(1));
    }

    #[test]
    fn pick_slot_treats_cleared_store_as_idle_even_if_window_kept() {
        // 关闭贴图只清 STORE、窗口仍在:下一张必须能拿到同一槽。
        let mut store = [false; PIN_MAX];
        store[0] = true;
        assert_eq!(pick_slot(0, |slot| store[slot]), Some(1));
        store[1] = true;
        store[0] = false;
        assert_eq!(pick_slot(0, |slot| store[slot]), Some(0));
    }

    #[test]
    fn pick_slot_reports_exhaustion_at_cap() {
        let all_occupied = |_| true;
        for cursor in 0..PIN_MAX {
            assert_eq!(pick_slot(cursor, all_occupied), None);
        }
    }

    #[test]
    fn generated_tokens_are_persistable() {
        let id = next_token('p');
        let group = next_token('g');
        assert!(id.starts_with('p'));
        assert!(group.starts_with('g'));
        assert!(id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'));
        assert!(!id.is_empty() && id.len() <= 80);
        assert_ne!(id, next_token('p'));
    }

    #[test]
    fn pin_origin_centers_on_cursor_inside_work_area() {
        let (x, y) = pin_origin(
            Some((960.0, 500.0)),
            Some((0.0, 0.0, 1920.0, 1080.0)),
            400.0,
            300.0,
        );
        assert_eq!(x, 960.0 - 200.0);
        assert_eq!(y, 500.0 - 150.0);
    }

    #[test]
    fn pin_origin_clamps_into_work_area() {
        // 光标贴左上角:窗口不越过工作区原点。
        let (x, y) = pin_origin(
            Some((10.0, 10.0)),
            Some((100.0, 50.0, 1920.0, 1080.0)),
            400.0,
            300.0,
        );
        assert_eq!((x, y), (100.0, 50.0));
        // 光标贴右下角:窗口贴工作区右/下缘。
        let (x, y) = pin_origin(
            Some((2000.0, 1100.0)),
            Some((100.0, 50.0, 1920.0, 1080.0)),
            400.0,
            300.0,
        );
        assert_eq!((x, y), (100.0 + 1920.0 - 400.0, 50.0 + 1080.0 - 300.0));
    }

    #[test]
    fn pin_origin_falls_back_to_center_or_margin() {
        // 无光标:工作区中心。
        let (x, y) = pin_origin(None, Some((0.0, 0.0, 1920.0, 1080.0)), 400.0, 300.0);
        assert_eq!(x, (1920.0 - 400.0) / 2.0);
        assert_eq!(y, (1080.0 - 300.0) / 2.0);
        // 无显示器信息:固定边距。
        assert_eq!(
            pin_origin(Some((5.0, 5.0)), None, 400.0, 300.0),
            (24.0, 24.0)
        );
        assert_eq!(pin_origin(None, None, 400.0, 300.0), (24.0, 24.0));
        // 窗口大于工作区:贴齐原点,不产生负偏移。
        let (x, y) = pin_origin(
            Some((10.0, 10.0)),
            Some((50.0, 40.0, 300.0, 200.0)),
            400.0,
            300.0,
        );
        assert_eq!((x, y), (50.0, 40.0));
    }

    #[test]
    fn pin_logical_size_uses_frame_scale_without_upscale() {
        // 2x 屏上的 800x600 物理帧:逻辑 400x300。
        let (w, h) = pin_logical_size(800, 600, 2.0, 1920.0, 1080.0);
        assert!((w - 400.0).abs() < 1e-9 && (h - 300.0).abs() < 1e-9);
        // 小图不放大。
        let (w, h) = pin_logical_size(100, 100, 1.0, 1920.0, 1080.0);
        assert!((w - 100.0).abs() < 1e-9 && (h - 100.0).abs() < 1e-9);
    }

    #[test]
    fn pin_logical_size_fits_work_area_keeping_aspect() {
        let (w, h) = pin_logical_size(7680, 4320, 1.0, 1920.0, 1080.0);
        assert!(w <= 1920.0 * 0.8 + 1e-9);
        assert!(h <= 1080.0 * 0.8 + 1e-9);
        assert!((w / h - 7680.0 / 4320.0).abs() < 0.01);
        // 0 倍防御:非法 scale 不至于除零崩溃。
        let (w, h) = pin_logical_size(10, 10, 0.0, 1920.0, 1080.0);
        assert!(w.is_finite() && h.is_finite());
    }

    #[test]
    fn pin_min_size_tracks_min_zoom_without_blocking_small_pins() {
        // 大图的最小窗口是 1x 的 20%:仍可缩到 MIN_ZOOM。
        assert_eq!(pin_min_size(400.0, 300.0), (80.0, 60.0));
        // 小图不能沿用 80×60 的固定下限，否则创建/重置时被系统放大。
        assert_eq!(pin_min_size(2.0, 1.0), (1.0, 1.0));
        assert_eq!(pin_min_size(30.0, 12.0), (6.0, 2.0));
        // 非法尺寸防御：最小 1×1。
        assert_eq!(pin_min_size(f64::NAN, 0.0), (1.0, 1.0));
    }

    #[test]
    fn pin_full_message_reports_current_cap() {
        let full = pin_full_message();
        assert!(full.contains(&PIN_MAX.to_string()), "got: {full}");
    }

    #[test]
    fn quarter_turns_normalizes_to_rotation_steps() {
        assert_eq!(quarter_turns(0), 0);
        assert_eq!(quarter_turns(90), 1);
        assert_eq!(quarter_turns(270), 3);
        assert_eq!(quarter_turns(360), 0);
        assert_eq!(quarter_turns(450), 1);
    }

    #[test]
    fn rotate_frame_cw_maps_pixels_and_swaps_dimensions() {
        // 2x1 左红右蓝 → 顺时针 90° 后 1x2 上红下蓝。
        let frame = frame(2, 1, vec![255, 0, 0, 255, 0, 0, 255, 255]);
        let rotated = rotate_frame_cw(&frame);
        assert_eq!((rotated.width, rotated.height), (1, 2));
        assert_eq!(&rotated.rgba[0..4], &[255, 0, 0, 255]);
        assert_eq!(&rotated.rgba[4..8], &[0, 0, 255, 255]);
    }

    #[test]
    fn rotate_frame_four_quarters_round_trips() {
        let frame = Frame {
            width: 3,
            height: 2,
            rgba: (0..24).collect(),
            scale: 2.0,
        };
        let mut rotated = frame.clone();
        for _ in 0..4 {
            rotated = rotate_frame_cw(&rotated);
        }
        assert_eq!((rotated.width, rotated.height), (3, 2));
        assert_eq!(rotated.rgba, frame.rgba);
        assert_eq!(rotated.scale, frame.scale);
    }

    #[test]
    fn flip_frame_horizontal_mirrors_columns() {
        let frame = frame(2, 1, vec![1, 2, 3, 4, 5, 6, 7, 8]);
        let flipped = flip_frame_horizontal(&frame);
        assert_eq!((flipped.width, flipped.height), (2, 1));
        assert_eq!(&flipped.rgba[0..4], &[5, 6, 7, 8]);
        assert_eq!(&flipped.rgba[4..8], &[1, 2, 3, 4]);
    }

    #[test]
    fn flip_frame_vertical_mirrors_rows() {
        let frame = frame(2, 2, (0..16).collect());
        let flipped = flip_frame_vertical(&frame);
        assert_eq!(&flipped.rgba[0..8], &(0..16).collect::<Vec<u8>>()[8..16]);
        assert_eq!(&flipped.rgba[8..16], &(0..16).collect::<Vec<u8>>()[0..8]);
    }

    #[test]
    fn flip_twice_returns_the_original_pixels() {
        let frame = frame(3, 2, (0..24).collect());
        let horizontal = flip_frame_horizontal(&flip_frame_horizontal(&frame));
        assert_eq!(horizontal.rgba, frame.rgba);
        let vertical = flip_frame_vertical(&flip_frame_vertical(&frame));
        assert_eq!(vertical.rgba, frame.rgba);
    }

    #[test]
    fn transformed_frame_applies_rotation_and_flip_without_mutating_alpha_for_opacity() {
        let mut source = entry(frame(2, 1, vec![255, 0, 0, 200, 0, 0, 255, 255]));
        source.scale = 1.5;
        source.logical_width = 40.0;
        source.logical_height = 20.0;
        source.rotation = 90;
        source.flip_h = true;
        source.opacity = 0.5;
        let frame = transformed_frame(&source);
        // R5: 透明度仅由窗口/GPU 透明合成，transformed_frame 严禁 CPU 改写源像素 Alpha。
        assert_eq!((frame.width, frame.height), (1, 2));
        assert_eq!(frame.scale, 1.5);
        assert_eq!(&frame.rgba[0..4], &[255, 0, 0, 200]);
        assert_eq!(&frame.rgba[4..8], &[0, 0, 255, 255]);
        // 非法角度按整除归零,不越界 panic。
        let mut plain = source.clone();
        plain.rotation = 45;
        plain.flip_h = false;
        let plain = transformed_frame(&plain);
        assert_eq!((plain.width, plain.height), (2, 1));
    }

    #[test]
    fn transformed_frame_flip_matches_display_orientation() {
        // 1x2 上红下蓝,垂直翻转后上蓝下红:画面/复制/保存同源。
        let mut source = entry(frame(1, 2, vec![255, 0, 0, 255, 0, 0, 255, 255]));
        source.flip_v = true;
        let frame = transformed_frame(&source);
        assert_eq!(&frame.rgba[0..4], &[0, 0, 255, 255]);
        assert_eq!(&frame.rgba[4..8], &[255, 0, 0, 255]);
    }

    #[test]
    fn replace_source_content_preserves_opacity_and_zoom_while_resetting_orientation() {
        let mut source = entry(frame(2, 1, vec![0; 8]));
        source.logical_width = 40.0;
        source.logical_height = 20.0;
        source.window_width = 80.0;
        source.window_height = 40.0; // 2.0x zoom
        source.rotation = 90;
        source.flip_h = true;
        source.opacity = 0.4;
        let rendered = Frame {
            width: 100,
            height: 200,
            rgba: vec![1; 100 * 200 * 4],
            scale: 2.0,
        };
        replace_source_content(&mut source, rendered);
        assert_eq!((source.width, source.height), (100, 200));
        assert_eq!(source.rotation, 0);
        assert!(!source.flip_h && !source.flip_v);
        // R5: 完整保留原有透明度与 2.0x 缩放比例。
        assert!((source.opacity - 0.4).abs() < 1e-6);
        assert!((source.logical_width - 50.0).abs() < 1e-9);
        assert!((source.logical_height - 100.0).abs() < 1e-9);
        assert!((source.window_width - 100.0).abs() < 1e-6);
        assert!((source.window_height - 200.0).abs() < 1e-6);
        // 内容变化必须触发 PNG 重写。
        assert_ne!(source.persisted_seq, source.content_seq);
    }

    #[test]
    fn ensure_png_extension_normalizes_names() {
        assert_eq!(
            ensure_png_extension(PathBuf::from("shot.png")),
            PathBuf::from("shot.png")
        );
        assert_eq!(
            ensure_png_extension(PathBuf::from("shot.PNG")),
            PathBuf::from("shot.PNG")
        );
        assert_eq!(
            ensure_png_extension(PathBuf::from("shot.jpg")),
            PathBuf::from("shot.png")
        );
        assert_eq!(
            ensure_png_extension(PathBuf::from("shot")),
            PathBuf::from("shot.png")
        );
    }

    fn pin_save_temp_dir(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("cropmark-pin-save-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn write_pin_png_writes_new_file_without_leftover_partial() {
        let dir = pin_save_temp_dir("fresh");
        let path = dir.join("pin.png");
        let written = write_pin_png(&path, b"png-bytes").unwrap();
        assert_eq!(written, path);
        assert_eq!(std::fs::read(&path).unwrap(), b"png-bytes");
        // 原子写收尾后同目录只留目标文件,没有 .cropmark-part 半成品。
        let leftovers: Vec<_> = std::fs::read_dir(&dir).unwrap().flatten().collect();
        assert_eq!(leftovers.len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn write_pin_png_appends_index_instead_of_overwriting() {
        let dir = pin_save_temp_dir("unique");
        let path = dir.join("pin.png");
        std::fs::write(&path, b"original").unwrap();
        let second = write_pin_png(&path, b"second").unwrap();
        assert_eq!(second, dir.join("pin (1).png"));
        assert_eq!(std::fs::read(&path).unwrap(), b"original");
        assert_eq!(std::fs::read(&second).unwrap(), b"second");
        let third = write_pin_png(&path, b"third").unwrap();
        assert_eq!(third, dir.join("pin (2).png"));
        assert_eq!(std::fs::read(&path).unwrap(), b"original");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn write_pin_png_write_failure_leaves_no_target_or_partial() {
        let dir = pin_save_temp_dir("io-error");
        let missing = dir.join("no-such-dir");
        let path = missing.join("pin.png");
        // 父目录不存在:临时文件写失败,错误向上传播,不产生目标或半成品。
        assert!(write_pin_png(&path, b"bytes").is_err());
        assert!(!path.exists());
        assert!(!missing.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn source_frame_keeps_native_pixels_and_scale() {
        let mut source = entry(frame(1, 3, vec![9; 12]));
        source.scale = 2.0;
        let frame = source_frame(&source);
        assert_eq!((frame.width, frame.height), (1, 3));
        assert_eq!(frame.rgba, source.rgba);
        assert_eq!(frame.scale, 2.0);
    }

    #[test]
    fn entry_record_round_trips_geometry_and_transform() {
        let mut source = entry(frame(2, 2, vec![0; 16]));
        source.id = "p42-1".into();
        source.position = (100.0, 200.0);
        source.window_width = 300.0;
        source.window_height = 150.0;
        source.rotation = 270;
        source.flip_v = true;
        source.opacity = 0.75;
        source.group = Some("g1".into());
        let record = source.record();
        assert_eq!(record.id, "p42-1");
        assert_eq!((record.x, record.y), (100.0, 200.0));
        assert_eq!((record.width, record.height), (300.0, 150.0));
        assert_eq!(record.rotation, 270);
        assert!(record.flip_v && !record.flip_h);
        assert_eq!(record.opacity, 0.75);
        assert_eq!(record.group.as_deref(), Some("g1"));
    }

    #[test]
    fn rotated_geometry_keeps_the_center_and_swaps_size() {
        let (position, size) = rotated_geometry((100.0, 50.0), (400.0, 300.0));
        assert_eq!(size, (300.0, 400.0));
        // 中心不变:(100+200, 50+150) == (150+150, 100+200)。
        assert_eq!(
            (position.0 + size.0 / 2.0, position.1 + size.1 / 2.0),
            (300.0, 200.0)
        );
    }

    #[test]
    fn scaled_geometry_scales_around_the_anchor() {
        let (position, size) = scaled_geometry((100.0, 100.0), (200.0, 100.0), 2.0, (0.0, 0.0));
        assert_eq!(position, (200.0, 200.0));
        assert_eq!(size, (400.0, 200.0));
        // 锚点自身不动。
        let (position, _) = scaled_geometry((50.0, 60.0), (10.0, 10.0), 0.5, (50.0, 60.0));
        assert_eq!(position, (50.0, 60.0));
    }

    #[test]
    fn clamp_pin_position_keeps_pins_inside_the_visible_area() {
        let areas = [(0.0, 0.0, 1920.0, 1080.0)];
        // 已在可见区内:原样返回。
        assert_eq!(
            clamp_pin_position((100.0, 100.0), (400.0, 300.0), &areas),
            (100.0, 100.0)
        );
        // 越界:拉回显示器内。
        assert_eq!(
            clamp_pin_position((1800.0, 1000.0), (400.0, 300.0), &areas),
            (1920.0 - 400.0, 1080.0 - 300.0)
        );
        assert_eq!(
            clamp_pin_position((-500.0, -500.0), (400.0, 300.0), &areas),
            (0.0, 0.0)
        );
    }

    #[test]
    fn clamp_pin_position_prefers_the_monitor_with_overlap() {
        // 双屏:右屏在主屏右侧。已在右屏区域内 → 不动。
        let areas = [(0.0, 0.0, 1920.0, 1080.0), (1920.0, 0.0, 1920.0, 1080.0)];
        assert_eq!(
            clamp_pin_position((2000.0, 100.0), (400.0, 300.0), &areas),
            (2000.0, 100.0)
        );
    }

    #[test]
    fn clamp_pin_position_moves_pins_back_from_a_removed_monitor() {
        // 记录来自已拔掉的第二块屏:无重叠时取中心最近的显示器。
        let areas = [(0.0, 0.0, 1920.0, 1080.0)];
        assert_eq!(
            clamp_pin_position((2600.0, 200.0), (400.0, 300.0), &areas),
            (1920.0 - 400.0, 200.0)
        );
    }

    #[test]
    fn clamp_pin_position_handles_window_larger_than_a_monitor() {
        let areas = [(100.0, 50.0, 300.0, 200.0)];
        assert_eq!(
            clamp_pin_position((500.0, 500.0), (400.0, 300.0), &areas),
            (100.0, 50.0)
        );
        // 无显示器信息:不移动。
        assert_eq!(
            clamp_pin_position((5.0, 6.0), (400.0, 300.0), &[]),
            (5.0, 6.0)
        );
    }

    #[test]
    fn rotated_logical_size_follows_rotation_orientation() {
        assert_eq!(rotated_logical_size(800, 600, 2.0, 0), (400.0, 300.0));
        assert_eq!(rotated_logical_size(800, 600, 2.0, 90), (300.0, 400.0));
        assert_eq!(rotated_logical_size(800, 600, 2.0, 270), (300.0, 400.0));
    }

    #[test]
    fn sanitize_window_size_falls_back_to_logical_size() {
        assert_eq!(sanitize_window_size(0.0, 0.0, (40.0, 20.0)), (40.0, 20.0));
        assert_eq!(
            sanitize_window_size(-5.0, f64::NAN, (40.0, 20.0)),
            (40.0, 20.0)
        );
        assert_eq!(sanitize_window_size(80.0, 40.0, (40.0, 20.0)), (80.0, 40.0));
    }

    #[test]
    fn grouping_is_only_effective_with_two_members() {
        let mut first = entry(frame(1, 1, vec![0; 4]));
        first.group = Some("g1".into());
        let mut second = entry(frame(1, 1, vec![0; 4]));
        second.group = Some("g1".into());
        let slots = slots_with(vec![(0, first), (1, second)]);
        let state = state_from(&slots, "pin-1", slots[0].as_ref().unwrap());
        assert!(state.grouped);
        assert_eq!(state.group_size, 2);
        // 组内只剩自己:按未分组处理(避免孤立组 id 无法退出)。
        let mut loner = entry(frame(1, 1, vec![0; 4]));
        loner.group = Some("g9".into());
        let slots = slots_with(vec![(0, loner)]);
        let state = state_from(&slots, "pin-1", slots[0].as_ref().unwrap());
        assert!(!state.grouped);
        assert_eq!(state.group_size, 1);
    }

    #[test]
    fn copy_kind_marks_text_pins_and_defaults_to_image() {
        let mut text_entry = entry(frame(1, 1, vec![0; 4]));
        text_entry.text = Some("第一行\nsecond".into());
        let slots = slots_with(vec![(0, text_entry)]);
        let state = state_from(&slots, "pin-1", slots[0].as_ref().unwrap());
        assert_eq!(state.copy_kind, PinCopyKind::Text);
        let slots = slots_with(vec![(0, entry(frame(1, 1, vec![0; 4])))]);
        let state = state_from(&slots, "pin-1", slots[0].as_ref().unwrap());
        assert_eq!(state.copy_kind, PinCopyKind::Image);
    }

    #[test]
    fn close_targets_keep_other_pins_when_ungrouped() {
        let slots = slots_with(vec![
            (0, entry(frame(1, 1, vec![0; 4]))),
            (1, entry(frame(1, 1, vec![1; 4]))),
            (2, entry(frame(1, 1, vec![2; 4]))),
        ]);
        assert_eq!(
            close_target_labels(&slots, "pin-2"),
            vec!["pin-2".to_string()]
        );
        assert_eq!(
            close_target_labels(&slots, "pin-1"),
            vec!["pin-1".to_string()]
        );
        assert_eq!(
            close_target_labels(&slots, "pin-3"),
            vec!["pin-3".to_string()]
        );
    }

    #[test]
    fn close_targets_close_the_whole_group_only() {
        let mut first = entry(frame(1, 1, vec![0; 4]));
        first.group = Some("g1".into());
        let mut middle = entry(frame(1, 1, vec![1; 4]));
        middle.group = Some("g1".into());
        let mut third = entry(frame(1, 1, vec![2; 4]));
        third.group = Some("g1".into());
        let mut outsider = entry(frame(1, 1, vec![3; 4]));
        outsider.group = Some("g2".into());
        let mut partner = entry(frame(1, 1, vec![4; 4]));
        partner.group = Some("g2".into());
        let slots = slots_with(vec![
            (0, first),
            (1, middle),
            (2, third),
            (3, outsider),
            (4, partner),
        ]);
        assert_eq!(
            close_target_labels(&slots, "pin-2"),
            vec![
                "pin-1".to_string(),
                "pin-2".to_string(),
                "pin-3".to_string()
            ]
        );
        assert_eq!(
            close_target_labels(&slots, "pin-4"),
            vec!["pin-4".to_string(), "pin-5".to_string()]
        );
    }

    #[test]
    fn close_targets_treat_singleton_group_and_unknown_labels_as_narrow() {
        let mut loner = entry(frame(1, 1, vec![0; 4]));
        loner.group = Some("g-only".into());
        let slots = slots_with(vec![(2, loner)]);
        assert_eq!(
            close_target_labels(&slots, "pin-3"),
            vec!["pin-3".to_string()]
        );
        assert!(close_target_labels(&slots, "pin-1").is_empty());
        assert!(close_target_labels(&slots, "preview").is_empty());
        assert!(close_target_labels(&slots, &format!("pin-{}", PIN_MAX + 1)).is_empty());
    }

    #[test]
    fn group_targets_link_members_only_when_grouped() {
        let mut first = entry(frame(1, 1, vec![0; 4]));
        first.group = Some("g1".into());
        let mut second = entry(frame(1, 1, vec![0; 4]));
        second.group = Some("g1".into());
        let slots = slots_with(vec![(0, first), (2, second)]);
        // R9:贴图增强常开,编组成员始终联动。
        assert_eq!(group_targets(&slots, 0), vec![0, 2]);
        // 未编组:只移动自己。
        let mut solo = entry(frame(1, 1, vec![0; 4]));
        solo.group = None;
        let slots = slots_with(vec![(0, solo)]);
        assert_eq!(group_targets(&slots, 0), vec![0]);
    }

    #[cfg(not(target_os = "linux"))]
    #[test]
    fn click_through_is_supported_on_windows_and_macos() {
        assert!(click_through_supported());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn wayland_sessions_are_detected_for_click_through() {
        assert!(wayland_session(None, true));
        assert!(wayland_session(Some("wayland"), false));
        assert!(wayland_session(Some("Wayland"), false));
        assert!(!wayland_session(Some("x11"), false));
        assert!(!wayland_session(None, false));
    }

    // -----------------------------------------------------------------------
    // native 宿主接口：共享全局 STORE，测试串行执行并在结束时清空。
    // -----------------------------------------------------------------------

    fn native_test_guard() -> std::sync::MutexGuard<'static, ()> {
        static LOCK: Mutex<()> = Mutex::new(());
        let guard = LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        with_store(|slots| {
            for slot in slots.iter_mut() {
                *slot = None;
            }
        });
        with_closed_pins(|stack| stack.clear());
        guard
    }

    fn tiny_frame(tint: u8) -> Frame {
        Frame {
            width: 2,
            height: 1,
            rgba: vec![tint, 0, 0, 255, tint, 0, 0, 255],
            scale: 1.0,
        }
    }

    fn open_native(tint: u8) -> NativePin {
        native_open_pin(
            tiny_frame(tint),
            None,
            Some((500.0, 400.0)),
            Some((0.0, 0.0, 1920.0, 1080.0)),
        )
        .expect("native pin should open")
    }

    fn close_all_for_test() {
        let labels: Vec<String> = native_pins()
            .into_iter()
            .map(|pin| pin.label().to_owned())
            .collect();
        for label in labels {
            native_close_pin(&label);
        }
    }

    #[test]
    fn native_pins_rotate_through_slots_and_reject_the_ninth() {
        let _guard = native_test_guard();
        let mut labels = Vec::new();
        for index in 0..PIN_MAX {
            let pin = open_native(index as u8);
            labels.push(pin.label().to_owned());
            // 2x1 物理帧在 1x 下逻辑尺寸也是 2x1（工作区足够大，不缩小）。
            assert!((pin.state.window_width - 2.0).abs() < 1e-6);
            assert!((pin.state.window_height - 1.0).abs() < 1e-6);
            // 以光标为中心，钳入工作区。
            assert!((pin.position.0 - 499.0).abs() < 1e-6);
            assert!((pin.position.1 - 399.5).abs() < 1e-6);
        }
        let mut sorted = labels.clone();
        sorted.sort();
        let mut expected: Vec<String> = (1..=PIN_MAX).map(|slot| format!("pin-{slot}")).collect();
        expected.sort();
        assert_eq!(sorted, expected);
        assert!(native_open_pin(tiny_frame(9), None, None, None).is_err());
        close_all_for_test();
        assert_eq!(native_pin_count(), 0);
    }

    #[test]
    fn native_close_removes_state_and_closes_the_group() {
        let _guard = native_test_guard();
        let first = open_native(1);
        let second = open_native(2);
        let third = open_native(3);
        assert_eq!(native_group_all_pins().unwrap(), 3);
        let closed = native_close_pin(first.label());
        assert!(closed.contains(&second.label().to_owned()));
        assert!(closed.contains(&third.label().to_owned()));
        assert_eq!(native_pin_count(), 0);
        assert!(native_pin(second.label()).is_none());
    }

    #[test]
    fn native_move_and_zoom_keep_grouped_pins_in_sync() {
        let _guard = native_test_guard();
        let first = open_native(1);
        let second = open_native(2);
        native_group_all_pins().unwrap();

        let moved = native_move_pin(
            first.label(),
            (first.position.0 + 30.0, first.position.1 + 20.0),
        );
        assert_eq!(moved.len(), 2);
        let partner = native_pin(second.label()).unwrap();
        assert!((partner.position.0 - (second.position.0 + 30.0)).abs() < 1e-6);
        assert!((partner.position.1 - (second.position.1 + 20.0)).abs() < 1e-6);

        let before = native_pin(first.label()).unwrap().state.window_width;
        let zoomed = native_zoom_pin(first.label(), true, None).unwrap();
        assert_eq!(zoomed.len(), 2);
        let after = native_pin(first.label()).unwrap().state.window_width;
        assert!(after > before);
        // 编组内成员按同一倍率缩放。
        let partner_after = native_pin(second.label()).unwrap();
        assert!((partner_after.state.window_width - after).abs() < 1e-6);

        native_reset_zoom(first.label()).unwrap();
        let reset = native_pin(first.label()).unwrap();
        assert!((reset.state.window_width - 2.0).abs() < 1e-6);
        close_all_for_test();
    }

    #[test]
    fn native_rotate_resize_flip_and_opacity_update_the_snapshot() {
        let _guard = native_test_guard();
        let pin = open_native(4);
        let rotated = native_rotate_pin(pin.label()).unwrap();
        assert_eq!(rotated.state.rotation, 90);
        assert!((rotated.state.window_width - 1.0).abs() < 1e-6);
        assert!((rotated.state.window_height - 2.0).abs() < 1e-6);
        // 以中心为不动点：旋转前后窗口中心一致。
        let before_center = (
            pin.position.0 + pin.state.window_width / 2.0,
            pin.position.1 + pin.state.window_height / 2.0,
        );
        let after_center = (
            rotated.position.0 + rotated.state.window_width / 2.0,
            rotated.position.1 + rotated.state.window_height / 2.0,
        );
        assert!((before_center.0 - after_center.0).abs() < 1e-6);
        assert!((before_center.1 - after_center.1).abs() < 1e-6);

        let flipped = native_flip_pin(pin.label(), true).unwrap();
        assert!(flipped.state.flip_h);
        let faded = native_set_opacity(pin.label(), 0.5).unwrap();
        assert!((faded.state.opacity - 0.5).abs() < 1e-6);
        // 低于下限的透明度被钳制，避免完全不可见。
        let clamped = native_set_opacity(pin.label(), 0.0).unwrap();
        assert!((clamped.state.opacity - MIN_OPACITY).abs() < 1e-6);

        // 旋转 90° 后逻辑尺寸为 1×2（宽高比 1:2）；拖拽缩放严格锁定原始宽高比并受 MAX_ZOOM(5x) 钳制。
        let resized = native_resize_pin(pin.label(), (4.0, 2.0)).unwrap();
        assert!((resized.state.window_width - 4.0).abs() < 1e-6);
        assert!((resized.state.window_height - 8.0).abs() < 1e-6);
        assert!(
            (resized.state.window_width / resized.state.window_height - 0.5).abs() < 1e-6,
            "resize must preserve rotated aspect ratio"
        );
        close_all_for_test();
    }

    #[test]
    fn aspect_locked_resize_preserves_ratio_and_reset_restores_exact_one_to_one() {
        let _guard = native_test_guard();
        let wide = Frame {
            width: 200,
            height: 100,
            rgba: vec![12; 200 * 100 * 4],
            scale: 1.0,
        };
        let pin = native_open_pin(wide, None, Some((400.0, 300.0)), Some((0.0, 0.0, 1920.0, 1080.0)))
            .expect("pin should open");

        // 传入非等比目标 (300, 260)：高相对变化更大 (+160% vs +50%)，按 2:1 锁比应得 (520, 260)。
        let resized = native_resize_pin(pin.label(), (300.0, 260.0)).unwrap();
        assert!((resized.state.window_width - 520.0).abs() < 1e-6);
        assert!((resized.state.window_height - 260.0).abs() < 1e-6);
        assert!(
            (resized.state.window_width / resized.state.window_height - 2.0).abs() < 1e-6
        );

        // 重置缩放精确回到 1:1 (200×100)。
        let reset = native_reset_zoom(pin.label()).unwrap();
        assert_eq!(reset.len(), 1);
        assert!((reset[0].state.window_width - 200.0).abs() < 1e-6);
        assert!((reset[0].state.window_height - 100.0).abs() < 1e-6);
        close_all_for_test();
    }

    #[test]
    fn thumbnail_collapse_and_expand_round_trips_and_keeps_v1_record_compatible() {
        let _guard = native_test_guard();
        let wide = Frame {
            width: 300,
            height: 180,
            rgba: vec![9; 300 * 180 * 4],
            scale: 1.0,
        };
        let pin = native_open_pin(
            wide,
            None,
            Some((500.0, 400.0)),
            Some((0.0, 0.0, 1920.0, 1080.0)),
        )
        .unwrap();
        let orig_pos = pin.position;
        let orig_size = (pin.state.window_width, pin.state.window_height);

        let collapsed = native_toggle_thumbnail(pin.label()).unwrap();
        assert!(collapsed.state.collapsed);
        assert!((collapsed.state.window_width - PIN_THUMBNAIL_SIZE).abs() < 1e-6);
        assert!((collapsed.state.window_height - PIN_THUMBNAIL_SIZE).abs() < 1e-6);
        assert_eq!(
            pin_min_size_for_state(&collapsed.state),
            (PIN_THUMBNAIL_SIZE, PIN_THUMBNAIL_SIZE)
        );
        // 折叠态下持久化记录仍保留展开态尺寸，保证 pin_store v1 向后兼容且重启不失真。
        let records = snapshot_records();
        assert_eq!(records.len(), 1);
        assert!((records[0].width - orig_size.0).abs() < 1e-6);
        assert!((records[0].height - orig_size.1).abs() < 1e-6);
        // 折叠态忽略自由 resize 与滚轮缩放。
        assert!(native_resize_pin(pin.label(), (120.0, 120.0)).is_none());
        assert!(native_zoom_pin(pin.label(), true, None).unwrap().is_empty());

        // 移动缩略图到屏幕角落后还原：恢复折叠前原始位置与尺寸。
        let _ = native_move_pin(pin.label(), (20.0, 20.0));
        let expanded = native_toggle_thumbnail(pin.label()).unwrap();
        assert!(!expanded.state.collapsed);
        assert!((expanded.state.window_width - orig_size.0).abs() < 1e-6);
        assert!((expanded.state.window_height - orig_size.1).abs() < 1e-6);
        assert!((expanded.position.0 - orig_pos.0).abs() < 1e-6);
        assert!((expanded.position.1 - orig_pos.1).abs() < 1e-6);
        close_all_for_test();
    }

    #[test]
    fn closed_pin_stack_restores_lifo_respects_cap_and_preserves_stack_when_full() {
        let _guard = native_test_guard();
        let areas = [(0.0, 0.0, 1920.0, 1080.0)];
        assert!(!has_closed_pins());
        assert!(native_restore_last_closed_pin(&areas).is_err());

        // 关闭超过上限（20 张）：只保留最近 CLOSED_PIN_CAP(16) 张。
        for i in 0..20u8 {
            let p = open_native(i);
            let _ = native_set_opacity(p.label(), (0.1 + f32::from(i) * 0.04).min(1.0));
            let _ = native_close_pin(p.label());
        }
        assert_eq!(closed_pin_count(), CLOSED_PIN_CAP);
        assert!(has_closed_pins());

        // 栈顶是最晚关闭的第 19 张（opacity ≈ 0.86）。
        let restored = native_restore_last_closed_pin(&areas).unwrap();
        assert!((restored.state.opacity - 0.86).abs() < 0.01);
        assert_eq!(closed_pin_count(), CLOSED_PIN_CAP - 1);

        // 占满全部 PIN_MAX(24) 槽后尝试恢复：应返回满员错误且不得弹出栈顶。
        while native_pin_count() < PIN_MAX {
            let _ = open_native(99);
        }
        let before = closed_pin_count();
        let err = native_restore_last_closed_pin(&areas).unwrap_err();
        assert_eq!(err, pin_full_message());
        assert_eq!(closed_pin_count(), before);
        close_all_for_test();
    }

    #[test]
    fn clipboard_pin_content_maps_images_files_colors_and_rejects_empty() {
        use crate::clipboard::read::ClipboardContent;

        let style = TextRenderStyle::default();
        let image = Frame {
            width: 4,
            height: 3,
            rgba: vec![10; 4 * 3 * 4],
            scale: 1.0,
        };
        let prepared = prepare_clipboard_content(ClipboardContent::Image(image.clone()), 1.0, style).unwrap();
        assert_eq!((prepared.frame.width, prepared.frame.height), (4, 3));
        assert!(prepared.text.is_none());
        assert_eq!(prepared.source_kind, PinSourceKind::Image);
        assert!(!prepared.truncated);
        assert!(!prepared.downsampled);

        let file_prepared = prepare_clipboard_content(
            ClipboardContent::ImageFile {
                frame: image,
                downsampled: true,
            },
            1.0,
            style,
        )
        .unwrap();
        assert!(file_prepared.downsampled);
        assert_eq!(file_prepared.source_kind, PinSourceKind::Image);

        // R1/R5: HEX/RGB/HSL 色值均走色块渲染，且保留原色值文本供复制还原。
        for raw in ["#ff0000", "rgb(18, 52, 86)", "hsl(210, 65%, 20%)"] {
            let color = prepare_clipboard_content(ClipboardContent::Text(raw.into()), 1.0, style)
                .expect("color text should render a block");
            assert!(color.frame.width > 0 && color.frame.height > 0);
            assert_eq!(color.source_kind, PinSourceKind::Color);
            assert_eq!(color.text.as_deref(), Some(raw));
        }

        assert!(prepare_clipboard_content(ClipboardContent::Empty, 1.0, style).is_err());
        assert!(prepare_clipboard_content(ClipboardContent::Unsupported, 1.0, style).is_err());
    }

    #[test]
    fn native_clipboard_entry_opens_a_pin_from_prepared_content() {
        let _guard = native_test_guard();
        use crate::clipboard::read::ClipboardContent;

        let image = Frame {
            width: 6,
            height: 4,
            rgba: vec![42; 6 * 4 * 4],
            scale: 1.0,
        };
        let prepared =
            prepare_clipboard_content(ClipboardContent::Image(image), 1.0, TextRenderStyle::default())
                .unwrap();
        let result = native_pin_from_prepared(
            prepared,
            Some((500.0, 400.0)),
            Some((0.0, 0.0, 1920.0, 1080.0)),
        )
        .expect("clipboard content should open a native pin");
        assert!(!result.truncated);
        assert_eq!(result.pin.state.copy_kind, PinCopyKind::Image);
        assert!((result.pin.state.window_width - 6.0).abs() < 1e-6);
        assert_eq!(native_pin_count(), 1);
        close_all_for_test();
    }

    #[test]
    fn lock_nudge_ccw_rotate_and_selective_multi_group_work() {
        let _guard = native_test_guard();
        let p1 = open_native(1);
        let p2 = open_native(2);
        let p3 = open_native(3);
        let p4 = open_native(4);

        // 逆时针旋转 90° -> 270°。
        let ccw = native_rotate_pin_ccw(p1.label()).unwrap();
        assert_eq!(ccw.state.rotation, 270);

        // 多组选择性编组：p1/p2 进 G1，p3/p4 进 G2，互不干扰。
        native_join_group(p1.label(), 1).unwrap();
        let p2_g1 = native_join_group(p2.label(), 1).unwrap();
        assert!(p2_g1.state.grouped);
        assert_eq!(p2_g1.state.group_number, Some(1));
        assert_eq!(p2_g1.state.group_size, 2);

        native_join_group(p3.label(), 2).unwrap();
        let p4_g2 = native_join_group(p4.label(), 2).unwrap();
        assert!(p4_g2.state.grouped);
        assert_eq!(p4_g2.state.group_number, Some(2));
        assert_eq!(native_group_members(p1.label()).len(), 2);
        assert_eq!(native_group_members(p3.label()).len(), 2);

        // 方向键微调 G1 只移动 G1，不移动 G2。
        let p3_before = native_pin(p3.label()).unwrap().position;
        let nudged = native_nudge_pin(p1.label(), 10.0, -5.0);
        assert_eq!(nudged.len(), 2);
        assert_eq!(native_pin(p3.label()).unwrap().position, p3_before);

        // 锁定 p1 后禁止微调、拖拽移动、拉伸与缩放。
        let locked = native_toggle_lock(p1.label()).unwrap();
        assert!(locked.state.locked);
        assert!(native_nudge_pin(p1.label(), 1.0, 0.0).is_empty());
        assert!(native_move_pin(p1.label(), (0.0, 0.0)).is_empty());
        assert!(native_resize_pin(p1.label(), (20.0, 10.0)).is_none());
        assert!(native_zoom_pin(p1.label(), true, None).unwrap().is_empty());

        close_all_for_test();
    }

    #[test]
    fn shutdown_blocks_late_worker_snapshot_from_pruning_content() {
        let _guard = native_test_guard();
        let pin = open_native(5);
        write_native_snapshot().expect("snapshot should write");
        let dir = pin_store::dir();
        let record = pin_store::load_from_dir(&dir)
            .into_iter()
            .find(|record| (record.width - 2.0).abs() < 1e-6 && (record.height - 1.0).abs() < 1e-6)
            .expect("open pin should be persisted");
        let id = record.id.clone();

        // 模拟退出：在 io_lock 内推进闸门并清空内存；晚到的 worker 必须被
        // 同一把锁内的闸门拦住，不能写空索引把 PNG prune 掉。
        let exiting = AtomicBool::new(false);
        assert!(write_worker_snapshot_with_gate(&exiting).unwrap());
        {
            let _io = pin_store::io_lock();
            exiting.store(true, Ordering::SeqCst);
            with_store(|slots| {
                for slot in slots.iter_mut() {
                    *slot = None;
                }
            });
        }
        assert!(!write_worker_snapshot_with_gate(&exiting).unwrap());
        assert_eq!(native_pin_count(), 0);
        assert!(pin_store::load_from_dir(&dir)
            .iter()
            .any(|record| record.id == id));
        assert!(dir.join(format!("{id}.png")).exists());
        assert!(is_pin_label(pin.label()));

        // 清理测试目录，避免影响后续用例。
        let _io = pin_store::io_lock();
        pin_store::remove_files(&dir, &id);
        let _ = pin_store::write_index_to_dir(&dir, &[]);
    }

    #[test]
    fn native_reset_zoom_returns_a_small_pin_to_one_to_one() {
        let _guard = native_test_guard();
        let frame = Frame {
            width: 3,
            height: 2,
            rgba: vec![1; 3 * 2 * 4],
            scale: 1.0,
        };
        let pin = native_open_pin(frame, None, None, Some((0.0, 0.0, 1920.0, 1080.0)))
            .expect("small pin should open");
        assert!((pin.state.window_width - 3.0).abs() < 1e-6);

        for _ in 0..4 {
            let _ = native_zoom_pin(pin.label(), false, None).unwrap();
        }
        let zoomed = native_pin(pin.label()).unwrap();
        assert!(zoomed.state.window_width < pin.state.window_width);

        native_reset_zoom(pin.label()).unwrap();
        let reset = native_pin(pin.label()).unwrap();
        assert!((reset.state.window_width - 3.0).abs() < 1e-6);
        assert!((reset.state.window_height - 2.0).abs() < 1e-6);
        let (min_w, min_h) = pin_min_size(reset.state.logical_width, reset.state.logical_height);
        assert!(min_w <= reset.state.window_width && min_h <= reset.state.window_height);
        close_all_for_test();
    }

    #[test]
    fn native_open_png_uses_the_history_scale_for_logical_size() {
        let _guard = native_test_guard();
        let frame = Frame {
            width: 40,
            height: 20,
            rgba: vec![255; 40 * 20 * 4],
            scale: 1.0,
        };
        let png = crate::capture::buffer::encode_png(&frame).unwrap();
        // 历史索引记录 2x 缩放：窗口逻辑尺寸应为 20x10，而不是文件里的 40x20。
        let pin = native_open_png(png, 2.0, None, Some((0.0, 0.0, 1920.0, 1080.0))).unwrap();
        assert!((pin.state.window_width - 20.0).abs() < 1e-6);
        assert!((pin.state.window_height - 10.0).abs() < 1e-6);
        assert_eq!(pin.state.copy_kind, PinCopyKind::Image);
        close_all_for_test();
    }

    #[test]
    fn native_close_deletes_index_and_content() {
        let _guard = native_test_guard();
        let pin = open_native(7);
        write_native_snapshot().expect("snapshot should write");
        let dir = pin_store::dir();
        let record = pin_store::load_from_dir(&dir)
            .into_iter()
            .find(|record| (record.width - 2.0).abs() < 1e-6 && (record.height - 1.0).abs() < 1e-6)
            .expect("open pin should be persisted with its geometry");
        assert!(dir.join(record.file_name()).exists());

        let id = record.id.clone();
        native_close_pin(pin.label());
        let dir = pin_store::dir();
        assert!(
            !pin_store::load_from_dir(&dir)
                .iter()
                .any(|record| record.id == id),
            "closed pins must leave the index so they are not restored"
        );
        assert!(
            !dir.join(format!("{id}.png")).exists(),
            "closed pins must delete their content PNG"
        );
    }

    #[test]
    fn native_click_through_flags_clear_globally() {
        let _guard = native_test_guard();
        let first = open_native(1);
        let second = open_native(2);
        native_set_click_through(first.label(), true).unwrap();
        native_set_click_through(second.label(), true).unwrap();
        assert!(native_pin(first.label()).unwrap().state.click_through);
        assert!(has_click_through());
        let cleared = native_exit_click_through();
        assert_eq!(cleared.len(), 2);
        assert!(!native_pin(first.label()).unwrap().state.click_through);
        assert!(!has_click_through());
        close_all_for_test();
    }

    #[test]
    fn native_reset_zoom_skips_locked_pins_including_group_members() {
        let _guard = native_test_guard();
        let first = open_native(1);
        let second = open_native(2);
        native_join_group(first.label(), 1).unwrap();
        native_join_group(second.label(), 1).unwrap();
        // 先一起放大，再锁定 first。
        native_zoom_pin(first.label(), true, None).unwrap();
        let zoomed_first = native_pin(first.label()).unwrap();
        let zoomed_second = native_pin(second.label()).unwrap();
        assert!(zoomed_first.state.window_width > zoomed_first.state.logical_width);
        assert!(zoomed_second.state.window_width > zoomed_second.state.logical_width);

        native_toggle_lock(first.label()).unwrap();
        // 对锁定贴图直接重置缩放 -> 不得改动已锁定的 first，同组未锁定的 second 可正常重置。
        let reset = native_reset_zoom(first.label()).unwrap();
        assert_eq!(reset.len(), 1);
        assert_eq!(reset[0].label(), second.label());

        let after_first = native_pin(first.label()).unwrap();
        assert!((after_first.state.window_width - zoomed_first.state.window_width).abs() < 1e-6);
        assert!((after_first.position.0 - zoomed_first.position.0).abs() < 1e-6);

        let after_second = native_pin(second.label()).unwrap();
        assert!((after_second.state.window_width - after_second.state.logical_width).abs() < 1e-6);
        close_all_for_test();
    }
}
