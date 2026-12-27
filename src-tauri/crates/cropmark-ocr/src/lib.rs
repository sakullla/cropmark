mod engine;
pub mod hit;
pub mod models;
pub mod redact;
pub mod vision;

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::Serialize;

use cropmark_core::buffer::Frame;
use cropmark_core::i18n;

pub use engine::{
    crate_model_dir, models_present, resolve_model_dir, OcrActiveBackend, OcrBackendPreference,
    OcrStage,
};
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
    transform: cropmark_imaging::annotate::FrameTransform,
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
    loaded_preference: Option<OcrBackendPreference>,
    last_used: Option<Instant>,
}

#[derive(Default)]
struct OcrBackendState {
    preference: OcrBackendPreference,
    active: Option<OcrActiveBackend>,
    directml_failed: bool,
}

#[derive(Default)]
pub struct OcrRuntime {
    /// 推理引擎独立成锁:首次模型加载与整图重试推理只占这把锁,读写
    /// `last` 的命令(预览变换、copy_ocr_*/search)不再被识别阻塞。
    /// 并发识别经内层引擎锁串行,与拆锁前的单锁行为等价。
    engine: Mutex<OcrEngineSlot>,
    /// 最近一次识别结果与写入代数。
    last: Mutex<OcrLast>,
    /// 离线识别后端偏好与当前生效状态（R5）。
    backend: Mutex<OcrBackendState>,
    #[cfg(all(test, target_os = "macos"))]
    force_vision_error: AtomicBool,
}

fn expected_auto_backend(directml_failed: bool) -> OcrActiveBackend {
    #[cfg(target_os = "macos")]
    {
        let _ = directml_failed;
        if vision::is_available() {
            OcrActiveBackend::AppleVision
        } else {
            OcrActiveBackend::CpuOnnx
        }
    }
    #[cfg(windows)]
    {
        if directml_failed {
            OcrActiveBackend::CpuOnnx
        } else {
            OcrActiveBackend::DirectMl
        }
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let _ = directml_failed;
        OcrActiveBackend::CpuOnnx
    }
}

impl OcrRuntime {
    /// 读取用户偏好的离线 OCR 后端策略（默认 `OcrBackendPreference::Auto`）。
    pub fn backend_preference(&self) -> OcrBackendPreference {
        lock(&self.backend).preference
    }

    /// 切换离线 OCR 后端偏好；若当前已加载的 ONNX 引擎空闲且与新偏好不一致则释放以便下次重载。
    pub fn set_backend_preference(&self, preference: OcrBackendPreference) {
        {
            let mut state = lock(&self.backend);
            if state.preference == preference {
                return;
            }
            state.preference = preference;
            state.active = None;
            state.directml_failed = false;
        }
        let mut slot = lock(&self.engine);
        let should_drop = slot.loaded_preference != Some(preference)
            && slot
                .engine
                .as_ref()
                .is_some_and(|engine| Arc::strong_count(engine) == 1);
        if should_drop {
            slot.engine = None;
            slot.loaded_preference = None;
            slot.last_used = None;
        }
    }

    /// 查询当前实际生效（或预期默认生效）的离线 OCR 后端枚举。
    pub fn active_backend(&self) -> OcrActiveBackend {
        let state = lock(&self.backend);
        if state.preference == OcrBackendPreference::CpuOnnx {
            return OcrActiveBackend::CpuOnnx;
        }
        state
            .active
            .unwrap_or_else(|| expected_auto_backend(state.directml_failed))
    }

    /// 仅当当前后端偏好与本次推理发起时一致时回写生效后端，避免并发切换偏好时被旧推理覆写。
    fn record_active_backend(
        &self,
        expected_preference: OcrBackendPreference,
        active: OcrActiveBackend,
    ) {
        let mut state = lock(&self.backend);
        if state.preference == expected_preference {
            state.active = Some(active);
        }
    }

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
        slot.loaded_preference = None;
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
        slot.loaded_preference = None;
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

    let (preference, directml_failed) = {
        let state = lock(&runtime.backend);
        (state.preference, state.directml_failed)
    };

