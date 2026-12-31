use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::Serialize;

use crate::capture::buffer::Frame;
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
/// 最近关闭贴图恢复栈总内存预算（默认以快速 PNG 压缩保存，避免 16 张 4K 原图常驻数百 MB）。
const CLOSED_PIN_MAX_BYTES: usize = 24 * 1024 * 1024;
/// 超过该阈值的原图在后台异步压缩为 PNG，避免关闭大图时阻塞 UI 线程。
const CLOSED_PIN_ASYNC_COMPRESS_BYTES: usize = 1024 * 1024;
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

/// 已关闭贴图快照的像素存储：优先压缩为 PNG 节省 90%+ 内存，超大图先暂存原始帧并在后台异步压缩。
#[derive(Debug, Clone)]
enum ClosedPinPixels {
    Raw(Frame),
    Png { bytes: Vec<u8>, scale: f64 },
}

impl ClosedPinPixels {
    fn approx_bytes(&self) -> usize {
        match self {
            Self::Raw(frame) => frame.rgba.len(),
            Self::Png { bytes, .. } => bytes.len(),
        }
    }

    fn into_frame(self) -> Result<Frame, String> {
        match self {
            Self::Raw(frame) => Ok(frame),
            Self::Png { bytes, scale } => {
                let mut frame = crate::capture::buffer::decode_png(&bytes).map_err(fail)?;
                frame.scale = scale;
                Ok(frame)
            }
        }
    }
}

fn encode_fast_png(frame: &Frame) -> Option<Vec<u8>> {
    use image::codecs::png::{CompressionType, FilterType, PngEncoder};
    use image::ImageEncoder;
    let mut bytes = Vec::new();
    let encoder = PngEncoder::new_with_quality(
        &mut bytes,
        CompressionType::Fast,
        FilterType::Adaptive,
    );
    encoder
        .write_image(
            &frame.rgba,
            frame.width,
            frame.height,
            image::ExtendedColorType::Rgba8,
        )
        .ok()?;
    if bytes.is_empty() {
        None
    } else {
        Some(bytes)
    }
}

