use std::borrow::Cow;
use std::cmp::Ordering;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};

use cropmark_core::buffer::Frame;
use image::RgbImage;
use ort::execution_providers::CPUExecutionProvider;
use ort::session::builder::{GraphOptimizationLevel, SessionBuilder};
use paddle_ocr_rs::ocr_lite::OcrLite;
use paddle_ocr_rs::ocr_result::TextBlock;
use serde::{Deserialize, Serialize};

use super::hit::{aabb, all_indices, expand_for_selection, join_spans, Orientation, TextSpan};
use super::models::MODELS;
use super::{OcrDocument, OcrError};

/// 用户偏好的离线 OCR 后端策略（R5）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OcrBackendPreference {
    /// 默认自动优先平台本地离线加速（macOS Apple Vision / Windows DirectML），
    /// 不可用或发生异常时无缝回退随包 CPU ONNX。
    #[default]
    Auto,
    /// 强制仅使用随包 CPU ONNX 引擎。
    CpuOnnx,
}

/// 当前实际生效的离线 OCR 后端（用于设置页状态展示与诊断）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OcrActiveBackend {
    AppleVision,
    DirectMl,
    CpuOnnx,
}

impl OcrActiveBackend {
    /// 对应 `i18n` 词条键名（与 `catalog.json` 中 `settings.ocr.engine.*` 一致）。
    pub fn i18n_key(self) -> &'static str {
        match self {
            Self::AppleVision => "settings.ocr.engine.apple_vision",
            Self::DirectMl => "settings.ocr.engine.directml",
            Self::CpuOnnx => "settings.ocr.engine.cpu_onnx",
        }
    }
}

// 截图尺寸和每行文本长度经常变化，避免各会话常驻历史最大张量的分配。
fn ocr_session_cpu(builder: SessionBuilder) -> Result<SessionBuilder, ort::Error> {
    let threads = std::thread::available_parallelism().map_or(2, |n| n.get().min(4));
    builder
        .with_intra_threads(threads)?
        .with_inter_threads(1)?
        .with_intra_op_spinning(false)?
        .with_memory_pattern(false)?
        .with_optimization_level(GraphOptimizationLevel::Level3)?
        .with_execution_providers([CPUExecutionProvider::default()
            .with_arena_allocator(false)
            .build()])
}

/// Windows DirectML 执行提供程序配置：按 ONNX Runtime DirectML 规范禁用内存模式与并行执行，
/// 并开启 `error_on_failure` 以便在驱动/硬件不可用时立即识别失败并静默回退 CPU ONNX。
#[cfg(windows)]
fn ocr_session_directml(builder: SessionBuilder) -> Result<SessionBuilder, ort::Error> {
    let threads = std::thread::available_parallelism().map_or(2, |n| n.get().min(4));
    builder
        .with_intra_threads(threads)?
        .with_inter_threads(1)?
        .with_intra_op_spinning(false)?
        .with_parallel_execution(false)?
        .with_memory_pattern(false)?
        .with_optimization_level(GraphOptimizationLevel::Level3)?
        .with_execution_providers([
            ort::execution_providers::DirectMLExecutionProvider::default()
                .build()
                .error_on_failure(),
        ])
}

/// 检测参数沿用原实现:padding=50、max_side_len=960、box_score=0.5、
/// box_thresh=0.3、un_clip_ratio=1.6;`do_angle=true` 用内置角度网逐行做
/// 180° 纠正(R11),`most_angle=false` 保持逐行判定。
const PADDING: u32 = 50;
const MAX_SIDE_LEN: u32 = 960;
const BOX_SCORE_THRESH: f32 = 0.5;
const BOX_THRESH: f32 = 0.3;
const UN_CLIP_RATIO: f32 = 1.6;

/// R5 / ADR-4：长图与 4K 自动重叠分块滑窗参数。
pub(crate) const TILE_TRIGGER_LONG_SIDE: u32 = 1280;
pub(crate) const TILE_ASPECT_LONG_SIDE: u32 = 960;
pub(crate) const TILE_ASPECT_RATIO: f64 = 2.5;
pub(crate) const TILE_SIZE: u32 = 960;
pub(crate) const TILE_OVERLAP: u32 = 160;
const INTERIOR_CLIP_MARGIN: f64 = 8.0;

/// ADR-9:原图(含逐行角度纠正)结果可信时不重试;无 span 或平均 text_score
/// 低于该值时,再按 90° CW/CCW、180° 旋转整图重试。印刷体正常识别通常 >0.9;
/// 阈值需用真实样例校准(02 遗留 unknown),这里取 0.6 偏保守。
const RETRY_TEXT_SCORE: f32 = 0.6;

pub struct Engine {
    lite: OcrLite,
    backend: OcrActiveBackend,
}

/// R7/ADR-UX7:OCR 阶段事件载荷,序列化为裸阶段名。引擎单次调用没有
/// 内部粒度,只报告阶段、不虚构百分比;`Preparing`(引擎懒加载)由命令层
/// 在进入引擎前发出,其余三个阶段在 `recognize_reporting` 的边界发出。
/// 字符串与前端 `preview.note.ocr_stage.<stage>` 词条后缀一一对应。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OcrStage {
    Preparing,
    Recognizing,
    Retrying,
    PostProcessing,
}

/// 首次候选报告 `Recognizing`;此后按 ADR-9 顺序的整图旋转重试报告
/// `Retrying`。纯逻辑便于单测。
fn stage_for_attempt(attempt: usize) -> OcrStage {
    if attempt == 0 {
        OcrStage::Recognizing
    } else {
        OcrStage::Retrying
    }
}

/// 滑窗切片矩形（像素坐标）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TileRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl TileRect {
    pub fn right(self) -> u32 {
        self.x + self.width
    }

    pub fn bottom(self) -> u32 {
        self.y + self.height
    }
}

/// 单块推理产出的全图坐标观测，携带来源块信息用于跨块去重与边界拼接。
#[derive(Debug, Clone)]
pub(crate) struct TiledObservation {
    pub span: TextSpan,
    pub score: f32,
    pub tile_index: usize,
    pub tile: TileRect,
}