    // R5: macOS 自动模式优先调用本地 Apple Vision（100% 离线，无需加载 ONNX 模型）；
    // 若系统不可用或 Vision 报错则静默回退至随包 CPU ONNX。
    #[cfg(target_os = "macos")]
    if preference == OcrBackendPreference::Auto && vision::is_available() {
        #[cfg(test)]
        let vision_result = if runtime.force_vision_error.load(Ordering::Acquire) {
            Err(OcrError::Failed)
        } else {
            vision::recognize_frame(frame, on_stage, cancel)
        };
        #[cfg(not(test))]
        let vision_result = vision::recognize_frame(frame, on_stage, cancel);
        match vision_result {
            Ok(doc) => {
                if is_cancelled() {
                    return Err(OcrError::Cancelled);
                }
                runtime.record_active_backend(preference, OcrActiveBackend::AppleVision);
                log::info!(
                    "ocr recognized backend=apple_vision spans={} chars={} size={}x{} detached={}",
                    doc.spans.len(),
                    doc.full_text.chars().count(),
                    frame.width,
                    frame.height,
                    !write_last
                );
                if write_last {
                    store_recognized(runtime, revision, Some(doc.clone()));
                }
                return Ok(doc);
            }
            Err(OcrError::NoText) => {
                runtime.record_active_backend(preference, OcrActiveBackend::AppleVision);
                if write_last {
                    store_recognized(runtime, revision, None);
                }
                return Err(OcrError::NoText);
            }
            Err(OcrError::Cancelled) => {
                log::info!("ocr cancelled (apple_vision)");
                return Err(OcrError::Cancelled);
            }
            Err(_) => {
                log::warn!("apple vision ocr failed, falling back to bundled cpu onnx");
            }
        }
    }

    let onnx_pref = if preference == OcrBackendPreference::CpuOnnx
        || directml_failed
        || cfg!(target_os = "macos")
    {
        OcrBackendPreference::CpuOnnx
    } else {
        preference
    };

