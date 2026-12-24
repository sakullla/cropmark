mod engine;
pub mod hit;
mod models;
pub mod redact;

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::Serialize;

use crate::capture::buffer::Frame;
use crate::clipboard;
use crate::i18n;

pub(crate) use engine::models_present;
pub use engine::OcrStage;
use engine::Engine;
use hit::{
    all_indices, hit_point, hit_rect, join_spans, panel_matches, panel_text_for, PanelMatch, Rect,
    TextSpan,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OcrError {
    NoText,
    NoSelection,
    Failed,
    MissingModels,
    Copy,
    NoPreview,
    Cancelled,
}

impl OcrError {
    pub fn key(&self) -> &'static str {
        match self {
            Self::NoText => "error.ocr.no_text",
            Self::NoSelection => "error.ocr.no_selection",
            Self::Failed => "error.ocr.failed",
            Self::MissingModels => "error.ocr.missing_models",
            Self::Copy => "error.ocr.copy",
            Self::NoPreview => "error.ocr.no_preview",
            Self::Cancelled => "error.ocr.cancelled",
        }
    }

    pub fn user_message(&self) -> String {
        i18n::t(self.key())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OcrDocument {
    pub spans: Vec<TextSpan>,
    pub full_text: String,
}

/// R6:预览重基后最近一次识别结果的坐标映射:文本、顺序与全文不变,仅 `spans`
/// 按帧变换重映射,保证图上高亮与实际像素位置一致。
pub fn remap_document(
    doc: &OcrDocument,
    transform: crate::annotate::FrameTransform,
) -> OcrDocument {
    OcrDocument {
        spans: doc
            .spans
            .iter()
            .map(|span| {
                let (x, y, width, height) =
                    transform.map_bounds(span.x, span.y, span.width, span.height);
                TextSpan {
                    text: span.text.clone(),
                    x,
                    y,
                    width,
                    height,
                }
            })
            .collect(),
        full_text: doc.full_text.clone(),
    }
}

/// 最近一次识别结果(预览变换快照与重映射共用)。
pub fn document_snapshot(runtime: &OcrRuntime) -> Option<OcrDocument> {
    lock(&runtime.last).doc.clone()
}

/// 撤销/重做预览变换时恢复同一坐标基准下的识别结果。写入递增代数:
/// 识别期间发生过重基后,进行中的识别结果不再覆盖重基后的文档。
pub fn store_document(runtime: &OcrRuntime, doc: Option<OcrDocument>) {
    let mut last = lock(&runtime.last);
    last.doc = doc;
    last.revision += 1;
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[derive(Default)]
struct OcrEngineSlot {
    engine: Option<Arc<Mutex<Engine>>>,
    last_used: Option<Instant>,
}

#[derive(Default)]
pub struct OcrRuntime {
    /// 推理引擎独立成锁:首次模型加载与整图重试推理只占这把锁,读写
    /// `last` 的命令(预览变换、copy_ocr_*/search)不再被识别阻塞。
    /// 并发识别经内层引擎锁串行,与拆锁前的单锁行为等价。
    engine: Mutex<OcrEngineSlot>,
    /// 最近一次识别结果与写入代数。
    last: Mutex<OcrLast>,
}

impl OcrRuntime {
    /// 清空最近一次识别结果（预览会话关闭时调用），并推进代数防止旧识别回写。
    pub fn clear_last(&self) {
        let mut last = lock(&self.last);
        last.doc = None;
        last.revision += 1;
    }

    /// 引擎当前是否已加载到内存。
    pub fn is_loaded(&self) -> bool {
        lock(&self.engine).engine.is_some()
    }

    /// 立即卸载未在推理中的离线 OCR 引擎；若当前仍有在途推理则保持不动。
    pub fn unload_engine(&self) -> bool {
        let mut slot = lock(&self.engine);
        let Some(engine) = slot.engine.as_ref() else {
            return false;
        };
        if Arc::strong_count(engine) > 1 {
            return false;
        }
        slot.engine = None;
        slot.last_used = None;
        log::info!("ocr engine unloaded");
        true
    }

    /// 若引擎已空闲达到 `max_idle` 且无在途推理，则卸载释放 ONNX/DirectML 会话内存。
    pub fn unload_idle(&self, max_idle: Duration) -> bool {
        self.unload_idle_at(max_idle, Instant::now())
    }

    fn unload_idle_at(&self, max_idle: Duration, now: Instant) -> bool {
        let mut slot = lock(&self.engine);
        let Some(engine) = slot.engine.as_ref() else {
            return false;
        };
        if Arc::strong_count(engine) > 1 {
            return false;
        }
        let expired = slot
            .last_used
            .is_some_and(|used| now.saturating_duration_since(used) >= max_idle);
        if !expired {
            return false;
        }
        slot.engine = None;
        slot.last_used = None;
        log::info!("ocr engine unloaded after idle");
        true
    }

    /// 下一次应检查空闲卸载的时刻；引擎未加载或正在推理中（强引用 > 1）时
    /// 返回 `None`，避免耗时超过 `max_idle` 时触发主事件循环过期定时忙等。
    pub fn next_idle_deadline(&self, max_idle: Duration) -> Option<Instant> {
        let slot = lock(&self.engine);
        let engine = slot.engine.as_ref()?;
        if Arc::strong_count(engine) > 1 {
            return None;
        }
        slot.last_used.and_then(|used| used.checked_add(max_idle))
    }
}

#[derive(Default)]
struct OcrLast {
    doc: Option<OcrDocument>,
    revision: u64,
}

pub fn prepared_clipboard_text(text: &str, empty: OcrError) -> Result<&str, OcrError> {
    let text = text.trim();
    if text.is_empty() {
        Err(empty)
    } else {
        Ok(text)
    }
}

pub fn copy_recognized_text(text: &str, empty: OcrError) -> Result<String, OcrError> {
    let text = prepared_clipboard_text(text, empty)?;
    clipboard::copy_text(text).map_err(|_| OcrError::Copy)?;
    Ok(text.to_string())
}

/// 识别整帧并写回最近结果。阶段回调由宿主转发到自己的窗口/事件;
/// 模型目录由宿主解析后传入,核心不再查询平台路径。
pub fn recognize(
    runtime: &OcrRuntime,
    frame: &Frame,
    model_dir: &Path,
    on_stage: &mut dyn FnMut(OcrStage),
) -> Result<OcrDocument, String> {
    recognize_cancellable(runtime, frame, model_dir, on_stage, None)
        .map_err(|error| error.user_message())
}

/// 支持取消标志的整帧识别：在准备/加载/推理/写回边界检查 `cancel`，
/// 取消时返回 `Err(OcrError::Cancelled)` 且不覆盖已有最近结果。
pub fn recognize_cancellable(
    runtime: &OcrRuntime,
    frame: &Frame,
    model_dir: &Path,
    on_stage: &mut dyn FnMut(OcrStage),
    cancel: Option<&AtomicBool>,
) -> Result<OcrDocument, OcrError> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        recognize_inner_ex(runtime, frame, model_dir, on_stage, cancel, true)
    }))
    .unwrap_or(Err(OcrError::Failed))
}