/// 判断是否应启用 ONNX 重叠分块滑窗：长边 > 1280px，或长宽比 >= 2.5 且长边 > 960px。
pub(crate) fn should_tile(width: u32, height: u32) -> bool {
    if width == 0 || height == 0 {
        return false;
    }
    let long = width.max(height);
    let short = width.min(height).max(1);
    long > TILE_TRIGGER_LONG_SIDE
        || (long > TILE_ASPECT_LONG_SIDE && (long as f64 / short as f64) >= TILE_ASPECT_RATIO)
}

/// 计算单轴重叠分块起止区间 `(start, len)`，保证覆盖全长且末块保持完整窗口宽度。
pub(crate) fn axis_tiles(length: u32, tile_size: u32, overlap: u32) -> Vec<(u32, u32)> {
    if length == 0 {
        return Vec::new();
    }
    if length <= tile_size || tile_size == 0 {
        return vec![(0, length)];
    }
    let stride = tile_size.saturating_sub(overlap).max(1);
    let mut out = Vec::new();
    let mut pos = 0u32;
    loop {
        if pos.saturating_add(tile_size) >= length {
            let start = length.saturating_sub(tile_size);
            if out.last().copied() != Some((start, tile_size)) {
                out.push((start, tile_size));
            }
            break;
        }
        out.push((pos, tile_size));
        pos = pos.saturating_add(stride);
    }
    out
}

/// 按行优先生成全图重叠滑窗网格。
pub(crate) fn compute_tiles(
    width: u32,
    height: u32,
    tile_size: u32,
    overlap: u32,
) -> Vec<TileRect> {
    let xs = axis_tiles(width, tile_size, overlap);
    let ys = axis_tiles(height, tile_size, overlap);
    let mut tiles = Vec::with_capacity(xs.len() * ys.len());
    for &(y, h) in &ys {
        for &(x, w) in &xs {
            tiles.push(TileRect {
                x,
                y,
                width: w,
                height: h,
            });
        }
    }
    tiles
}

#[derive(Debug, Clone)]
struct TileSpanEntry {
    span: TextSpan,
    score: f32,
    tile_index: usize,
    clipped_left: bool,
    clipped_right: bool,
    clipped_top: bool,
    clipped_bottom: bool,
    min_interior_margin: f64,
}

impl TileSpanEntry {
    fn from_obs(obs: TiledObservation, image_w: u32, image_h: u32) -> Self {
        let mut min_margin = f64::INFINITY;
        let mut clipped_left = false;
        let mut clipped_right = false;
        let mut clipped_top = false;
        let mut clipped_bottom = false;

        if obs.tile.x > 0 {
            let dist = obs.span.x - obs.tile.x as f64;
            min_margin = min_margin.min(dist);
            clipped_left = dist <= INTERIOR_CLIP_MARGIN;
        }
        if obs.tile.right() < image_w {
            let dist = obs.tile.right() as f64 - (obs.span.x + obs.span.width);
            min_margin = min_margin.min(dist);
            clipped_right = dist <= INTERIOR_CLIP_MARGIN;
        }
        if obs.tile.y > 0 {
            let dist = obs.span.y - obs.tile.y as f64;
            min_margin = min_margin.min(dist);
            clipped_top = dist <= INTERIOR_CLIP_MARGIN;
        }
        if obs.tile.bottom() < image_h {
            let dist = obs.tile.bottom() as f64 - (obs.span.y + obs.span.height);
            min_margin = min_margin.min(dist);
            clipped_bottom = dist <= INTERIOR_CLIP_MARGIN;
        }

        Self {
            span: obs.span,
            score: obs.score,
            tile_index: obs.tile_index,
            clipped_left,
            clipped_right,
            clipped_top,
            clipped_bottom,
            min_interior_margin: if min_margin.is_finite() {
                min_margin
            } else {
                f64::MAX
            },
        }
    }

    fn any_clipped(&self) -> bool {
        self.clipped_left || self.clipped_right || self.clipped_top || self.clipped_bottom
    }

    fn right(&self) -> f64 {
        self.span.x + self.span.width
    }

    fn bottom(&self) -> f64 {
        self.span.y + self.span.height
    }

    fn compact_len(&self) -> usize {
        self.span.text.chars().filter(|c| !c.is_whitespace()).count()
    }
}

fn compact_text(text: &str) -> String {
    text.chars().filter(|c| !c.is_whitespace()).collect()
}

fn overlap_metrics(a: &TextSpan, b: &TextSpan) -> (f64, f64, f64) {
    let x0 = a.x.max(b.x);
    let y0 = a.y.max(b.y);
    let x1 = (a.x + a.width).min(b.x + b.width);
    let y1 = (a.y + a.height).min(b.y + b.height);
    let h_overlap = (x1 - x0).max(0.0);
    let v_overlap = (y1 - y0).max(0.0);
    let inter = h_overlap * v_overlap;
    let union = (a.area() + b.area() - inter).max(1.0);
    (h_overlap, v_overlap, inter / union)
}

fn same_visual_band(a: &TextSpan, b: &TextSpan) -> bool {
    let (_, ay) = a.center();
    let (_, by) = b.center();
    let min_h = a.height.min(b.height).max(1.0);
    if (ay - by).abs() <= min_h * 0.55 {
        return true;
    }
    let (_, v_overlap, _) = overlap_metrics(a, b);
    v_overlap > 0.0 && (v_overlap / min_h) >= 0.45
}

fn is_complementary_horizontal_seam(a: &TileSpanEntry, b: &TileSpanEntry) -> bool {
    let (left, right) = if a.span.x <= b.span.x {
        (a, b)
    } else {
        (b, a)
    };
    (left.clipped_right || right.clipped_left)
        && left.right() > right.span.x
        && right.span.x > left.span.x + INTERIOR_CLIP_MARGIN
        && right.right() > left.right() + INTERIOR_CLIP_MARGIN
        && stitch_overlapping_text(&left.span.text, &right.span.text).is_some()
}

