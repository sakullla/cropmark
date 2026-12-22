//! 原生 OCR 面板（R11）。
//!
//! 识别仍由 `crate::ocr` 完成（离线模型、命中与搜索逻辑复用），这里只负责
//! 面板状态：搜索、上一条/下一条、复制所选/全部、命中高亮与识别失败提示。
//! 面板不直接写剪贴板，复制由运行时执行，便于无头测试。

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::OnceLock;

use egui::{Color32, CornerRadius, Frame as EguiFrame, RichText, Stroke, Ui};

use crate::annotate::FrameTransform;
use crate::annotate::Point;
use crate::capture::buffer::Frame;
use crate::i18n;
use crate::ocr::hit::{self, PanelMatch, Rect as HitRect};
use crate::ocr::{self as core, OcrDocument, OcrError, OcrRuntime, OcrStage};
use crate::ui::design::{self, BadgeTone};
use crate::ui::theme::Palette;

use super::annotation::FrameView;

/// 随包模型文件名；与 `ocr::engine` 一致，用于判定模型是否可用。
const MODEL_FILES: [&str; 3] = [
    "ch_PP-OCRv3_det_infer.onnx",
    "ch_PP-OCRv3_rec_infer.onnx",
    "ch_ppocr_mobile_v2.0_cls_infer.onnx",
];

/// 进程级 OCR 运行时：模型与引擎懒加载后跨预览会话复用。
pub fn runtime() -> &'static OcrRuntime {
    static RUNTIME: OnceLock<OcrRuntime> = OnceLock::new();
    RUNTIME.get_or_init(OcrRuntime::default)
}

/// 模型目录：显式环境变量 → 可执行文件相邻/资源目录/仓库目录，与核心
/// `resolve_model_dir` 的候选顺序保持一致。原生打包把模型放在可执行文件
/// 旁的 `models/`；macOS 还兼容 `.app/Contents/Resources/models`，Linux
/// 兼容 `lib/cropmark/models` 与 `share/cropmark/models`。
pub fn model_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("CROPMARK_OCR_MODEL_DIR") {
        let dir = PathBuf::from(dir);
        if models_present(&dir) {
            return dir;
        }
    }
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
        for relative in [
            "Resources/models",
            "../Resources/models",
            "resources/models",
            "lib/cropmark/models",
            "share/cropmark/models",
        ] {
            let candidate = dir.join(relative);
            if models_present(&candidate) {
                return candidate;
            }
        }
        if !dir.pop() {
            break;
        }
    }
    PathBuf::new()
}

fn models_present(dir: &Path) -> bool {
    MODEL_FILES.iter().all(|name| dir.join(name).is_file())
}

/// 识别当前帧。阻塞调用，放在运行时后台线程执行；失败返回本地化文案。
pub fn recognize(frame: &Frame) -> Result<OcrDocument, String> {
    let dir = model_dir();
    if !models_present(&dir) {
        return Err(core::OcrError::MissingModels.user_message());
    }
    core::recognize(runtime(), frame, &dir, &mut |_| {})
}

/// 带分阶段回调与取消标志的离线识别，供预览后台线程使用。
pub fn recognize_with_progress(
    frame: &Frame,
    on_stage: &mut dyn FnMut(OcrStage),
    cancel: &AtomicBool,
) -> Result<OcrDocument, OcrError> {
    let dir = model_dir();
    if !models_present(&dir) {
        return Err(OcrError::MissingModels);
    }
    core::recognize_cancellable(runtime(), frame, &dir, on_stage, Some(cancel))
}

/// 本地化 OCR 识别阶段文案。
pub fn stage_label(stage: OcrStage) -> String {
    i18n::t(match stage {
        OcrStage::Preparing => "preview.note.ocr_stage.preparing",
        OcrStage::Recognizing => "preview.note.ocr_stage.recognizing",
        OcrStage::Retrying => "preview.note.ocr_stage.retrying",
        OcrStage::PostProcessing => "preview.note.ocr_stage.post_processing",
    })
}