/// 无状态离线识别接口（R6）：复用 `runtime.engine` 与 60s 空闲卸载策略，
/// 支持中途取消，但**绝不读写或污染 `runtime.last`**。供「静默直接区域 OCR」与
/// 「历史库后台 OCR 索引」安全调用，不影响预览检视器状态。
pub fn recognize_detached(
    runtime: &OcrRuntime,
    frame: &Frame,
    model_dir: &Path,
    on_stage: &mut dyn FnMut(OcrStage),
    cancel: Option<&AtomicBool>,
) -> Result<OcrDocument, OcrError> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        recognize_inner_ex(runtime, frame, model_dir, on_stage, cancel, false)
    }))
    .unwrap_or(Err(OcrError::Failed))
}

fn recognize_inner_ex(
    runtime: &OcrRuntime,
    frame: &Frame,
    model_dir: &Path,
    on_stage: &mut dyn FnMut(OcrStage),
    cancel: Option<&AtomicBool>,
    write_last: bool,
) -> Result<OcrDocument, OcrError> {
    let is_cancelled = || cancel.is_some_and(|flag| flag.load(Ordering::Acquire));
    if is_cancelled() {
        return Err(OcrError::Cancelled);
    }
    // R19:旧 ocrOrientation 开关按常开语义移除,方向纠正保持开启;
    // 引擎按每次识别读取的固定值走同一路径(无需重载模型)。
    // R7:引擎懒加载属 preparing 阶段(首次识别包含模型装载,耗时最长)。
    on_stage(OcrStage::Preparing);
    // 识别开始时的文档代数:完成后仅当期间无重基写入时才更新最近结果,
    // 旧帧坐标不覆盖重基后的文档(R6:文档与帧同源)。
    let revision = if write_last {
        lock(&runtime.last).revision
    } else {
        0
    };
    // 引擎槽锁只护住加载本身;随后释放,推理在内层引擎锁上进行。
    let engine = {
        let mut slot = lock(&runtime.engine);
        if slot.engine.is_none() {
            match Engine::load(model_dir) {
                Ok(engine) => {
                    log::info!("ocr loaded");
                    slot.engine = Some(Arc::new(Mutex::new(engine)));
                }
                Err(error) => {
                    log::warn!("ocr load failed kind={}", error.key());
                    if write_last {
                        store_recognized(runtime, revision, None);
                    }
                    return Err(error);
                }
            }
        }
        slot.last_used = Some(Instant::now());
        Arc::clone(slot.engine.as_ref().expect("ocr engine loaded"))
    };
    if is_cancelled() {
        return Err(OcrError::Cancelled);
    }
    let width = frame.width;
    let height = frame.height;
    let outcome = {
        let mut engine = lock(&engine);
        engine.recognize_reporting_cancellable(frame, true, on_stage, cancel)
    };
    // 推理完成后刷新最近使用时间，防止耗时推理刚结束就被判定空闲。
    lock(&runtime.engine).last_used = Some(Instant::now());
    // 结果写回在引擎锁释放前完成:并发识别后完成者后写入,与拆锁前的
    // 单锁串行顺序一致。
    match outcome {
        Ok(doc) => {
            if is_cancelled() {
                return Err(OcrError::Cancelled);
            }
            log::info!(
                "ocr recognized spans={} chars={} size={width}x{height} detached={}",
                doc.spans.len(),
                doc.full_text.chars().count(),
                !write_last
            );
            if write_last {
                store_recognized(runtime, revision, Some(doc.clone()));
            }
            Ok(doc)
        }
        Err(OcrError::Cancelled) => {
            log::info!("ocr cancelled");
            Err(OcrError::Cancelled)
        }
        Err(error) => {
            log::warn!("ocr failed kind={}", error.key());
            if write_last {
                store_recognized(runtime, revision, None);
            }
            Err(error)
        }
    }
}