fn is_cross_tile_duplicate(kept: &TileSpanEntry, candidate: &TileSpanEntry) -> bool {
    if kept.tile_index == candidate.tile_index {
        return false;
    }
    if !same_visual_band(&kept.span, &candidate.span) {
        return false;
    }
    if is_complementary_horizontal_seam(kept, candidate) {
        return false;
    }
    let (h_overlap, v_overlap, iou) = overlap_metrics(&kept.span, &candidate.span);
    if iou >= 0.35 {
        return true;
    }
    let min_w = kept.span.width.min(candidate.span.width).max(1.0);
    let min_h = kept.span.height.min(candidate.span.height).max(1.0);
    let h_ratio = h_overlap / min_w;
    let v_ratio = v_overlap / min_h;
    if h_ratio >= 0.45 && (v_ratio >= 0.35 || (kept.span.center().1 - candidate.span.center().1).abs() <= min_h * 0.55) {
        return true;
    }
    if h_overlap > 0.0 {
        let a_norm = compact_text(&kept.span.text);
        let b_norm = compact_text(&candidate.span.text);
        if !a_norm.is_empty()
            && !b_norm.is_empty()
            && (a_norm.contains(&b_norm) || b_norm.contains(&a_norm))
        {
            return true;
        }
    }
    false
}

/// 在水平相邻块切缝处拼接同一行文本：优先寻找最长精确后缀-前缀重叠，
/// 若边界存在被切片裁断的 1–2 个畸变字符，则允许在裁边处跳过至多 2 字符再对齐拼接。
pub(crate) fn stitch_overlapping_text(left: &str, right: &str) -> Option<String> {
    let left_trimmed = left.trim_end();
    let right_trimmed = right.trim_start();
    if left_trimmed.is_empty() || right_trimmed.is_empty() {
        return None;
    }
    if left_trimmed.ends_with(right_trimmed) {
        return Some(left_trimmed.to_string());
    }
    if right_trimmed.starts_with(left_trimmed) {
        return Some(right_trimmed.to_string());
    }

    let left_chars: Vec<char> = left_trimmed.chars().collect();
    let right_chars: Vec<char> = right_trimmed.chars().collect();

    // 阶段 1：零裁切精确后缀-前缀重叠（最长优先）。
    let max_exact = left_chars.len().min(right_chars.len());
    for overlap in (1..=max_exact).rev() {
        let slice = &left_chars[left_chars.len() - overlap..];
        if slice == &right_chars[..overlap] {
            let has_non_ascii = slice.iter().any(|c| !c.is_ascii());
            if overlap >= 2 || (has_non_ascii && overlap >= 1) {
                let mut merged: String = left_chars[..left_chars.len() - overlap].iter().collect();
                merged.extend(right_chars.iter());
                return Some(merged);
            }
        }
    }

    // 阶段 2：边界最多裁掉 1–2 个被切缝截断的异常字符，要求重叠段 >= 2 字符。
    for trim_total in 1..=4usize {
        for trim_left in 0..=trim_total.min(2) {
            let trim_right = trim_total - trim_left;
            if trim_right > 2 {
                continue;
            }
            if left_chars.len() <= trim_left + 1 || right_chars.len() <= trim_right + 1 {
                continue;
            }
            let l_end = left_chars.len() - trim_left;
            let r_start = trim_right;
            let max_ov = l_end.min(right_chars.len() - r_start);
            for overlap in (2..=max_ov).rev() {
                if left_chars[l_end - overlap..l_end] == right_chars[r_start..r_start + overlap] {
                    let mut merged: String = left_chars[..l_end - overlap].iter().collect();
                    merged.extend(right_chars[r_start..].iter());
                    return Some(merged);
                }
            }
        }
    }

    None
}

fn entry_reading_order(a: &TileSpanEntry, b: &TileSpanEntry) -> Ordering {
    let (_, ay) = a.span.center();
    let (_, by) = b.span.center();
    let same = (ay - by).abs() <= a.span.height.min(b.span.height) * 0.5;
    if same {
        a.span
            .x
            .partial_cmp(&b.span.x)
            .unwrap_or(Ordering::Equal)
    } else {
        ay.partial_cmp(&by).unwrap_or(Ordering::Equal)
    }
}

/// 对多块滑窗识别结果执行跨块去重、水平切缝行拼接与阅读序整理。
pub(crate) fn merge_tiled_spans(
    observations: Vec<TiledObservation>,
    image_w: u32,
    image_h: u32,
) -> Vec<(TextSpan, f32)> {
    let mut entries: Vec<TileSpanEntry> = observations
        .into_iter()
        .filter(|obs| !obs.span.text.trim().is_empty())
        .map(|obs| TileSpanEntry::from_obs(obs, image_w, image_h))
        .collect();
    if entries.is_empty() {
        return Vec::new();
    }

    // 优先保留未贴近内部切边、文本更完整、置信度更高的观测。
    entries.sort_by(|a, b| {
        a.any_clipped()
            .cmp(&b.any_clipped())
            .then_with(|| b.compact_len().cmp(&a.compact_len()))
            .then_with(|| b.score.partial_cmp(&a.score).unwrap_or(Ordering::Equal))
            .then_with(|| {
                b.min_interior_margin
                    .partial_cmp(&a.min_interior_margin)
                    .unwrap_or(Ordering::Equal)
            })
    });

    // 阶段 1：跨块重复框去重（纵向重叠区与包含关系）。
    let mut deduped: Vec<TileSpanEntry> = Vec::with_capacity(entries.len());
    for entry in entries {
        if deduped
            .iter()
            .any(|existing| is_cross_tile_duplicate(existing, &entry))
        {
            continue;
        }
        deduped.push(entry);
    }

    // 阶段 2：同一行跨越水平分块切缝的长文本拼接。
    deduped.sort_by(entry_reading_order);
    let mut merged: Vec<TileSpanEntry> = Vec::with_capacity(deduped.len());
    for entry in deduped {
        let mut stitched = false;
        for prev in merged.iter_mut().rev() {
            if prev.tile_index == entry.tile_index {
                continue;
            }
            if !same_visual_band(&prev.span, &entry.span) {
                continue;
            }
            let partial_horizontal_overlap = prev.span.x < entry.span.x
                && prev.right() > entry.span.x
                && entry.right() > prev.right();
            if partial_horizontal_overlap && (prev.clipped_right || entry.clipped_left) {
                if let Some(combined_text) =
                    stitch_overlapping_text(&prev.span.text, &entry.span.text)
                {
                    let top = prev.span.y.min(entry.span.y);
                    let bottom = prev.bottom().max(entry.bottom());
                    let right = prev.right().max(entry.right());
                    prev.span.text = combined_text;
                    prev.span.y = top;
                    prev.span.width = (right - prev.span.x).max(1.0);
                    prev.span.height = (bottom - top).max(1.0);
                    prev.score = (prev.score + entry.score) * 0.5;
                    prev.tile_index = entry.tile_index;
                    prev.clipped_right = entry.clipped_right;
                    stitched = true;
                    break;
                }
            }
        }
        if !stitched {
            merged.push(entry);
        }
    }

    merged.sort_by(entry_reading_order);
    merged
        .into_iter()
        .map(|entry| (entry.span, entry.score))
        .collect()
}