    // 引擎槽锁只护住加载本身;随后释放,推理在内层引擎锁上进行。
    let (engine, loaded_backend) = {
        let mut slot = lock(&runtime.engine);
        let needs_load = slot.engine.is_none() || slot.loaded_preference != Some(onnx_pref);
        if needs_load {
            match Engine::load_with_preference(model_dir, onnx_pref) {
                Ok(engine) => {
                    let active = engine.active_backend();
                    log::info!("ocr loaded backend={active:?}");
                    let actual_loaded_pref = if active == OcrActiveBackend::CpuOnnx {
                        OcrBackendPreference::CpuOnnx
                    } else {
                        onnx_pref
                    };
                    slot.engine = Some(Arc::new(Mutex::new(engine)));
                    slot.loaded_preference = Some(actual_loaded_pref);
                    let mut state = lock(&runtime.backend);
                    if state.preference == preference {
                        state.active = Some(active);
                        if cfg!(windows)
                            && onnx_pref == OcrBackendPreference::Auto
                            && active == OcrActiveBackend::CpuOnnx
                        {
                            state.directml_failed = true;
                        }
                    }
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
        let arc = Arc::clone(slot.engine.as_ref().expect("ocr engine loaded"));
        let active = lock(&arc).active_backend();
        (arc, active)
    };
    if is_cancelled() {
        return Err(OcrError::Cancelled);
    }

    let width = frame.width;
    let height = frame.height;
    let mut active_backend = loaded_backend;
    let mut outcome = {
        let mut engine = lock(&engine);
        engine.recognize_reporting_cancellable(frame, true, on_stage, cancel)
    };

    // R5: Windows DirectML 推理异常时静默切换 CPU ONNX 重试一次。
    if matches!(outcome, Err(OcrError::Failed)) && active_backend == OcrActiveBackend::DirectMl {
        log::warn!("directml ocr inference failed, falling back to cpu onnx");
        // 先将局部变量切换为 CpuOnnx，避免 CPU ONNX 重载也失败时把 state.active 误写回 DirectMl。
        active_backend = OcrActiveBackend::CpuOnnx;
        {
            let mut state = lock(&runtime.backend);
            if state.preference == preference {
                state.directml_failed = true;
                state.active = Some(OcrActiveBackend::CpuOnnx);
            }
        }
        if let Ok(cpu_engine) = Engine::load_with_preference(model_dir, OcrBackendPreference::CpuOnnx)
        {
            let arc = Arc::new(Mutex::new(cpu_engine));
            {
                let mut slot = lock(&runtime.engine);
                slot.engine = Some(Arc::clone(&arc));
                slot.loaded_preference = Some(OcrBackendPreference::CpuOnnx);
                slot.last_used = Some(Instant::now());
            }
            let mut engine = lock(&arc);
            outcome = engine.recognize_reporting_cancellable(frame, true, on_stage, cancel);
        }
    }

    // 推理完成后刷新最近使用时间，防止耗时推理刚结束就被判定空闲。
    lock(&runtime.engine).last_used = Some(Instant::now());
    runtime.record_active_backend(preference, active_backend);

    // 结果写回在引擎锁释放前完成:并发识别后完成者后写入,与拆锁前的
    // 单锁串行顺序一致。
    match outcome {
        Ok(doc) => {
            if is_cancelled() {
                return Err(OcrError::Cancelled);
            }
            log::info!(
                "ocr recognized backend={active_backend:?} spans={} chars={} size={width}x{height} detached={}",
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

pub fn select_point(runtime: &OcrRuntime, x: f64, y: f64) -> Result<String, String> {
    let doc = current_document(runtime)?;
    let index = hit_point(&doc.spans, x, y).ok_or_else(|| OcrError::NoSelection.user_message())?;
    prepared_clipboard_text(&doc.spans[index].text, OcrError::NoSelection)
        .map(str::to_string)
        .map_err(|e| e.user_message())
}

pub fn select_rect(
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
    prepared_clipboard_text(&text, OcrError::NoSelection)
        .map(str::to_string)
        .map_err(|e| e.user_message())
}

pub fn select_all(runtime: &OcrRuntime) -> Result<String, String> {
    let doc = current_document(runtime)?;
    let text = recognized_text(&doc);
    prepared_clipboard_text(&text, OcrError::NoText)
        .map(str::to_string)
        .map_err(|e| e.user_message())
}

/// 面板校验选中片段或搜索命中的整行（不含剪贴板写入）。
pub fn select_fragment(runtime: &OcrRuntime, text: &str) -> Result<String, String> {
    let doc = current_document(runtime)?;
    let fragment =
        accepted_fragment(&recognized_text(&doc), text).map_err(|error| error.user_message())?;
    prepared_clipboard_text(&fragment, OcrError::NoSelection)
        .map(str::to_string)
        .map_err(|error| error.user_message())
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

    #[test]
    fn ocr_runtime_session_cancellation_revision_and_idle_unload() {
        assert_eq!(
            prepared_clipboard_text(" \n ", OcrError::NoText),
            Err(OcrError::NoText)
        );
        assert_eq!(prepared_clipboard_text("中文", OcrError::NoText), Ok("中文"));
        assert_eq!(
            accepted_fragment("Hello\r\nWorld", "Hello\nWorld").as_deref(),
            Ok("Hello\nWorld")
        );
        assert_eq!(
            accepted_fragment("Hello", "Missing"),
            Err(OcrError::NoSelection)
        );

        let runtime = OcrRuntime::default();
        let doc = OcrDocument {
            spans: vec![TextSpan {
                text: "测试".into(),
                x: 0.0,
                y: 0.0,
                width: 40.0,
                height: 20.0,
            }],
            full_text: "测试".into(),
        };
        store_document(&runtime, Some(doc.clone()));
        assert_eq!(document_snapshot(&runtime), Some(doc));
        assert_eq!(select_point(&runtime, 10.0, 10.0).as_deref(), Ok("测试"));
        assert_eq!(select_all(&runtime).as_deref(), Ok("测试"));
        assert_eq!(search(&runtime, "测试").len(), 1);

        let cancel = AtomicBool::new(true);
        let dummy_frame = Frame {
            width: 4,
            height: 4,
            rgba: vec![255; 64],
            scale: 1.0,
        };
        let err = recognize_cancellable(
            &runtime,
            &dummy_frame,
            Path::new("."),
            &mut |_| {},
            Some(&cancel),
        )
        .unwrap_err();
        assert_eq!(err, OcrError::Cancelled);
        // Cancelled run must not wipe existing document
        assert!(document_snapshot(&runtime).is_some());

        // Stale revision write is ignored
        store_recognized(&runtime, 0, None);
        assert!(document_snapshot(&runtime).is_some());

        runtime.clear_last();
        assert!(document_snapshot(&runtime).is_none());

        // Idle unload lifecycle with dummy engine
        {
            let mut slot = lock(&runtime.engine);
            slot.engine = Some(Arc::new(Mutex::new(Engine::dummy_for_test())));
            slot.loaded_preference = Some(OcrBackendPreference::CpuOnnx);
            slot.last_used = Some(Instant::now() - Duration::from_secs(120));
        }
        assert!(runtime.is_loaded());
        assert!(runtime.unload_idle(Duration::from_secs(60)));
        assert!(!runtime.is_loaded());
    }

    #[test]
    fn ocr_runtime_backend_preference_and_active_backend_queries() {
        let runtime = OcrRuntime::default();
        assert_eq!(runtime.backend_preference(), OcrBackendPreference::Auto);

        #[cfg(target_os = "macos")]
        assert_eq!(runtime.active_backend(), OcrActiveBackend::AppleVision);
        #[cfg(windows)]
        assert_eq!(runtime.active_backend(), OcrActiveBackend::DirectMl);
        #[cfg(not(any(target_os = "macos", windows)))]
        assert_eq!(runtime.active_backend(), OcrActiveBackend::CpuOnnx);

        assert_eq!(
            OcrActiveBackend::AppleVision.i18n_key(),
            "settings.ocr.engine.apple_vision"
        );
        assert_eq!(
            OcrActiveBackend::DirectMl.i18n_key(),
            "settings.ocr.engine.directml"
        );
        assert_eq!(
            OcrActiveBackend::CpuOnnx.i18n_key(),
            "settings.ocr.engine.cpu_onnx"
        );

        runtime.set_backend_preference(OcrBackendPreference::CpuOnnx);
        assert_eq!(runtime.backend_preference(), OcrBackendPreference::CpuOnnx);
        assert_eq!(runtime.active_backend(), OcrActiveBackend::CpuOnnx);

        runtime.set_backend_preference(OcrBackendPreference::Auto);
        assert_eq!(runtime.backend_preference(), OcrBackendPreference::Auto);

        // Stale inference write from a previous preference must not overwrite current state.
        runtime.record_active_backend(OcrBackendPreference::CpuOnnx, OcrActiveBackend::CpuOnnx);
        #[cfg(target_os = "macos")]
        assert_eq!(runtime.active_backend(), OcrActiveBackend::AppleVision);
        #[cfg(windows)]
        assert_eq!(runtime.active_backend(), OcrActiveBackend::DirectMl);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_runtime_switches_between_apple_vision_and_cpu_onnx_seamlessly() {
        use cropmark_core::buffer::{accept_buffer, RawBuffer};

        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../models");
        let image = image::load_from_memory(include_bytes!("fixtures/chinese.png"))
            .unwrap()
            .into_rgba8();
        let frame = accept_buffer(RawBuffer::ready(
            image.width(),
            image.height(),
            image.into_raw(),
        ))
        .unwrap();

        let runtime = OcrRuntime::default();
        // Auto mode uses Apple Vision even when ONNX models are absent.
        let vision_doc = recognize_detached(&runtime, &frame, Path::new(""), &mut |_| {}, None)
            .expect("vision ocr without onnx models");
        assert_eq!(runtime.active_backend(), OcrActiveBackend::AppleVision);
        assert!(!runtime.is_loaded(), "Apple Vision should not load ONNX models");
        assert!(vision_doc.full_text.contains("截图工具"));

        // Switching to CpuOnnx with missing models returns MissingModels, and succeeds with valid dir.
        runtime.set_backend_preference(OcrBackendPreference::CpuOnnx);
        assert_eq!(
            recognize_detached(&runtime, &frame, Path::new(""), &mut |_| {}, None),
            Err(OcrError::MissingModels)
        );
        let cpu_doc =
            recognize_detached(&runtime, &frame, &dir, &mut |_| {}, None).expect("cpu onnx ocr");
        assert_eq!(runtime.active_backend(), OcrActiveBackend::CpuOnnx);
        assert!(runtime.is_loaded());
        assert!(cpu_doc.full_text.contains("截图工具"));

        // Switching back to Auto restores Apple Vision and unloads idle ONNX engine.
        runtime.set_backend_preference(OcrBackendPreference::Auto);
        assert!(!runtime.is_loaded());
        let again_doc =
            recognize_detached(&runtime, &frame, &dir, &mut |_| {}, None).expect("vision again");
        assert_eq!(runtime.active_backend(), OcrActiveBackend::AppleVision);
        assert!(again_doc.full_text.contains("截图工具"));

        // If Apple Vision errors at runtime, Auto seamlessly falls back to bundled CPU ONNX.
        runtime.force_vision_error.store(true, Ordering::Release);
        let fallback_doc = recognize_detached(&runtime, &frame, &dir, &mut |_| {}, None)
            .expect("fallback to cpu onnx");
        assert_eq!(runtime.active_backend(), OcrActiveBackend::CpuOnnx);
        assert!(runtime.is_loaded());
        assert!(fallback_doc.full_text.contains("截图工具"));
    }
}