/// 识别完成写回最近结果:仅当识别期间没有重基写入(`set_last_document`)
/// 时生效,保证文档坐标始终与当前帧同源。
fn store_recognized(runtime: &OcrRuntime, revision: u64, doc: Option<OcrDocument>) {
    let mut last = lock(&runtime.last);
    if last.revision == revision {
        last.doc = doc;
    }
}

fn current_document(runtime: &OcrRuntime) -> Result<OcrDocument, String> {
    lock(&runtime.last)
        .doc
        .clone()
        .ok_or_else(|| OcrError::NoText.user_message())
}

pub fn copy_point(runtime: &OcrRuntime, x: f64, y: f64) -> Result<String, String> {
    let doc = current_document(runtime)?;
    let index = hit_point(&doc.spans, x, y).ok_or_else(|| OcrError::NoSelection.user_message())?;
    copy_recognized_text(&doc.spans[index].text, OcrError::NoSelection)
        .map_err(|e| e.user_message())
}

pub fn copy_rect(
    runtime: &OcrRuntime,
    x: f64,
    y: f64,
    width: f64,
    height: f64,
) -> Result<String, String> {
    let doc = current_document(runtime)?;
    let hits = hit_rect(
        &doc.spans,
        Rect {
            x,
            y,
            width,
            height,
        },
    );
    let text = join_spans(&doc.spans, &hits);
    copy_recognized_text(&text, OcrError::NoSelection).map_err(|e| e.user_message())
}