/// 一次旋转候选的识别结果与可信度,用于低置信重试择优(R11)。
#[derive(Debug)]
struct Candidate {
    spans: Vec<TextSpan>,
    quality: Quality,
}

/// 评估口径:span 数优先,平均 text_score 次之;同等取先者。
#[derive(Debug, Clone, Copy, PartialEq)]
struct Quality {
    spans: usize,
    average: f32,
}

impl Quality {
    fn better_than(self, other: Self) -> bool {
        if self.spans != other.spans {
            return self.spans > other.spans;
        }
        self.average > other.average + 1e-6
    }
}

impl Candidate {
    fn from_scored_spans(
        scored: Vec<(TextSpan, f32)>,
        orientation: Orientation,
        frame_width: f64,
        frame_height: f64,
    ) -> Self {
        let mut spans = Vec::with_capacity(scored.len());
        let mut score_sum = 0.0_f64;
        for (span, score) in scored {
            score_sum += score as f64;
            spans.push(span.mapped_from(orientation, frame_width, frame_height));
        }
        let average = if spans.is_empty() {
            0.0
        } else {
            (score_sum / spans.len() as f64) as f32
        };
        Self {
            quality: Quality {
                spans: spans.len(),
                average,
            },
            spans,
        }
    }

    fn from_result(
        result: &paddle_ocr_rs::ocr_result::OcrResult,
        orientation: Orientation,
        frame_width: f64,
        frame_height: f64,
    ) -> Self {
        let scored = result
            .text_blocks
            .iter()
            .filter_map(span_from_block)
            .collect();
        Self::from_scored_spans(scored, orientation, frame_width, frame_height)
    }

    fn needs_retry(&self) -> bool {
        self.quality.spans == 0 || self.quality.average < RETRY_TEXT_SCORE
    }

    fn better_than(&self, other: &Self) -> bool {
        self.quality.better_than(other.quality)
    }
}

/// ADR-9 候选选择:原图(含逐行角度纠正)可信(有 span 且平均分达阈值)时直接
/// 返回;低置信时按 90° CW、90° CCW、180° 依次重试,与原图候选一起取评估最优
/// (同等取先者)。返回选中候选与实际识别次数,纯逻辑便于单测。
fn select_candidate(
    mut recognize: impl FnMut(Orientation) -> Result<Candidate, OcrError>,
) -> Result<(Candidate, usize), OcrError> {
    let mut orientations = Orientation::RETRY_ORDER.into_iter();
    let mut best = recognize(
        orientations
            .next()
            .expect("retry order starts with identity"),
    )?;
    let mut attempts = 1;
    if !best.needs_retry() {
        return Ok((best, attempts));
    }
    for orientation in orientations {
        let candidate = recognize(orientation)?;
        attempts += 1;
        if candidate.better_than(&best) {
            best = candidate;
        }
    }
    Ok((best, attempts))
}

fn init_lite_with_session(
    dir: &Path,
    builder_fn: fn(SessionBuilder) -> Result<SessionBuilder, ort::Error>,
) -> Result<OcrLite, OcrError> {
    let mut lite = OcrLite::new();
    // 直接从磁盘加载，避免同时保留三个 ONNX 文件的副本。
    let [det, rec, cls] = MODELS.map(|name| dir.join(name));
    match (det.to_str(), cls.to_str(), rec.to_str()) {
        (Some(det), Some(cls), Some(rec)) => lite.init_models_custom(det, cls, rec, builder_fn),
        _ => {
            // 非 UTF-8 路径不能传给 OcrLite 的文件接口。
            let read = |path| std::fs::read(path).map_err(|_| OcrError::MissingModels);
            lite.init_models_from_memory_custom(&read(det)?, &read(cls)?, &read(rec)?, builder_fn)
        }
    }
    .map_err(|_| OcrError::Failed)?;
    Ok(lite)
}

impl Engine {
    #[cfg(test)]
    pub(super) fn dummy_for_test() -> Self {
        Self {
            lite: OcrLite::new(),
            backend: OcrActiveBackend::CpuOnnx,
        }
    }

    pub fn active_backend(&self) -> OcrActiveBackend {
        self.backend
    }

    #[allow(dead_code)]
    pub fn load(dir: &Path) -> Result<Self, OcrError> {
        Self::load_with_preference(dir, OcrBackendPreference::Auto)
    }