/// 最近一次识别结果（窗口重开/重基后回读）。
pub fn document_snapshot() -> Option<OcrDocument> {
    core::document_snapshot(runtime())
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum OcrState {
    #[default]
    Idle,
    Running(OcrStage),
    Ready,
    Failed(String),
}

/// OCR 面板状态。
#[derive(Debug, Clone, Default)]
pub struct OcrPanel {
    pub open: bool,
    pub state: OcrState,
    pub document: Option<OcrDocument>,
    pub query: String,
    pub matches: Vec<PanelMatch>,
    pub current: Option<usize>,
    /// 画布上点选或面板里选中的主文本块下标。
    pub selected: Option<usize>,
    /// 画布框选或点选命中的所有文本块下标（按阅读顺序排列）。
    pub selected_spans: Vec<usize>,
    /// 右侧全文只读文本框内用户自由拖选的子串或跨行片段。
    pub panel_selection: Option<String>,
    /// 画布框选进行中的拖拽矩形（帧坐标：起点与当前点）。
    pub marquee: Option<((f64, f64), (f64, f64))>,
    pub focus_search: bool,
    dirty: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum OcrOutcome {
    None,
    Close,
    Cancel,
    CopyAll,
    CopySelected,
    /// 复制搜索结果命中所在的整行。
    CopyFragment(String),
    /// 画布/面板选中一条文本块。
    Select(usize),
    /// 将画布视口平滑居中至当前搜索命中/所选文本块中心（帧坐标）。
    FocusPoint(Point),
    Retry,
}

impl OcrOutcome {
    pub fn is_empty(&self) -> bool {
        matches!(self, Self::None)
    }
}

impl OcrPanel {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn take_dirty(&mut self) -> bool {
        std::mem::take(&mut self.dirty)
    }

    pub fn reset(&mut self) {
        self.state = OcrState::Idle;
        self.document = None;
        self.query.clear();
        self.matches.clear();
        self.current = None;
        self.selected = None;
        self.selected_spans.clear();
        self.panel_selection = None;
        self.marquee = None;
        self.dirty = true;
    }

    pub fn show(&mut self) {
        self.open = true;
        self.focus_search = true;
        self.dirty = true;
    }

    pub fn close(&mut self) {
        self.open = false;
        self.focus_search = false;
        self.marquee = None;
        self.dirty = true;
    }

    pub fn start(&mut self) {
        self.open = true;
        self.state = OcrState::Running(OcrStage::Preparing);
        self.matches.clear();
        self.current = None;
        self.selected = None;
        self.selected_spans.clear();
        self.panel_selection = None;
        self.marquee = None;
        self.dirty = true;
    }

    pub fn set_stage(&mut self, stage: OcrStage) {
        if matches!(self.state, OcrState::Running(_)) {
            self.state = OcrState::Running(stage);
            self.dirty = true;
        }
    }

    pub fn cancel(&mut self) {
        if matches!(self.state, OcrState::Running(_)) {
            self.state = if self.document.is_some() {
                OcrState::Ready
            } else {
                OcrState::Idle
            };
            self.marquee = None;
            if self.state == OcrState::Ready && !self.query.trim().is_empty() {
                self.run_search();
            }
            self.dirty = true;
        }
    }

    pub fn is_running(&self) -> bool {
        matches!(self.state, OcrState::Running(_))
    }

    pub fn running_stage(&self) -> Option<OcrStage> {
        match self.state {
            OcrState::Running(stage) => Some(stage),
            _ => None,
        }
    }

    pub fn set_document(&mut self, document: OcrDocument) {
        let empty = document.full_text.trim().is_empty() && document.spans.is_empty();
        self.document = Some(document);
        self.state = if empty {
            OcrState::Failed(core::OcrError::NoText.user_message())
        } else {
            OcrState::Ready
        };
        self.selected = None;
        self.selected_spans.clear();
        self.panel_selection = None;
        self.marquee = None;
        self.run_search();
        self.dirty = true;
    }

    pub fn fail(&mut self, message: impl Into<String>) {
        self.state = OcrState::Failed(message.into());
        self.matches.clear();
        self.current = None;
        self.selected = None;
        self.selected_spans.clear();
        self.panel_selection = None;
        self.marquee = None;
        self.dirty = true;
    }

    /// 预览旋转/裁剪后按同一仿射变换重映射文本块，并重新执行搜索。
    pub fn remap(&mut self, transform: FrameTransform) {
        let Some(document) = self.document.as_mut() else {
            return;
        };
        for span in &mut document.spans {
            let (x, y, width, height) =
                transform.map_bounds(span.x, span.y, span.width, span.height);
            span.x = x;
            span.y = y;
            span.width = width;
            span.height = height;
        }
        self.selected = None;
        self.selected_spans.clear();
        self.panel_selection = None;
        self.marquee = None;
        self.run_search();
        self.dirty = true;
    }

    /// 面板全文；优先整体全文，缺失时按阅读顺序拼接文本块。
    pub fn full_text(&self) -> String {
        let Some(document) = self.document.as_ref() else {
            return String::new();
        };
        if hit::panel_text_for(&document.full_text).is_some() {
            return document.full_text.clone();
        }
        let indices = hit::all_indices(&document.spans);
        hit::join_spans(&document.spans, &indices)
    }

    pub fn run_search(&mut self) {
        let text = self.full_text();
        self.matches = hit::panel_matches(&text, &self.query);
        self.current = (!self.matches.is_empty()).then_some(0);
        self.dirty = true;
    }

    pub fn set_query(&mut self, query: String) {
        self.query = query;
        self.panel_selection = None;
        self.run_search();
    }

    pub fn next_match(&mut self) {
        if self.matches.is_empty() {
            return;
        }
        let next = self
            .current
            .map_or(0, |index| (index + 1) % self.matches.len());
        self.current = Some(next);
        self.panel_selection = None;
        self.dirty = true;
    }

    pub fn prev_match(&mut self) {
        if self.matches.is_empty() {
            return;
        }
        let len = self.matches.len();
        let next = self
            .current
            .map_or(len - 1, |index| (index + len - 1) % len);
        self.current = Some(next);
        self.panel_selection = None;
        self.dirty = true;
    }

    pub fn current_fragment(&self) -> Option<&str> {
        self.current
            .and_then(|index| self.matches.get(index))
            .map(|m| m.fragment.as_str())
    }

    /// 复制所选：优先右侧全文框自由拖选子串，其次画布框选/点选文本块（按阅读顺序拼接），
    /// 最后是搜索命中的整行。
    pub fn selected_text(&self) -> Option<String> {
        if let Some(text) = self.panel_selection.as_deref() {
            if !text.trim().is_empty() {
                return Some(text.to_owned());
            }
        }
        if let Some(doc) = self.document.as_ref() {
            if !self.selected_spans.is_empty() {
                let joined = hit::join_spans(&doc.spans, &self.selected_spans);
                if !joined.trim().is_empty() {
                    return Some(joined);
                }
            }
            if let Some(index) = self.selected {
                if let Some(span) = doc.spans.get(index) {
                    let text = span.text.trim();
                    if !text.is_empty() {
                        return Some(text.to_owned());
                    }
                }
            }
        }
        self.current_fragment()
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(str::to_owned)
    }

    /// 面板某一行是否应呈选中高亮（搜索当前命中，或命中画布单选/框选多块中的任一块）。
    pub fn is_line_selected(&self, line: &str) -> bool {
        if self
            .current_fragment()
            .is_some_and(|fragment| fragment.trim() == line.trim())
        {
            return true;
        }
        let Some(doc) = self.document.as_ref() else {
            return false;
        };
        let matches_span = |idx: usize| {
            doc.spans
                .get(idx)
                .map(|span| span.text.trim())
                .filter(|text| !text.is_empty())
                .is_some_and(|span_text| line.contains(span_text))
        };
        self.selected.is_some_and(matches_span)
            || self.selected_spans.iter().copied().any(matches_span)
    }

    pub fn all_text(&self) -> Option<String> {
        let text = self.full_text();
        let trimmed = text.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_owned())
    }

    /// 显式选中单个文本块（同步单选与多选列表）。
    pub fn select_span(&mut self, index: usize) {
        let valid = self
            .document
            .as_ref()
            .is_some_and(|doc| index < doc.spans.len());
        if valid {
            self.selected = Some(index);
            self.selected_spans = vec![index];
            self.panel_selection = None;
            self.dirty = true;
        }
    }

    /// 开始画布框选（帧坐标）。
    pub fn begin_marquee(&mut self, x: f64, y: f64) {
        if self.document.is_none() {
            return;
        }
        self.panel_selection = None;
        self.marquee = Some(((x, y), (x, y)));
        self.dirty = true;
    }

    /// 更新画布框选并实时计算命中的所有跨行文本块。
    pub fn update_marquee(&mut self, x: f64, y: f64) {
        let Some((start, _)) = self.marquee else {
            return;
        };
        self.marquee = Some((start, (x, y)));
        let Some(document) = self.document.as_ref() else {
            return;
        };
        let rect = HitRect {
            x: start.0.min(x),
            y: start.1.min(y),
            width: (x - start.0).abs(),
            height: (y - start.1).abs(),
        };
        let hits = hit::hit_rect(&document.spans, rect);
        self.selected = hits.first().copied();
        self.selected_spans = hits;
        self.panel_selection = None;
        self.dirty = true;
    }

    /// 结束画布框选；若拖拽位移极小则退化为单点命中。
    pub fn finish_marquee(&mut self) -> bool {
        let Some((start, end)) = self.marquee.take() else {
            return false;
        };
        self.dirty = true;
        if (end.0 - start.0).abs() < 3.0 && (end.1 - start.1).abs() < 3.0 {
            return self.hit(start.0, start.1);
        }
        !self.selected_spans.is_empty()
    }

    /// 画布命中：选中最小包含的文本块，返回是否变化。
    pub fn hit(&mut self, x: f64, y: f64) -> bool {
        let Some(document) = self.document.as_ref() else {
            return false;
        };
        let hit = hit::hit_point(&document.spans, x, y);
        let next_spans: Vec<usize> = hit.into_iter().collect();
        let cleared_panel = self.panel_selection.take().is_some();
        if hit != self.selected || next_spans != self.selected_spans || cleared_panel {
            self.selected = hit;
            self.selected_spans = next_spans;
            self.dirty = true;
            true
        } else {
            false
        }
    }

    /// 当前搜索命中对应的文本块下标（用于画布高亮与视口居中定位）。
    pub fn current_match_span_index(&self) -> Option<usize> {
        let doc = self.document.as_ref()?;
        let current_idx = self.current?;
        let current_match = self.matches.get(current_idx)?;
        let query = self.query.trim().to_lowercase();
        let fragment = current_match.fragment.trim();
        let ordered = hit::all_indices(&doc.spans);
        if ordered.is_empty() {
            return None;
        }
        // 按行归组（与 `hit::join_spans` 一致的阅读顺序），优先匹配命中所在行。
        let mut span_lines: Vec<Vec<usize>> = Vec::new();
        for index in &ordered {
            let span = &doc.spans[*index];
            let same = span_lines.last().and_then(|line| line.last()).is_some_and(|&prev_idx| {
                let prev = &doc.spans[prev_idx];
                (prev.center().1 - span.center().1).abs() <= prev.height.min(span.height) * 0.5
            });
            if same {
                span_lines.last_mut().unwrap().push(*index);
            } else {
                span_lines.push(vec![*index]);
            }
        }
        let full = self.full_text();
        let target_line_ordinal = full
            .chars()
            .take(current_match.start)
            .filter(|&c| c == '\n')
            .count();
        let pick_in_line = |line: &[usize]| -> Option<usize> {
            if !query.is_empty() {
                if let Some(&idx) = line
                    .iter()
                    .find(|&&idx| doc.spans[idx].text.to_lowercase().contains(&query))
                {
                    return Some(idx);
                }
            }
            line.first().copied()
        };
        if let Some(line) = span_lines.get(target_line_ordinal) {
            let joined = hit::join_spans(&doc.spans, line);
            if joined.trim() == fragment
                || (!query.is_empty() && joined.to_lowercase().contains(&query))
            {
                if let Some(idx) = pick_in_line(line) {
                    return Some(idx);
                }
            }
        }
        // 回退：优先选出落在同一片段且包含关键词的文本块。
        if !query.is_empty() {
            if let Some(&idx) = ordered.iter().find(|&&idx| {
                let t = doc.spans[idx].text.trim();
                !t.is_empty()
                    && fragment.contains(t)
                    && t.to_lowercase().contains(&query)
            }) {
                return Some(idx);
            }
            if let Some(&idx) = ordered
                .iter()
                .find(|&&idx| doc.spans[idx].text.to_lowercase().contains(&query))
            {
                return Some(idx);
            }
        }
        ordered.iter().copied().find(|&idx| {
            let t = doc.spans[idx].text.trim();
            !t.is_empty() && fragment.contains(t)
        })
    }

    /// 当前搜索命中对应的画布帧坐标中心点。
    pub fn current_match_focus_point(&self) -> Option<Point> {
        let doc = self.document.as_ref()?;
        let idx = self.current_match_span_index()?;
        doc.spans.get(idx).map(span_center)
    }

    /// 指定文本块的画布帧坐标中心点。
    pub fn span_focus_point(&self, index: usize) -> Option<Point> {
        self.document
            .as_ref()
            .and_then(|doc| doc.spans.get(index))
            .map(span_center)
    }

    /// 命中高亮的文本块下标（查询命中 + 当前选中/框选）。
    pub fn highlighted(&self) -> Vec<usize> {
        let Some(document) = self.document.as_ref() else {
            return Vec::new();
        };
        let query = self.query.trim().to_lowercase();
        let mut indices = Vec::new();
        for (index, span) in document.spans.iter().enumerate() {
            let matches_query = !query.is_empty() && span.text.to_lowercase().contains(&query);
            if matches_query
                || self.selected == Some(index)
                || self.selected_spans.contains(&index)
            {
                indices.push(index);
            }
        }
        indices
    }

    /// 面板里的文本行（按阅读顺序合并同一行）。
    pub fn lines(&self) -> Vec<String> {
        self.full_text()
            .split('\n')
            .map(|line| line.trim().to_owned())
            .filter(|line| !line.is_empty())
            .collect()
    }
}

/// 画布上的 OCR 高亮：查询命中用强调色，选中/框选块与当前命中加边框，框选过程绘制半透明选框。
pub fn paint_highlights(
    painter: &egui::Painter,
    view: FrameView,
    panel: &OcrPanel,
    accent: Color32,
) {
    let Some(document) = panel.document.as_ref() else {
        return;
    };
    let highlighted = panel.highlighted();
    let active_match = panel.current_match_span_index();
    for (index, span) in document.spans.iter().enumerate() {
        let rect = view.rect(span.x, span.y, span.width, span.height);
        let is_selected = panel.selected == Some(index) || panel.selected_spans.contains(&index);
        let is_active_match = active_match == Some(index);
        if is_selected || is_active_match {
            painter.rect_filled(rect, 2.0, accent.gamma_multiply(0.28));
            painter.rect_stroke(
                rect,
                2.0,
                Stroke::new(2.0, accent),
                egui::StrokeKind::Inside,
            );
        } else if highlighted.contains(&index) {
            painter.rect_filled(rect, 2.0, accent.gamma_multiply(0.16));
        }
    }
    if let Some((start, end)) = panel.marquee {
        let x0 = start.0.min(end.0);
        let y0 = start.1.min(end.1);
        let w = (end.0 - start.0).abs();
        let h = (end.1 - start.1).abs();
        if w >= 2.0 || h >= 2.0 {
            let rect = view.rect(x0, y0, w, h);
            painter.rect_filled(rect, 2.0, accent.gamma_multiply(0.14));
            painter.rect_stroke(
                rect,
                2.0,
                Stroke::new(1.5, accent),
                egui::StrokeKind::Inside,
            );
        }
    }
}

fn result_count(lines: &[String]) -> String {
    let count = lines.iter().map(|s| s.chars().count()).sum::<usize>();
    i18n::tp(
        "preview.ocr_panel.count",
        &[
            ("count", &count.to_string()),
            ("lines", &lines.len().to_string()),
        ],
    )
}

/// 面板内容（带独立标题头）。返回用户动作，由运行时执行剪贴板等副作用。
#[allow(dead_code)]
pub fn ocr_panel_ui(ui: &mut Ui, panel: &mut OcrPanel) -> OcrOutcome {
    if !panel.open {
        return OcrOutcome::None;
    }
    let mut outcome = OcrOutcome::None;
    if design::result_header(
        ui,
        "ocr",
        i18n::t("preview.ocr_panel.title"),
        i18n::t("preview.ocr_panel.close"),
    ) {
        outcome = OcrOutcome::Close;
    }
    let body = ocr_panel_body_ui(ui, panel);
    if !body.is_empty() {
        outcome = body;
    }
    outcome
}

/// 嵌入统一检视器内的 OCR 主体内容（无重复标题栏）。
pub fn ocr_panel_body_ui(ui: &mut Ui, panel: &mut OcrPanel) -> OcrOutcome {
    let palette = Palette::from_ui(ui);
    let mut outcome = OcrOutcome::None;
    ui.spacing_mut().item_spacing.y = 8.0;
    ui.label(
        RichText::new(i18n::t("preview.ocr_panel.subtitle"))
            .size(12.5)
            .color(palette.muted),
    );

    match &panel.state {
        OcrState::Idle => {
            EguiFrame::new()
                .fill(palette.panel)
                .stroke(Stroke::new(1.0, palette.line))
                .corner_radius(CornerRadius::same(12))
                .inner_margin(egui::Margin::same(14))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(
                        RichText::new(i18n::t("preview.ocr_panel.empty_hint"))
                            .size(13.0)
                            .color(palette.muted),
                    );
                    ui.add_space(6.0);
                    if design::action(ui, "right", &i18n::t("preview.ocr_panel.retry"), true)
                        .clicked()
                    {
                        outcome = OcrOutcome::Retry;
                    }
                });
            return outcome;
        }
        OcrState::Running(stage) => {
            let stage_text = stage_label(*stage);
            EguiFrame::new()
                .fill(palette.panel)
                .stroke(Stroke::new(1.0, palette.line))
                .corner_radius(CornerRadius::same(12))
                .inner_margin(egui::Margin::same(14))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(RichText::new(stage_text).color(palette.ink));
                    });
                    ui.add_space(8.0);
                    if ui
                        .button(i18n::t("preview.ocr_panel.cancel"))
                        .clicked()
                    {
                        outcome = OcrOutcome::Cancel;
                    }
                });
            return outcome;
        }
        OcrState::Failed(message) => {
            let message = message.clone();
            EguiFrame::new()
                .fill(palette.danger_soft)
                .stroke(Stroke::new(1.0, palette.danger.gamma_multiply(0.35)))
                .corner_radius(CornerRadius::same(12))
                .inner_margin(egui::Margin::same(14))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(RichText::new(message).color(palette.danger));
                    ui.add_space(6.0);
                    if design::action(ui, "right", &i18n::t("preview.ocr_panel.retry"), true)
                        .clicked()
                    {
                        outcome = OcrOutcome::Retry;
                    }
                });
            return outcome;
        }
        OcrState::Ready => {}
    }

    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        let search = ui
            .allocate_ui_with_layout(
                egui::vec2((ui.available_width() - 68.0).max(40.0), 32.0),
                egui::Layout::top_down(egui::Align::Min),
                |ui| {
                    let hint = i18n::t("preview.ocr_panel.search");
                    design::search(
                        ui,
                        ui.make_persistent_id("ocr-query"),
                        &mut panel.query,
                        hint.clone(),
                        hint,
                    )
                },
            )
            .inner;
        if panel.focus_search {
            search.request_focus();
            panel.focus_search = false;
        }
        if search.changed() {
            panel.run_search();
            if let Some(point) = panel.current_match_focus_point() {
                outcome = OcrOutcome::FocusPoint(point);
            }
        }
        let search_enter = (search.has_focus() || search.lost_focus())
            && ui.input(|input| input.key_pressed(egui::Key::Enter));
        if search_enter && !panel.matches.is_empty() {
            let shift = ui.input(|input| input.modifiers.shift);
            if shift {
                panel.prev_match();
            } else {
                panel.next_match();
            }
            search.request_focus();
            if let Some(point) = panel.current_match_focus_point() {
                outcome = OcrOutcome::FocusPoint(point);
            }
        }
        if design::icon_button(ui, "up", &i18n::t("preview.ocr_panel.prev")).clicked() {
            panel.prev_match();
            if let Some(point) = panel.current_match_focus_point() {
                outcome = OcrOutcome::FocusPoint(point);
            }
        }
        if design::icon_button(ui, "down", &i18n::t("preview.ocr_panel.next")).clicked() {
            panel.next_match();
            if let Some(point) = panel.current_match_focus_point() {
                outcome = OcrOutcome::FocusPoint(point);
            }
        }
    });

    let lines = panel.lines();
    if panel.query.trim().is_empty() {
        design::status_badge(ui, &result_count(&lines), BadgeTone::Neutral);
    } else if panel.matches.is_empty() {
        design::status_badge(ui, &i18n::t("preview.ocr_panel.no_match"), BadgeTone::Warning);
    } else {
        let current = panel.current.map_or(0, |index| index + 1);
        let text = i18n::tp(
            "preview.ocr_panel.match_count",
            &[
                ("current", &current.to_string()),
                ("total", &panel.matches.len().to_string()),
            ],
        );
        design::status_badge(ui, &text, BadgeTone::Accent);
    }

    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = egui::vec2(6.0, 6.0);
        if design::action(ui, "copy", &i18n::t("preview.action.copy_all"), true).clicked() {
            outcome = OcrOutcome::CopyAll;
        }
        let has_selected = panel.selected_text().is_some();
        if ui
            .add_enabled(
                has_selected,
                egui::Button::new(i18n::t("preview.ocr_panel.copy_selected")),
            )
            .clicked()
        {
            outcome = OcrOutcome::CopySelected;
        }
        if let Some(fragment) = panel.current_fragment() {
            let label = i18n::t("preview.ocr_panel.copy_fragment");
            let label = if fragment.chars().count() > 14 {
                format!("{label}…")
            } else {
                label
            };
            if ui
                .button(label)
                .on_hover_text(fragment.to_owned())
                .clicked()
            {
                outcome = OcrOutcome::CopyFragment(fragment.to_owned());
            }
        }
    });

    if let Some(fragment) = panel.current_fragment() {
        EguiFrame::new()
            .fill(palette.accent_soft)
            .stroke(Stroke::new(1.0, palette.accent.gamma_multiply(0.35)))
            .corner_radius(CornerRadius::same(9))
            .inner_margin(egui::Margin::symmetric(10, 7))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(RichText::new(fragment).strong().color(palette.accent));
            });
    }

    ui.label(
        RichText::new(i18n::t("preview.ocr_panel.selection_hint"))
            .size(12.0)
            .color(palette.muted),
    );

    ui.label(
        RichText::new(i18n::t("preview.ocr_panel.text"))
            .strong()
            .size(13.0)
            .color(palette.ink),
    );
    // 全文只读可选文本区：支持光标拖选任意子串/跨行片段与 Ctrl/Cmd+C 直接复制。
    let full_text = panel.full_text();
    let full_text_height = (ui.available_height() * 0.4).clamp(72.0, 140.0);
    EguiFrame::new()
        .fill(palette.panel)
        .stroke(Stroke::new(1.0, palette.line))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(egui::Margin::same(8))
        .show(ui, |ui| {
            egui::ScrollArea::vertical()
                .id_salt("ocr-full-text-scroll")
                .auto_shrink([false, true])
                .max_height(full_text_height)
                .show(ui, |ui| {
                    let mut read_only = full_text.as_str();
                    let output = egui::TextEdit::multiline(&mut read_only)
                        .id(ui.make_persistent_id("ocr-full-text"))
                        .frame(EguiFrame::NONE)
                        .desired_width(f32::INFINITY)
                        .desired_rows(3)
                        .hint_text(i18n::t("preview.ocr_panel.text"))
                        .show(ui);
                    if let Some(range) = output.cursor_range {
                        let chars = range.as_sorted_char_range();
                        let start: usize = chars.start.into();
                        let end: usize = chars.end.into();
                        if start < end {
                            let picked: String = full_text
                                .chars()
                                .skip(start)
                                .take(end - start)
                                .collect();
                            if !picked.trim().is_empty()
                                && (output.response.has_focus()
                                    || output.response.dragged()
                                    || output.response.clicked())
                                && panel.panel_selection.as_deref() != Some(picked.as_str())
                            {
                                panel.panel_selection = Some(picked);
                                panel.dirty = true;
                            }
                        } else if output.response.has_focus() && panel.panel_selection.is_some() {
                            panel.panel_selection = None;
                            panel.dirty = true;
                        }
                    }
                });
        });

    design::results(ui, |ui| {
        let copy_tip = i18n::t("preview.action.copy");
        for line in &lines {
            let selected = panel.is_line_selected(line);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                let text_w = (ui.available_width() - 32.0).max(80.0);
                let response = ui
                    .allocate_ui_with_layout(
                        egui::vec2(text_w, 22.0),
                        egui::Layout::top_down(egui::Align::LEFT),
                        |ui| ui.selectable_label(selected, line),
                    )
                    .inner;
                if response.clicked() {
                    if let Some(document) = panel.document.as_ref() {
                        if let Some(span) = document.spans.iter().position(|span| {
                            line.contains(span.text.trim()) && !span.text.trim().is_empty()
                        }) {
                            outcome = OcrOutcome::Select(span);
                        }
                    }
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if design::icon_button_with_tip(ui, "copy", &copy_tip, &copy_tip).clicked() {
                        outcome = OcrOutcome::CopyFragment(line.clone());
                    }
                });
            });
        }
    });
    outcome
}