pub fn copy_all(runtime: &OcrRuntime) -> Result<String, String> {
    let doc = current_document(runtime)?;
    let text = recognized_text(&doc);
    copy_recognized_text(&text, OcrError::NoText).map_err(|e| e.user_message())
}

/// 面板复制选中片段或搜索命中的整行。空白、以及不属于本次识别结果的文本都不写入剪贴板。
pub fn copy_fragment(runtime: &OcrRuntime, text: &str) -> Result<String, String> {
    let fragment = {
        let doc = current_document(runtime)?;
        accepted_fragment(&recognized_text(&doc), text).map_err(|error| error.user_message())?
    };
    copy_recognized_text(&fragment, OcrError::NoSelection).map_err(|error| error.user_message())
}

/// 在最近一次识别全文中搜索。无结果或空查询返回空列表,不改写已保存的识别文本。
pub fn search(runtime: &OcrRuntime, query: &str) -> Vec<PanelMatch> {
    let inner = lock(&runtime.last);
    let Some(doc) = inner.doc.as_ref() else {
        return Vec::new();
    };
    panel_matches(&recognized_text(doc), query)
}

fn recognized_text(doc: &OcrDocument) -> String {
    if panel_text_for(&doc.full_text).is_none() {
        join_spans(&doc.spans, &all_indices(&doc.spans))
    } else {
        doc.full_text.clone()
    }
}