/// 最近关闭贴图的会话内恢复快照（保存原像素、几何与变换，有界保留）。
#[derive(Debug, Clone)]
struct ClosedPinSnapshot {
    snapshot_id: u64,
    pixels: ClosedPinPixels,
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
    fn from_entry(entry: &PinEntry) -> (Self, Option<Frame>) {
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
        let frame = source_frame(entry);
        let snapshot_id = NEXT_TOKEN.fetch_add(1, Ordering::SeqCst);
        let (pixels, async_compress_frame) = if frame.rgba.len() <= CLOSED_PIN_ASYNC_COMPRESS_BYTES
        {
            match encode_fast_png(&frame) {
                Some(bytes) => (
                    ClosedPinPixels::Png {
                        bytes,
                        scale: frame.scale,
                    },
                    None,
                ),
                None => (ClosedPinPixels::Raw(frame), None),
            }
        } else {
            let for_bg = frame.clone();
            (ClosedPinPixels::Raw(frame), Some(for_bg))
        };
        (
            Self {
                snapshot_id,
                pixels,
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
            },
            async_compress_frame,
        )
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

fn trim_closed_pins_budget(stack: &mut VecDeque<ClosedPinSnapshot>) {
    let mut total: usize = stack.iter().map(|s| s.pixels.approx_bytes()).sum();
    // 至少保留最新 1 条，避免关闭单张超大图后完全无法恢复。
    while stack.len() > 1 && total > CLOSED_PIN_MAX_BYTES {
        if let Some(evicted) = stack.pop_front() {
            total = total.saturating_sub(evicted.pixels.approx_bytes());
        }
    }
}

fn push_closed_pin(entry: &PinEntry) {
    let (snapshot, async_frame) = ClosedPinSnapshot::from_entry(entry);
    let snapshot_id = snapshot.snapshot_id;
    with_closed_pins(|stack| {
        while stack.len() >= CLOSED_PIN_CAP {
            stack.pop_front();
        }
        stack.push_back(snapshot);
        trim_closed_pins_budget(stack);
    });
    if let Some(frame) = async_frame {
        crate::host::spawn(async move {
            let scale = frame.scale;
            let compressed = crate::host::spawn_blocking(move || encode_fast_png(&frame)).await;
            if let Ok(Some(bytes)) = compressed {
                with_closed_pins(|stack| {
                    if let Some(item) = stack.iter_mut().find(|s| s.snapshot_id == snapshot_id) {
                        item.pixels = ClosedPinPixels::Png { bytes, scale };
                    }
                    trim_closed_pins_budget(stack);
                });
            }
        });
    }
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
#[cfg(test)]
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
#[cfg(test)]
#[allow(dead_code)]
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

/// 当前显示内容:单趟融合旋转与水平/垂直翻转（最多 1 次整帧分配，替代原先最多 6 次中间帧拷贝）;
/// R5:透明度由原生窗口/GPU 透明表面合成,不再通过 CPU 改写源图像素 Alpha,
/// 从而保证复制、保存与再标注始终读取完整不透明原图。
fn transformed_frame(entry: &PinEntry) -> Frame {
    let turns = quarter_turns(entry.rotation);
    let src_w = entry.width as usize;
    let src_h = entry.height as usize;
    if src_w == 0 || src_h == 0 || (turns == 0 && !entry.flip_h && !entry.flip_v) {
        return source_frame(entry);
    }
    let (dst_w, dst_h) = if turns % 2 == 1 {
        (src_h, src_w)
    } else {
        (src_w, src_h)
    };
    let mut out = vec![0u8; dst_w * dst_h * 4];
    let src = &entry.rgba;
    for y in 0..src_h {
        let row_base = y * src_w;
        for x in 0..src_w {
            let (mut dx, mut dy) = match turns {
                0 => (x, y),
                1 => (src_h - 1 - y, x),
                2 => (src_w - 1 - x, src_h - 1 - y),
                _ => (y, src_w - 1 - x),
            };
            if entry.flip_h {
                dx = dst_w - 1 - dx;
            }
            if entry.flip_v {
                dy = dst_h - 1 - dy;
            }
            let si = (row_base + x) * 4;
            let di = (dy * dst_w + dx) * 4;
            out[di..di + 4].copy_from_slice(&src[si..si + 4]);
        }
    }
    Frame {
        width: dst_w as u32,
        height: dst_h as u32,
        rgba: out,
        scale: entry.scale,
    }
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

/// 关闭单张贴图（R6：已编组贴图默认仅关闭当前焦点单张，避免误关整组；
/// 剩余成员不足 2 张时自动消散孤立组）。返回实际关闭的 label（用于销毁窗口）。
/// 关闭即从索引与磁盘删除，不会在下次恢复时重现。
pub(crate) fn native_close_pin(label: &str) -> Vec<String> {
    native_close_labels(&[label.to_string()])
}

/// 关闭指定贴图所在的整组贴图（R6：显式「关闭整组」菜单项调用）；
/// 若未编组则仅关闭当前贴图。返回实际关闭的全部 label。
#[allow(dead_code)]
pub(crate) fn native_close_pin_group(label: &str) -> Vec<String> {
    let targets = close_targets(label);
    let targets = if targets.is_empty() {
        vec![label.to_string()]
    } else {
        targets
    };
    native_close_labels(&targets)
}

fn native_close_labels(targets: &[String]) -> Vec<String> {
    let mut ids = Vec::new();
    let mut closed = Vec::new();
    for target in targets {
        let Some(slot) = slot_from_label(target) else {
            continue;
        };
        let removed = with_store(|slots| slots[slot].take());
        let Some(entry) = removed else {
            continue;
        };
        push_closed_pin(&entry);
        ids.push(entry.id);
        closed.push(target.clone());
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

    let frame = snapshot.pixels.into_frame()?;
    let size = sanitize_window_size(
        snapshot.window_width,
        snapshot.window_height,
        (snapshot.logical_width, snapshot.logical_height),
    );
    let position = clamp_pin_position(snapshot.position, size, areas);
    let pin = with_store(|slots| {
        let mut entry = PinEntry::new(
            next_token('p'),
            frame,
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

/// 编组全部贴图（至少两张），统一归入明确编号组 `g1`（与 G1..G4 体系一致，R6）。
pub(crate) fn native_group_all_pins() -> Result<usize, String> {
    let count = native_pin_count();
    if count < 2 {
        return Err(i18n::t("pin.error.group_need_two"));
    }
    with_store(|slots| {
        for entry in slots.iter_mut().flatten() {
            entry.group = Some("g1".to_string());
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
    use crate::capture::buffer::rotate_frame_cw;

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
        Frame { width: 2, height: 1, rgba: vec![tint, 0, 0, 255, tint, 0, 0, 255], scale: 1.0 }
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
        for pin in native_pins() {
            native_close_pin(pin.label());
        }
    }

    #[test]
    fn pin_slots_geometry_transforms_grouping_and_closed_stack_lifecycle() {
        let _guard = native_test_guard();
        for slot in 0..PIN_MAX {
            assert_eq!(slot_from_label(&slot_label(slot)), Some(slot));
        }
        assert_eq!(slot_from_label("pin-0"), None);
        assert_eq!(pick_slot(3, |slot| (3..PIN_MAX).contains(&slot)), Some(0));
        assert_eq!(pick_slot(0, |_| true), None);

        // 位置钳制、旋转中心保持与像素变换往返
        assert_eq!(
            pin_origin(Some((10.0, 10.0)), Some((100.0, 50.0, 1920.0, 1080.0)), 400.0, 300.0),
            (100.0, 50.0)
        );
        let ((rx, ry), (rw, rh)) = rotated_geometry((100.0, 100.0), (200.0, 100.0));
        assert_eq!((rw, rh), (100.0, 200.0));
        assert!(((rx + rw / 2.0) - 200.0).abs() < 1e-6 && ((ry + rh / 2.0) - 150.0).abs() < 1e-6);
        let src = Frame { width: 2, height: 2, rgba: vec![1,0,0,255, 2,0,0,255, 3,0,0,255, 4,0,0,255], scale: 1.0 };
        let cw = rotate_frame_cw(&src);
        assert_eq!(rotate_frame_cw(&rotate_frame_cw(&rotate_frame_cw(&cw))).rgba, src.rgba);
        assert_eq!(flip_frame_horizontal(&flip_frame_horizontal(&src)).rgba, src.rgba);

        // 槽位轮转与上限拒绝
        for index in 0..PIN_MAX {
            let pin = open_native(index as u8);
            assert!((pin.state.window_width - 2.0).abs() < 1e-6);
        }
        assert!(native_open_pin(tiny_frame(9), None, None, None).is_err());
        close_all_for_test();
        assert_eq!(native_pin_count(), 0);

        // 编组联动移动、缩放、旋转、镜像、不透明度、点击穿透清理、统一 g1、默认单张关闭与显式整组关闭（R6）
        let first = open_native(1);
        let second = open_native(2);
        let third = open_native(3);
        assert_eq!(native_group_all_pins().unwrap(), 3);
        for p in native_pins() {
            assert_eq!(p.state.group.as_deref(), Some("g1"));
            assert_eq!(p.state.group_number, Some(1));
            assert!(p.state.grouped);
            assert_eq!(p.state.group_size, 3);
        }
        assert_eq!(native_move_pin(first.label(), (first.position.0 + 30.0, first.position.1 + 20.0)).len(), 3);
        let partner = native_pin(second.label()).unwrap();
        assert!((partner.position.0 - (second.position.0 + 30.0)).abs() < 1e-6);
        let before_w = native_pin(first.label()).unwrap().state.window_width;
        assert_eq!(native_zoom_pin(first.label(), true, None).unwrap().len(), 3);
        assert!(native_pin(first.label()).unwrap().state.window_width > before_w);
        native_reset_zoom(first.label()).unwrap();
        assert!((native_pin(first.label()).unwrap().state.window_width - 2.0).abs() < 1e-6);
        assert_eq!(native_rotate_pin(first.label()).unwrap().state.rotation, 90);
        assert!(native_flip_pin(first.label(), true).unwrap().state.flip_h);
        assert!((native_set_opacity(first.label(), 0.05).unwrap().state.opacity - MIN_OPACITY).abs() < 1e-6);
        let _ = native_set_click_through(first.label(), true);
        let cleared = native_exit_click_through();
        assert!(!cleared.is_empty());
        assert!(native_pins().iter().all(|p| !p.state.click_through));

        // R6: native_close_pin 默认仅关闭当前单张贴图，其余 2 张保留且仍属 g1
        let closed_single = native_close_pin(first.label());
        assert_eq!(closed_single, vec![first.label().to_owned()]);
        assert_eq!(native_pin_count(), 2);
        assert_eq!(native_pin(second.label()).unwrap().state.group_number, Some(1));
        assert_eq!(native_pin(third.label()).unwrap().state.group_number, Some(1));

        // R6: native_close_pin_group 显式关闭整组
        let closed_group = native_close_pin_group(second.label());
        assert_eq!(closed_group.len(), 2);
        assert!(closed_group.contains(&second.label().to_owned()));
        assert!(closed_group.contains(&third.label().to_owned()));
        assert_eq!(native_pin_count(), 0);

        // 关闭历史栈 LIFO 恢复
        let a = open_native(10);
        native_close_pin(a.label());
        let restored = native_restore_last_closed_pin(&[(0.0, 0.0, 1920.0, 1080.0)]).expect("restore");
        assert_eq!(restored.state.window_width, 2.0);
        assert_eq!(native_pin_count(), 1);
        close_all_for_test();
    }
}
