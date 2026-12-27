use std::borrow::Cow;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use cropmark_core::buffer::Frame;
use image::RgbImage;
use ort::execution_providers::CPUExecutionProvider;
use ort::session::builder::{GraphOptimizationLevel, SessionBuilder};
use paddle_ocr_rs::ocr_lite::OcrLite;
use paddle_ocr_rs::ocr_result::TextBlock;
use serde::Serialize;

use super::hit::{aabb, all_indices, expand_for_selection, join_spans, Orientation, TextSpan};
use super::models::MODELS;
use super::{OcrDocument, OcrError};

// 截图尺寸和每行文本长度经常变化，避免各会话常驻历史最大张量的分配。
fn ocr_session(builder: SessionBuilder) -> Result<SessionBuilder, ort::Error> {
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

/// 检测参数沿用原实现:padding=50、max_side_len=960、box_score=0.5、
/// box_thresh=0.3、un_clip_ratio=1.6;`do_angle=true` 用内置角度网逐行做
/// 180° 纠正(R11),`most_angle=false` 保持逐行判定。
const PADDING: u32 = 50;
const MAX_SIDE_LEN: u32 = 960;
const BOX_SCORE_THRESH: f32 = 0.5;
const BOX_THRESH: f32 = 0.3;
const UN_CLIP_RATIO: f32 = 1.6;

/// ADR-9:原图(含逐行角度纠正)结果可信时不重试;无 span 或平均 text_score
/// 低于该值时,再按 90° CW/CCW、180° 旋转整图重试。印刷体正常识别通常 >0.9;
/// 阈值需用真实样例校准(02 遗留 unknown),这里取 0.6 偏保守。
const RETRY_TEXT_SCORE: f32 = 0.6;

pub struct Engine {
    lite: OcrLite,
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
    fn from_result(
        result: &paddle_ocr_rs::ocr_result::OcrResult,
        orientation: Orientation,
        frame_width: f64,
        frame_height: f64,
    ) -> Self {
        let mut spans = Vec::with_capacity(result.text_blocks.len());
        let mut score_sum = 0.0_f64;
        for block in &result.text_blocks {
            let Some((span, score)) = span_from_block(block) else {
                continue;
            };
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

impl Engine {
    #[cfg(test)]
    pub(super) fn dummy_for_test() -> Self {
        Self {
            lite: OcrLite::new(),
        }
    }

    pub fn load(dir: &Path) -> Result<Self, OcrError> {
        if !models_present(dir) {
            return Err(OcrError::MissingModels);
        }
        let mut lite = OcrLite::new();
        // 直接从磁盘加载，避免同时保留三个 ONNX 文件的副本。
        let [det, rec, cls] = MODELS.map(|name| dir.join(name));
        match (det.to_str(), cls.to_str(), rec.to_str()) {
            (Some(det), Some(cls), Some(rec)) => lite.init_models_custom(det, cls, rec, ocr_session),
            _ => {
                // 非 UTF-8 路径不能传给 OcrLite 的文件接口。
                let read = |path| std::fs::read(path).map_err(|_| OcrError::MissingModels);
                lite.init_models_from_memory_custom(
                    &read(det)?,
                    &read(cls)?,
                    &read(rec)?,
                    ocr_session,
                )
            }
        }
        .map_err(|_| OcrError::Failed)?;
        Ok(Self { lite })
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

    /// 带阶段回调与取消标志检查的识别：在转换、每次候选推理与后处理边界检查
    /// `cancel`，命中即提前返回 `OcrError::Cancelled`。
    pub fn recognize_reporting_cancellable(
        &mut self,
        frame: &Frame,
        orientation_enabled: bool,
        on_stage: &mut dyn FnMut(OcrStage),
        cancel: Option<&AtomicBool>,
    ) -> Result<OcrDocument, OcrError> {
        let is_cancelled = || cancel.is_some_and(|flag| flag.load(Ordering::Acquire));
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
    /// false),旋转候选的文本块坐标逆变换回源帧。
    fn recognize_candidate(
        &mut self,
        rgb: &RgbImage,
        orientation: Orientation,
        angle_correction: bool,
        frame_width: f64,
        frame_height: f64,
    ) -> Result<Candidate, OcrError> {
        let rotated = rotate_rgb(rgb, orientation);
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
        assert!(matches!(Engine::load(empty.path()), Err(OcrError::MissingModels)));

        assert_eq!(serde_json::to_string(&OcrStage::Preparing).unwrap(), "\"preparing\"");
        assert_eq!(serde_json::to_string(&OcrStage::Recognizing).unwrap(), "\"recognizing\"");
        assert_eq!(serde_json::to_string(&OcrStage::Retrying).unwrap(), "\"retrying\"");
        assert_eq!(serde_json::to_string(&OcrStage::PostProcessing).unwrap(), "\"post_processing\"");

        assert_eq!(stage_for_attempt(0), OcrStage::Recognizing);
        assert_eq!(stage_for_attempt(1), OcrStage::Retrying);

        let high = Quality { spans: 2, average: 0.7 };
        let low = Quality { spans: 1, average: 0.99 };
        assert!(high.better_than(low));
        assert!(Quality { spans: 2, average: 0.9 }.better_than(high));
    }

    #[test]
    fn ocr_bundled_models_read_chinese_fixture_offline() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../models");
        let mut engine = Engine::load(&dir).expect("bundled OCR models");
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
}