/// 片段必须是本次全文的子串;两端空白去掉后为空则拒绝,避免把空内容写入剪贴板。
fn accepted_fragment(source: &str, requested: &str) -> Result<String, OcrError> {
    let source = source.replace("\r\n", "\n").replace('\r', "\n");
    let normalized = requested.replace("\r\n", "\n").replace('\r', "\n");
    let text = normalized.trim();
    if text.is_empty() || !source.contains(text) {
        Err(OcrError::NoSelection)
    } else {
        Ok(text.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn empty_text_is_rejected_before_clipboard() {
        assert_eq!(
            prepared_clipboard_text("", OcrError::NoText),
            Err(OcrError::NoText)
        );
        assert_eq!(
            prepared_clipboard_text(" \n\t", OcrError::NoSelection),
            Err(OcrError::NoSelection)
        );
        assert_eq!(
            prepared_clipboard_text("中文", OcrError::NoText),
            Ok("中文")
        );
    }

    #[test]
    fn fragment_copy_rejects_blank_and_text_outside_the_result() {
        let source = "左段右段\n下一段";
        assert_eq!(accepted_fragment(source, "右段").as_deref(), Ok("右段"));
        assert_eq!(
            accepted_fragment(source, "左段右段").as_deref(),
            Ok("左段右段")
        );
        assert_eq!(
            accepted_fragment("Hello\r\nWorld", "Hello\nWorld").as_deref(),
            Ok("Hello\nWorld")
        );
        assert_eq!(
            accepted_fragment(source, " \n\t"),
            Err(OcrError::NoSelection)
        );
        assert_eq!(
            accepted_fragment(source, "不存在"),
            Err(OcrError::NoSelection)
        );
        assert_eq!(accepted_fragment(source, ""), Err(OcrError::NoSelection));
    }

    #[test]
    fn recognized_text_uses_full_text_and_falls_back_without_stacking_blank() {
        let joined = OcrDocument {
            spans: vec![TextSpan {
                text: "甲".into(),
                x: 0.0,
                y: 0.0,
                width: 10.0,
                height: 10.0,
            }],
            full_text: "  ".into(),
        };
        assert_eq!(recognized_text(&joined), "甲");
        let stored = OcrDocument {
            spans: Vec::new(),
            full_text: "甲\n乙".into(),
        };
        assert_eq!(recognized_text(&stored), "甲\n乙");
        assert!(!recognized_text(&stored).contains("甲乙"));
    }

    #[test]
    fn remap_document_moves_spans_with_the_preview_transform() {
        let doc = OcrDocument {
            spans: vec![
                TextSpan {
                    text: "甲".into(),
                    x: 1.0,
                    y: 2.0,
                    width: 3.0,
                    height: 4.0,
                },
                TextSpan {
                    text: "乙".into(),
                    x: 5.0,
                    y: 6.0,
                    width: 2.0,
                    height: 2.0,
                },
            ],
            full_text: "甲乙".into(),
        };
        let rotated = remap_document(
            &doc,
            crate::annotate::FrameTransform::RotateCw { height: 20.0 },
        );
        assert_eq!(rotated.full_text, "甲乙");
        assert_eq!(rotated.spans[0].text, "甲");
        assert_eq!(
            (
                rotated.spans[0].x,
                rotated.spans[0].y,
                rotated.spans[0].width,
                rotated.spans[0].height
            ),
            (20.0 - 2.0 - 4.0, 1.0, 4.0, 3.0)
        );

        let cropped = remap_document(
            &doc,
            crate::annotate::FrameTransform::Crop { dx: -1.0, dy: -2.0 },
        );
        assert_eq!((cropped.spans[0].x, cropped.spans[0].y), (0.0, 0.0));
        assert_eq!(
            (
                cropped.spans[1].x,
                cropped.spans[1].y,
                cropped.spans[1].width,
                cropped.spans[1].height
            ),
            (4.0, 4.0, 2.0, 2.0)
        );
    }

    #[test]
    fn ocr_sources_do_not_open_network() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src/ocr");
        for entry in std::fs::read_dir(&root).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("rs") {
                continue;
            }
            let src = std::fs::read_to_string(&path).unwrap();
            let code = src.split("#[cfg(test)]").next().unwrap_or(&src);
            assert!(!code.contains("reqwest"), "{}", path.display());
            assert!(!code.contains("ureq"), "{}", path.display());
            assert!(!code.contains("std::net"), "{}", path.display());
            assert!(!code.contains("TcpStream"), "{}", path.display());
        }
    }

    #[test]
    fn product_messages_cover_no_text_and_failure() {
        assert!(OcrError::NoText.user_message().contains("没有识别到文字"));
        assert!(OcrError::Failed.user_message().contains("无法识别"));
        assert!(OcrError::Copy.user_message().contains("截图仍保留"));
    }

    #[test]
    fn clear_last_drops_cached_document_and_advances_revision() {
        let runtime = OcrRuntime::default();
        store_document(
            &runtime,
            Some(OcrDocument {
                spans: Vec::new(),
                full_text: "hello".into(),
            }),
        );
        assert!(document_snapshot(&runtime).is_some());
        let rev_before = lock(&runtime.last).revision;
        runtime.clear_last();
        assert!(document_snapshot(&runtime).is_none());
        assert_eq!(lock(&runtime.last).revision, rev_before + 1);
    }

    #[test]
    fn idle_deadline_is_none_when_engine_not_loaded() {
        let runtime = OcrRuntime::default();
        assert!(!runtime.is_loaded());
        assert_eq!(runtime.next_idle_deadline(Duration::from_secs(60)), None);
        assert!(!runtime.unload_engine());
        assert!(!runtime.unload_idle(Duration::from_secs(60)));
    }

    #[test]
    fn idle_deadline_is_none_while_inference_holds_engine_ref() {
        let runtime = OcrRuntime::default();
        let used_at = Instant::now();
        let max_idle = Duration::from_secs(60);
        let engine = Arc::new(Mutex::new(Engine::dummy_for_test()));
        {
            let mut slot = lock(&runtime.engine);
            slot.engine = Some(Arc::clone(&engine));
            slot.last_used = Some(used_at);
        }

        // 推理线程仍持有强引用（Arc::strong_count > 1）：
        // 即使超时也不能卸载，且 next_idle_deadline 必须返回 None 以免事件循环忙等。
        assert!(runtime.is_loaded());
        assert_eq!(runtime.next_idle_deadline(max_idle), None);
        assert!(!runtime.unload_idle_at(max_idle, used_at + Duration::from_secs(120)));
        assert!(runtime.is_loaded());

        // 释放推理强引用后恢复空闲截止点，到期可正常卸载。
        drop(engine);
        assert_eq!(runtime.next_idle_deadline(max_idle), Some(used_at + max_idle));
        assert!(runtime.unload_idle_at(max_idle, used_at + max_idle));
        assert!(!runtime.is_loaded());
        assert_eq!(runtime.next_idle_deadline(max_idle), None);
    }

    #[test]
    fn cancelled_recognition_aborts_immediately_without_overwriting_cached_document() {
        let runtime = OcrRuntime::default();
        store_document(
            &runtime,
            Some(OcrDocument {
                spans: Vec::new(),
                full_text: "existing".into(),
            }),
        );
        let cancel = AtomicBool::new(true);
        let frame = Frame {
            width: 8,
            height: 8,
            rgba: vec![255; 8 * 8 * 4],
            scale: 1.0,
        };
        let mut stages = Vec::new();
        let result = recognize_cancellable(
            &runtime,
            &frame,
            Path::new("nonexistent-model-dir"),
            &mut |stage| stages.push(stage),
            Some(&cancel),
        );
        assert_eq!(result, Err(OcrError::Cancelled));
        assert!(stages.is_empty());
        assert_eq!(
            document_snapshot(&runtime).map(|d| d.full_text),
            Some("existing".into())
        );
    }

    #[test]
    fn recognize_detached_never_pollutes_runtime_last_on_error_or_cancel() {
        let runtime = OcrRuntime::default();
        store_document(
            &runtime,
            Some(OcrDocument {
                spans: Vec::new(),
                full_text: "preview-doc".into(),
            }),
        );
        let rev_before = lock(&runtime.last).revision;
        let frame = Frame {
            width: 8,
            height: 8,
            rgba: vec![255; 8 * 8 * 4],
            scale: 1.0,
        };
        let err = recognize_detached(
            &runtime,
            &frame,
            Path::new("nonexistent-model-dir"),
            &mut |_| {},
            None,
        );
        assert_eq!(err, Err(OcrError::MissingModels));
        assert_eq!(
            document_snapshot(&runtime).map(|d| d.full_text),
            Some("preview-doc".into())
        );
        assert_eq!(lock(&runtime.last).revision, rev_before);

        let cancel = AtomicBool::new(true);
        let cancelled = recognize_detached(
            &runtime,
            &frame,
            Path::new("nonexistent-model-dir"),
            &mut |_| {},
            Some(&cancel),
        );
        assert_eq!(cancelled, Err(OcrError::Cancelled));
        assert_eq!(
            document_snapshot(&runtime).map(|d| d.full_text),
            Some("preview-doc".into())
        );
    }
}