    pub fn load_with_preference(
        dir: &Path,
        preference: OcrBackendPreference,
    ) -> Result<Self, OcrError> {
        if !models_present(dir) {
            return Err(OcrError::MissingModels);
        }

        #[cfg(windows)]
        if preference == OcrBackendPreference::Auto {
            let dml = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                init_lite_with_session(dir, ocr_session_directml)
            }));
            match dml {
                Ok(Ok(lite)) => {
                    log::info!("ocr engine loaded with DirectML execution provider");
                    return Ok(Self {
                        lite,
                        backend: OcrActiveBackend::DirectMl,
                    });
                }
                Ok(Err(_)) | Err(_) => {
                    log::warn!("directml ocr init failed, falling back to cpu onnx");
                }
            }
        }

        #[cfg(not(windows))]
        let _ = preference;

        let lite = init_lite_with_session(dir, ocr_session_cpu)?;
        Ok(Self {
            lite,
            backend: OcrActiveBackend::CpuOnnx,
        })
    }

    /// R7:带阶段回调的识别(R24:`orientation_enabled` 为 false 时仅按正置
    /// 识别:不做逐行 180° 纠正,也不做整图旋转候选重试)。`on_stage` 在
    /// 阶段边界同步调用:`Recognizing`(首个候选)→ 可选的 `Retrying`
    /// (整图旋转重试)→ `PostProcessing`(展开选择区并拼接全文)。
    #[allow(dead_code)]
    pub fn recognize_reporting(
        &mut self,
        frame: &Frame,
        orientation_enabled: bool,
        on_stage: &mut dyn FnMut(OcrStage),
    ) -> Result<OcrDocument, OcrError> {
        self.recognize_reporting_cancellable(frame, orientation_enabled, on_stage, None)
    }

    /// 带阶段回调与取消标志检查的识别：在转换、每次候选/分块推理与后处理边界检查
    /// `cancel`，命中即提前返回 `OcrError::Cancelled`。
    pub fn recognize_reporting_cancellable(
        &mut self,
        frame: &Frame,
        orientation_enabled: bool,
        on_stage: &mut dyn FnMut(OcrStage),
        cancel: Option<&AtomicBool>,
    ) -> Result<OcrDocument, OcrError> {
        let is_cancelled = || cancel.is_some_and(|flag| flag.load(AtomicOrdering::Acquire));
        if is_cancelled() {
            return Err(OcrError::Cancelled);
        }
        let rgb = frame_to_rgb(frame)?;
        let frame_width = rgb.width() as f64;
        let frame_height = rgb.height() as f64;

        // R11:先按原图(逐行 180° 纠正)识别;仅当无 span 或平均分过低时,
        // 再按 ADR-9 顺序旋转整图重试,候选坐标逆变换回原图后择优。
        // R24:方向纠正关闭时只识别正置一次。
        let mut attempt = 0usize;
        let (best, _) = recognize_with_policy(orientation_enabled, |orientation| {
            if is_cancelled() {
                return Err(OcrError::Cancelled);
            }
            on_stage(stage_for_attempt(attempt));
            attempt += 1;
            self.recognize_candidate(
                &rgb,
                orientation,
                orientation_enabled,
                frame_width,
                frame_height,
                cancel,
            )
        })?;
        if is_cancelled() {
            return Err(OcrError::Cancelled);
        }
        on_stage(OcrStage::PostProcessing);
        let spans = expand_for_selection(&best.spans);
        if is_cancelled() {
            return Err(OcrError::Cancelled);
        }
        if spans.is_empty() {
            return Err(OcrError::NoText);
        }
        let full_text = join_spans(&spans, &all_indices(&spans));
        if full_text.trim().is_empty() {
            return Err(OcrError::NoText);
        }
        Ok(OcrDocument { spans, full_text })
    }

    /// 单次候选识别:`angle_correction` 控制逐行角度纠正(方向开关关闭时为
    /// false),旋转候选的文本块坐标逆变换回源帧。大尺寸/长图自动进入重叠分块滑窗。
    fn recognize_candidate(
        &mut self,
        rgb: &RgbImage,
        orientation: Orientation,
        angle_correction: bool,
        frame_width: f64,
        frame_height: f64,
        cancel: Option<&AtomicBool>,
    ) -> Result<Candidate, OcrError> {
        let rotated = rotate_rgb(rgb, orientation);
        if should_tile(rotated.width(), rotated.height()) {
            // 4K/长图的非正置旋转重试先做一次单块缩略探针：若整图缩略后完全检不出文字，
            // 则跳过该方向的数十块滑窗推理，避免非文本大图（及后台历史索引）卡顿数十秒。
            if orientation != Orientation::Identity {
                let probe = self
                    .lite
                    .detect(
                        &rotated,
                        PADDING,
                        MAX_SIDE_LEN,
                        BOX_SCORE_THRESH,
                        BOX_THRESH,
                        UN_CLIP_RATIO,
                        angle_correction,
                        false,
                    )
                    .map_err(|_| OcrError::Failed)?;
                let has_text = probe
                    .text_blocks
                    .iter()
                    .any(|block| !block.text.trim().is_empty());
                if !has_text {
                    return Ok(Candidate::from_scored_spans(
                        Vec::new(),
                        orientation,
                        frame_width,
                        frame_height,
                    ));
                }
            }
            return self.recognize_tiled(
                &rotated,
                orientation,
                angle_correction,
                frame_width,
                frame_height,
                cancel,
            );
        }
        let result = self
            .lite
            .detect(
                &rotated,
                PADDING,
                MAX_SIDE_LEN,
                BOX_SCORE_THRESH,
                BOX_THRESH,
                UN_CLIP_RATIO,
                angle_correction,
                false,
            )
            .map_err(|_| OcrError::Failed)?;
        Ok(Candidate::from_result(
            &result,
            orientation,
            frame_width,
            frame_height,
        ))
    }

    /// 长图/4K 重叠分块滑窗推理：逐块推理后将坐标偏移还原到旋转图，再执行跨块去重合并。
    fn recognize_tiled(
        &mut self,
        rotated: &RgbImage,
        orientation: Orientation,
        angle_correction: bool,
        frame_width: f64,
        frame_height: f64,
        cancel: Option<&AtomicBool>,
    ) -> Result<Candidate, OcrError> {
        let is_cancelled = || cancel.is_some_and(|flag| flag.load(AtomicOrdering::Acquire));
        let tiles = compute_tiles(rotated.width(), rotated.height(), TILE_SIZE, TILE_OVERLAP);
        let mut observations = Vec::new();
        for (tile_index, tile) in tiles.into_iter().enumerate() {
            if is_cancelled() {
                return Err(OcrError::Cancelled);
            }
            let cropped =
                image::imageops::crop_imm(rotated, tile.x, tile.y, tile.width, tile.height)
                    .to_image();
            let result = self
                .lite
                .detect(
                    &cropped,
                    PADDING,
                    MAX_SIDE_LEN,
                    BOX_SCORE_THRESH,
                    BOX_THRESH,
                    UN_CLIP_RATIO,
                    angle_correction,
                    false,
                )
                .map_err(|_| OcrError::Failed)?;
            for block in &result.text_blocks {
                let Some((mut span, score)) = span_from_block(block) else {
                    continue;
                };
                span.x += tile.x as f64;
                span.y += tile.y as f64;
                observations.push(TiledObservation {
                    span,
                    score,
                    tile_index,
                    tile,
                });
            }
        }
        let merged = merge_tiled_spans(observations, rotated.width(), rotated.height());
        Ok(Candidate::from_scored_spans(
            merged,
            orientation,
            frame_width,
            frame_height,
        ))
    }
}