/// 本模块不建立网络连接（离线识别约束）；供测试断言。
pub fn offline_only() -> bool {
    true
}

/// 画布点选时的帧坐标辅助：把屏幕点转换到帧坐标后调用 `hit`。
pub fn hit_at(view: FrameView, panel: &mut OcrPanel, screen: egui::Pos2) -> bool {
    let (x, y) = view.to_frame(screen);
    panel.hit(x, y)
}

/// 文本块的近似中心（帧坐标），用于「下一条」聚焦。
pub fn span_center(span: &crate::ocr::hit::TextSpan) -> Point {
    Point {
        x: span.x + span.width / 2.0,
        y: span.y + span.height / 2.0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ocr::hit::TextSpan;

    fn document() -> OcrDocument {
        OcrDocument {
            spans: vec![
                TextSpan {
                    text: "第一行 hello".into(),
                    x: 10.0,
                    y: 10.0,
                    width: 120.0,
                    height: 20.0,
                },
                TextSpan {
                    text: "第二行 world".into(),
                    x: 10.0,
                    y: 40.0,
                    width: 120.0,
                    height: 20.0,
                },
            ],
            full_text: "第一行 hello\n第二行 world".into(),
        }
    }

    #[test]
    fn result_count_uses_characters_and_visible_lines() {
        let mut panel = OcrPanel::new();
        panel.set_document(document());
        let label = result_count(&panel.lines());
        assert!(label.contains("18") && label.contains('2'));
        assert!(!label.contains('{'));
    }

    #[test]
    fn search_navigates_and_copies_the_matching_line() {
        let mut panel = OcrPanel::new();
        panel.set_document(document());
        panel.set_query("world".into());
        assert_eq!(panel.matches.len(), 1);
        assert_eq!(panel.current, Some(0));
        assert_eq!(panel.current_fragment(), Some("第二行 world"));
        assert_eq!(panel.selected_text().as_deref(), Some("第二行 world"));

        panel.set_query("行".into());
        assert_eq!(panel.matches.len(), 2);
        panel.next_match();
        assert_eq!(panel.current, Some(1));
        panel.prev_match();
        assert_eq!(panel.current, Some(0));
        panel.prev_match();
        assert_eq!(panel.current, Some(1));
    }

    #[test]
    fn empty_query_and_missing_text_fail_readably() {
        let mut panel = OcrPanel::new();
        panel.set_document(OcrDocument {
            spans: Vec::new(),
            full_text: "   ".into(),
        });
        assert!(matches!(panel.state, OcrState::Failed(_)));
        assert!(panel.all_text().is_none());

        let mut panel = OcrPanel::new();
        panel.set_document(document());
        panel.set_query("不存在".into());
        assert!(panel.matches.is_empty());
        assert_eq!(panel.current, None);
        assert_eq!(panel.current_fragment(), None);
    }

    #[test]
    fn hit_selects_the_smallest_span_and_copy_selected_prefers_it() {
        let mut panel = OcrPanel::new();
        panel.set_document(document());
        assert!(panel.hit(20.0, 50.0));
        assert_eq!(panel.selected, Some(1));
        assert_eq!(panel.selected_text().as_deref(), Some("第二行 world"));
        assert!(panel.hit(400.0, 400.0));
        assert_eq!(panel.selected, None);
    }

    #[test]
    fn transform_remaps_spans_and_keeps_text() {
        let mut panel = OcrPanel::new();
        panel.set_document(document());
        panel.remap(FrameTransform::RotateCw { height: 100.0 });
        let doc = panel.document.as_ref().unwrap();
        assert_eq!(doc.full_text, "第一行 hello\n第二行 world");
        assert_eq!((doc.spans[0].x, doc.spans[0].y), (70.0, 10.0));
        assert_eq!((doc.spans[0].width, doc.spans[0].height), (20.0, 120.0));
    }

    #[test]
    fn ocr_panel_has_no_network_code() {
        let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src/ui/ocr/mod.rs");
        let src = std::fs::read_to_string(path).unwrap();
        let code = src.split("#[cfg(test)]").next().unwrap_or(&src);
        let banned = [
            ["ure", "q"].concat(),
            ["req", "west"].concat(),
            ["Tcp", "Stream"].concat(),
        ];
        for token in banned {
            assert!(!code.contains(&token), "ui/ocr must stay offline: {token}");
        }
        assert!(offline_only());
    }

    #[test]
    fn marquee_drag_selects_cross_line_spans_in_reading_order() {
        let mut panel = OcrPanel::new();
        panel.set_document(document());
        panel.begin_marquee(5.0, 5.0);
        panel.update_marquee(140.0, 65.0);
        assert!(panel.finish_marquee());
        assert_eq!(panel.selected_spans, vec![0, 1]);
        assert_eq!(
            panel.selected_text().as_deref(),
            Some("第一行 hello\n第二行 world")
        );
    }

    #[test]
    fn stage_updates_and_cancel_restore_usable_state() {
        let mut panel = OcrPanel::new();
        panel.start();
        assert_eq!(panel.state, OcrState::Running(OcrStage::Preparing));
        panel.set_stage(OcrStage::Recognizing);
        assert_eq!(panel.state, OcrState::Running(OcrStage::Recognizing));
        panel.cancel();
        assert_eq!(panel.state, OcrState::Idle);
    }

    #[test]
    fn current_match_focus_point_tracks_navigation() {
        let mut panel = OcrPanel::new();
        panel.set_document(document());
        panel.set_query("行".into());
        assert_eq!(panel.current_match_span_index(), Some(0));
        let first = panel.current_match_focus_point().unwrap();
        panel.next_match();
        assert_eq!(panel.current_match_span_index(), Some(1));
        let second = panel.current_match_focus_point().unwrap();
        assert!(second.y > first.y);
    }

    #[test]
    fn multi_span_marquee_highlights_every_covered_panel_line() {
        let mut panel = OcrPanel::new();
        panel.set_document(document());
        panel.begin_marquee(5.0, 5.0);
        panel.update_marquee(140.0, 65.0);
        assert!(panel.finish_marquee());
        let lines = panel.lines();
        assert_eq!(lines.len(), 2);
        assert!(panel.is_line_selected(&lines[0]));
        assert!(
            panel.is_line_selected(&lines[1]),
            "框选跨越多行时右侧面板所有对应行均应高亮"
        );
    }

    #[test]
    fn cancel_restores_existing_document_search_matches() {
        let mut panel = OcrPanel::new();
        panel.set_document(document());
        panel.set_query("world".into());
        assert_eq!(panel.matches.len(), 1);
        panel.start();
        assert!(panel.matches.is_empty());
        panel.cancel();
        assert_eq!(panel.state, OcrState::Ready);
        assert_eq!(panel.matches.len(), 1);
        assert_eq!(panel.current, Some(0));
    }
}