/// R24:方向纠正策略。开启时沿用候选选择(原图可信即返回,低置信按 ADR-9
/// 顺序整图旋转重试);关闭时只识别正置一次,不重试。
fn recognize_with_policy(
    orientation_enabled: bool,
    mut recognize: impl FnMut(Orientation) -> Result<Candidate, OcrError>,
) -> Result<(Candidate, usize), OcrError> {
    if orientation_enabled {
        select_candidate(recognize)
    } else {
        recognize(Orientation::Identity).map(|candidate| (candidate, 1))
    }
}

/// 与 `Orientation` 的坐标逆变换一一对应的整图旋转(像素映射由 imageops 保证)。
fn rotate_rgb<'a>(rgb: &'a RgbImage, orientation: Orientation) -> Cow<'a, RgbImage> {
    match orientation {
        Orientation::Identity => Cow::Borrowed(rgb),
        Orientation::Rotate90 => Cow::Owned(image::imageops::rotate90(rgb)),
        Orientation::Rotate270 => Cow::Owned(image::imageops::rotate270(rgb)),
        Orientation::Rotate180 => Cow::Owned(image::imageops::rotate180(rgb)),
    }
}

/// 从可执行文件向上查找仓库内的模型目录。
/// 发布产物不能嵌入 `CARGO_MANIFEST_DIR`，否则会带上构建机绝对路径。
pub fn crate_model_dir() -> PathBuf {
    let Ok(mut dir) = std::env::current_exe() else {
        return PathBuf::new();
    };
    dir.pop();
    for _ in 0..8 {
        let nested = dir.join("src-tauri").join("models");
        if models_present(&nested) {
            return nested;
        }
        let adjacent = dir.join("models");
        if models_present(&adjacent) {
            return adjacent;
        }
        if !dir.pop() {
            break;
        }
    }
    PathBuf::new()
}

pub fn models_present(dir: &Path) -> bool {
    MODELS.iter().all(|name| dir.join(name).is_file())
}

/// 在资源目录、可执行文件目录与编译期源码目录中查找随包模型。
/// 宿主负责查询平台目录(迁移期是 Tauri `path()`,native 入口自行传入)。
pub fn resolve_model_dir(resource_dir: Option<&Path>, executable_dir: Option<&Path>) -> PathBuf {
    let mut candidates = Vec::new();
    if let Some(dir) = resource_dir {
        candidates.push(dir.join("models"));
        candidates.push(dir.to_path_buf());
    }
    if let Some(dir) = executable_dir {
        candidates.push(dir.join("models"));
    }
    candidates.push(crate_model_dir());
    for dir in candidates {
        if models_present(&dir) {
            return dir;
        }
    }
    crate_model_dir()
}

fn frame_to_rgb(frame: &Frame) -> Result<RgbImage, OcrError> {
    if frame.width == 0 || frame.height == 0 || frame.rgba.is_empty() {
        return Err(OcrError::Failed);
    }
    let mut rgb = Vec::with_capacity(frame.width as usize * frame.height as usize * 3);
    for px in frame.rgba.chunks_exact(4) {
        rgb.extend_from_slice(&px[..3]);
    }
    RgbImage::from_raw(frame.width, frame.height, rgb).ok_or(OcrError::Failed)
}

/// 文本块转 AABB span,并带上识别置信度用于旋转候选评估(R11)。
fn span_from_block(block: &TextBlock) -> Option<(TextSpan, f32)> {
    let text = block.text.trim();
    if text.is_empty() {
        return None;
    }
    let points: Vec<(f64, f64)> = block
        .box_points
        .iter()
        .map(|point| (point.x as f64, point.y as f64))
        .collect();
    let (x, y, width, height) = aabb(&points)?;
    Some((
        TextSpan {
            text: text.to_string(),
            x,
            y,
            width,
            height,
        },
        block.text_score,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use cropmark_core::buffer::{accept_buffer, RawBuffer};

    #[test]
    fn ocr_models_manifest_stage_payloads_and_quality_ordering() {
        assert_eq!(MODELS.len(), 3);
        let empty = tempfile::tempdir().expect("temp dir");
        assert!(!models_present(empty.path()));
        assert!(matches!(
            Engine::load(empty.path()),
            Err(OcrError::MissingModels)
        ));

        assert_eq!(
            serde_json::to_string(&OcrStage::Preparing).unwrap(),
            "\"preparing\""
        );
        assert_eq!(
            serde_json::to_string(&OcrStage::Recognizing).unwrap(),
            "\"recognizing\""
        );
        assert_eq!(
            serde_json::to_string(&OcrStage::Retrying).unwrap(),
            "\"retrying\""
        );
        assert_eq!(
            serde_json::to_string(&OcrStage::PostProcessing).unwrap(),
            "\"post_processing\""
        );

        assert_eq!(stage_for_attempt(0), OcrStage::Recognizing);
        assert_eq!(stage_for_attempt(1), OcrStage::Retrying);

        let high = Quality {
            spans: 2,
            average: 0.7,
        };
        let low = Quality {
            spans: 1,
            average: 0.99,
        };
        assert!(high.better_than(low));
        assert!(Quality {
            spans: 2,
            average: 0.9
        }
        .better_than(high));
    }

    #[test]
    fn should_tile_and_compute_tiles_cover_4k_and_long_screenshots() {
        assert!(!should_tile(800, 600));
        assert!(!should_tile(1280, 720));
        assert!(should_tile(1281, 720));
        assert!(should_tile(3840, 2160));
        assert!(should_tile(800, 5000));
        assert!(should_tile(1200, 400)); // ratio 3.0 >= 2.5 and long > 960
        assert!(should_tile(400, 1100)); // ratio 2.75 >= 2.5 and long > 960
        assert!(!should_tile(900, 300)); // long <= 960

        // 4K grid: 3840 x 2160
        let tiles_4k = compute_tiles(3840, 2160, TILE_SIZE, TILE_OVERLAP);
        assert_eq!(tiles_4k.len(), 15); // 5 cols x 3 rows
        assert!(tiles_4k
            .iter()
            .all(|t| t.width <= TILE_SIZE && t.height <= TILE_SIZE));
        assert_eq!(tiles_4k.first().unwrap().x, 0);
        assert_eq!(tiles_4k.first().unwrap().y, 0);
        assert_eq!(tiles_4k.last().unwrap().right(), 3840);
        assert_eq!(tiles_4k.last().unwrap().bottom(), 2160);

        // Long vertical screenshot: 800 x 5000
        let tiles_long = compute_tiles(800, 5000, TILE_SIZE, TILE_OVERLAP);
        assert!(tiles_long.len() >= 6);
        assert!(tiles_long.iter().all(|t| t.x == 0 && t.width == 800));
        for pair in tiles_long.windows(2) {
            let overlap = pair[0].bottom().saturating_sub(pair[1].y);
            assert!(
                overlap >= TILE_OVERLAP,
                "expected vertical overlap >= {TILE_OVERLAP}, got {overlap}"
            );
        }
        assert_eq!(tiles_long.last().unwrap().bottom(), 5000);
    }

    #[test]
    fn merge_tiled_spans_deduplicates_overlap_and_prefers_unclipped_observations() {
        let tile0 = TileRect {
            x: 0,
            y: 0,
            width: 800,
            height: 960,
        };
        let tile1 = TileRect {
            x: 0,
            y: 800,
            width: 800,
            height: 960,
        };
        let observations = vec![
            // Line purely in tile 0
            TiledObservation {
                span: TextSpan {
                    text: "第一段标题".into(),
                    x: 40.0,
                    y: 120.0,
                    width: 200.0,
                    height: 28.0,
                },
                score: 0.95,
                tile_index: 0,
                tile: tile0,
            },
            // Line in vertical overlap band (seen in both tile0 and tile1 with slight jitter)
            TiledObservation {
                span: TextSpan {
                    text: "重叠区正文内容".into(),
                    x: 40.0,
                    y: 860.0,
                    width: 260.0,
                    height: 26.0,
                },
                score: 0.91,
                tile_index: 0,
                tile: tile0,
            },
            TiledObservation {
                span: TextSpan {
                    text: "重叠区正文内容".into(),
                    x: 42.0,
                    y: 862.0,
                    width: 258.0,
                    height: 26.0,
                },
                score: 0.97,
                tile_index: 1,
                tile: tile1,
            },
            // Clipped fragment at bottom edge of tile0 vs complete line in tile1
            TiledObservation {
                span: TextSpan {
                    text: "切边".into(),
                    x: 40.0,
                    y: 952.0,
                    width: 90.0,
                    height: 8.0,
                },
                score: 0.99,
                tile_index: 0,
                tile: tile0,
            },
            TiledObservation {
                span: TextSpan {
                    text: "切边完整行文本".into(),
                    x: 40.0,
                    y: 950.0,
                    width: 240.0,
                    height: 26.0,
                },
                score: 0.92,
                tile_index: 1,
                tile: tile1,
            },
            // Line purely in tile 1
            TiledObservation {
                span: TextSpan {
                    text: "底部结论".into(),
                    x: 40.0,
                    y: 1500.0,
                    width: 160.0,
                    height: 26.0,
                },
                score: 0.94,
                tile_index: 1,
                tile: tile1,
            },
        ];

        let merged = merge_tiled_spans(observations, 800, 1760);
        let texts: Vec<&str> = merged.iter().map(|(s, _)| s.text.as_str()).collect();
        assert_eq!(
            texts,
            vec!["第一段标题", "重叠区正文内容", "切边完整行文本", "底部结论"]
        );
        // The overlap line should pick the higher-confidence unclipped observation.
        assert!((merged[1].1 - 0.97).abs() < 1e-6);
    }

    #[test]
    fn merge_tiled_spans_stitches_wide_line_across_horizontal_seam() {
        assert_eq!(
            stitch_overlapping_text("The quick brown fox jumps", "fox jumps over the lazy dog")
                .as_deref(),
            Some("The quick brown fox jumps over the lazy dog")
        );
        assert_eq!(
            stitch_overlapping_text("截图工具支持中文识x", "y文识别功能与加速").as_deref(),
            Some("截图工具支持中文识别功能与加速")
        );

        let tile0 = TileRect {
            x: 0,
            y: 0,
            width: 960,
            height: 600,
        };
        let tile1 = TileRect {
            x: 800,
            y: 0,
            width: 960,
            height: 600,
        };
        let observations = vec![
            TiledObservation {
                span: TextSpan {
                    text: "Cropmark offline OCR supports".into(),
                    x: 100.0,
                    y: 200.0,
                    width: 858.0, // touches tile0 right cut at 960
                    height: 28.0,
                },
                score: 0.93,
                tile_index: 0,
                tile: tile0,
            },
            TiledObservation {
                span: TextSpan {
                    text: "OCR supports 4K tiled inference".into(),
                    x: 802.0, // touches tile1 left cut at 800
                    y: 201.0,
                    width: 680.0,
                    height: 28.0,
                },
                score: 0.95,
                tile_index: 1,
                tile: tile1,
            },
        ];

        let merged = merge_tiled_spans(observations, 1760, 600);
        assert_eq!(merged.len(), 1);
        assert_eq!(
            merged[0].0.text,
            "Cropmark offline OCR supports 4K tiled inference"
        );
        assert!((merged[0].0.x - 100.0).abs() < 1e-6);
        assert!(((merged[0].0.x + merged[0].0.width) - 1482.0).abs() < 1e-6);

        // Short overhanging tail: tile0 [100..958] + tile1 [802..1050] (h_ratio = 156/248 > 0.45)
        let short_tail = merge_tiled_spans(
            vec![
                TiledObservation {
                    span: TextSpan {
                        text: "Long heading across horizontal tile seam".into(),
                        x: 100.0,
                        y: 120.0,
                        width: 858.0,
                        height: 28.0,
                    },
                    score: 0.96,
                    tile_index: 0,
                    tile: tile0,
                },
                TiledObservation {
                    span: TextSpan {
                        text: "tile seam tail".into(),
                        x: 802.0,
                        y: 121.0,
                        width: 248.0,
                        height: 28.0,
                    },
                    score: 0.94,
                    tile_index: 1,
                    tile: tile1,
                },
            ],
            1760,
            600,
        );
        assert_eq!(short_tail.len(), 1);
        assert_eq!(
            short_tail[0].0.text,
            "Long heading across horizontal tile seam tail"
        );
        assert!((short_tail[0].0.x - 100.0).abs() < 1e-6);
        assert!(((short_tail[0].0.x + short_tail[0].0.width) - 1050.0).abs() < 1e-6);

        // Short overhanging head: tile0 [700..958] + tile1 [802..1500] (h_ratio = 156/258 > 0.45)
        let short_head = merge_tiled_spans(
            vec![
                TiledObservation {
                    span: TextSpan {
                        text: "Lead prefix seam".into(),
                        x: 700.0,
                        y: 300.0,
                        width: 258.0,
                        height: 28.0,
                    },
                    score: 0.93,
                    tile_index: 0,
                    tile: tile0,
                },
                TiledObservation {
                    span: TextSpan {
                        text: "prefix seam followed by much longer content".into(),
                        x: 802.0,
                        y: 300.0,
                        width: 698.0,
                        height: 28.0,
                    },
                    score: 0.97,
                    tile_index: 1,
                    tile: tile1,
                },
            ],
            1760,
            600,
        );
        assert_eq!(short_head.len(), 1);
        assert_eq!(
            short_head[0].0.text,
            "Lead prefix seam followed by much longer content"
        );
        assert!((short_head[0].0.x - 700.0).abs() < 1e-6);
        assert!(((short_head[0].0.x + short_head[0].0.width) - 1500.0).abs() < 1e-6);
    }

    #[test]
    fn ocr_bundled_models_read_chinese_fixture_offline() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../models");
        let mut engine = Engine::load_with_preference(&dir, OcrBackendPreference::CpuOnnx)
            .expect("bundled OCR models");
        assert_eq!(engine.active_backend(), OcrActiveBackend::CpuOnnx);
        let image = image::load_from_memory(include_bytes!("fixtures/chinese.png"))
            .unwrap()
            .into_rgba8();
        let frame = accept_buffer(RawBuffer::ready(
            image.width(),
            image.height(),
            image.into_raw(),
        ))
        .unwrap();
        let mut stages = Vec::new();
        let doc = engine
            .recognize_reporting(&frame, true, &mut |stage| stages.push(stage))
            .unwrap();
        assert_eq!(stages.first(), Some(&OcrStage::Recognizing));
        assert_eq!(stages.last(), Some(&OcrStage::PostProcessing));
        let text: String = doc.full_text.split_whitespace().collect();
        for line in [
            "截图工具支持中文识别",
            "繁體中文螢幕截圖與設定",
            "离线OCR2026版本更新",
            "复制到剪贴板，保存为图片。",
        ] {
            assert!(text.contains(line), "missing {line:?} in {:?}", doc.full_text);
        }
    }

    #[test]
    fn ocr_tiled_long_image_maps_coordinates_and_dedups_overlap_seam() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../models");
        let mut engine = Engine::load_with_preference(&dir, OcrBackendPreference::CpuOnnx)
            .expect("bundled OCR models");
        let sample = image::load_from_memory(include_bytes!("fixtures/chinese.png"))
            .unwrap()
            .into_rgba8();
        let canvas_w = sample.width().max(800);
        let canvas_h = 2200u32;
        assert!(should_tile(canvas_w, canvas_h));

        // White long canvas with 3 placements:
        // top (y=40), overlap seam between tile0 [0..960] & tile1 [800..1760] (y=810), bottom (y=1780).
        let mut canvas = image::RgbaImage::from_pixel(canvas_w, canvas_h, image::Rgba([255, 255, 255, 255]));
        let placements = [40u32, 810u32, 1780u32];
        for &offset_y in &placements {
            for y in 0..sample.height() {
                if offset_y + y >= canvas_h {
                    break;
                }
                for x in 0..sample.width() {
                    canvas.put_pixel(x, offset_y + y, *sample.get_pixel(x, y));
                }
            }
        }

        let frame = accept_buffer(RawBuffer::ready(canvas_w, canvas_h, canvas.into_raw())).unwrap();
        let doc = engine
            .recognize_reporting(&frame, false, &mut |_| {})
            .expect("tiled long image OCR");

        // Each of the 3 vertically separated sections should contain recognized spans mapped to its y band.
        for &offset_y in &placements {
            let band_top = offset_y as f64;
            let band_bottom = (offset_y + sample.height()) as f64;
            let count = doc
                .spans
                .iter()
                .filter(|s| s.y >= band_top - 10.0 && s.y <= band_bottom + 10.0)
                .count();
            assert!(
                count > 0,
                "expected recognized spans in y band [{band_top}, {band_bottom}]"
            );
        }

        // The key phrase in the overlap seam should not be duplicated across tile0 & tile1.
        let compact_lines: Vec<String> = doc
            .full_text
            .lines()
            .map(|line| line.split_whitespace().collect::<String>())
            .collect();
        let occurrences = compact_lines
            .iter()
            .filter(|line| line.contains("离线OCR2026"))
            .count();
        assert_eq!(
            occurrences, 3,
            "expected exactly 3 occurrences (no overlap duplication), got {occurrences} in {:?}",
            compact_lines
        );
    }
}
