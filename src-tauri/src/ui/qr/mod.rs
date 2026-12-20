//! 原生二维码面板（R11）。
//!
//! 解码与复制校验复用 `crate::qr`；面板只负责展示、选中与把复制动作交给
//! 运行时。识别结果不自动打开链接，也不自动写剪贴板。

use std::sync::OnceLock;

use egui::{Color32, CornerRadius, Frame as EguiFrame, RichText, Stroke, Ui};

use crate::capture::buffer::Frame;
use crate::i18n;
use crate::qr::{self as core, QrCode, QrPayload, QrRuntime};
use crate::ui::design::{self, BadgeTone};
use crate::ui::theme::Palette;

use super::annotation::FrameView;

/// 进程级二维码运行时，跨预览会话复用。
pub fn runtime() -> &'static QrRuntime {
    static RUNTIME: OnceLock<QrRuntime> = OnceLock::new();
    RUNTIME.get_or_init(QrRuntime::default)
}

/// 识别当前帧（阻塞；由运行时放到后台线程）。
pub fn recognize(frame: &Frame) -> Result<QrPayload, String> {
    core::recognize(runtime(), frame)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum QrState {
    #[default]
    Idle,
    Running,
    Ready,
}

/// 二维码面板状态。
#[derive(Debug, Clone, Default)]
pub struct QrPanel {
    pub open: bool,
    pub state: QrState,
    pub codes: Vec<QrCode>,
    pub selected: usize,
    pub failure: Option<String>,
    dirty: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QrOutcome {
    None,
    Close,
    Copy(String),
    Retry,
}

impl QrOutcome {
    pub fn is_empty(&self) -> bool {
        matches!(self, Self::None)
    }
}

impl QrPanel {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn take_dirty(&mut self) -> bool {
        std::mem::take(&mut self.dirty)
    }

    pub fn reset(&mut self) {
        self.state = QrState::Idle;
        self.codes.clear();
        self.selected = 0;
        self.failure = None;
        self.dirty = true;
    }

    pub fn show(&mut self) {
        self.open = true;
        self.dirty = true;
    }

    pub fn close(&mut self) {
        self.open = false;
        self.dirty = true;
    }

    pub fn start(&mut self) {
        self.open = true;
        self.state = QrState::Running;
        self.codes.clear();
        self.selected = 0;
        self.failure = None;
        self.dirty = true;
    }

    pub fn set_payload(&mut self, payload: QrPayload) {
        self.codes = payload.codes;
        self.state = QrState::Ready;
        self.selected = 0;
        self.failure = if self.codes.is_empty() {
            Some(core::QrError::NoCode.user_message())
        } else {
            None
        };
        self.dirty = true;
    }

    pub fn fail(&mut self, message: impl Into<String>) {
        self.state = QrState::Ready;
        self.codes.clear();
        self.failure = Some(message.into());
        self.dirty = true;
    }

    /// 旋转/裁剪后旧内容与矩形都已过期，清空缓存等下一次识别。
    pub fn invalidate(&mut self) {
        self.state = QrState::Idle;
        self.codes.clear();
        self.failure = None;
        self.selected = 0;
        self.dirty = true;
    }

    pub fn selected_code(&self) -> Option<&QrCode> {
        self.codes.get(self.selected)
    }

    pub fn select(&mut self, index: usize) {
        if index < self.codes.len() {
            self.selected = index;
            self.dirty = true;
        }
    }
}

/// 画布上的码身矩形高亮。
pub fn paint_highlights(
    painter: &egui::Painter,
    view: FrameView,
    panel: &QrPanel,
    accent: Color32,
) {
    for (index, code) in panel.codes.iter().enumerate() {
        if code.width <= 0 || code.height <= 0 {
            continue;
        }
        let rect = view.rect(
            f64::from(code.x),
            f64::from(code.y),
            f64::from(code.width),
            f64::from(code.height),
        );
        let stroke = if index == panel.selected {
            Stroke::new(2.5, accent)
        } else {
            Stroke::new(1.5, accent.gamma_multiply(0.7))
        };
        painter.rect_filled(rect, 2.0, accent.gamma_multiply(0.10));
        painter.rect_stroke(rect, 2.0, stroke, egui::StrokeKind::Inside);
    }
}

#[allow(dead_code)]
pub fn qr_panel_ui(ui: &mut Ui, panel: &mut QrPanel) -> QrOutcome {
    if !panel.open {
        return QrOutcome::None;
    }
    let mut outcome = QrOutcome::None;
    if design::result_header(
        ui,
        "qr",
        i18n::t("preview.qr_panel.title"),
        i18n::t("preview.qr_panel.close"),
    ) {
        outcome = QrOutcome::Close;
    }
    let body = qr_panel_body_ui(ui, panel);
    if !body.is_empty() {
        outcome = body;
    }
    outcome
}

/// 嵌入统一检视器内的二维码识别主体（无重复标题栏）。
pub fn qr_panel_body_ui(ui: &mut Ui, panel: &mut QrPanel) -> QrOutcome {
    let palette = Palette::from_ui(ui);
    let mut outcome = QrOutcome::None;
    ui.spacing_mut().item_spacing.y = 8.0;

    match panel.state {
        QrState::Running => {
            EguiFrame::new()
                .fill(palette.panel)
                .stroke(Stroke::new(1.0, palette.line))
                .corner_radius(CornerRadius::same(12))
                .inner_margin(egui::Margin::same(14))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(
                            RichText::new(i18n::t("preview.note.qr_running")).color(palette.ink),
                        );
                    });
                });
            return outcome;
        }
        QrState::Idle => {
            EguiFrame::new()
                .fill(palette.panel)
                .stroke(Stroke::new(1.0, palette.line))
                .corner_radius(CornerRadius::same(12))
                .inner_margin(egui::Margin::same(14))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(
                        RichText::new(i18n::t("preview.note.qr_hint"))
                            .size(13.0)
                            .color(palette.muted),
                    );
                    ui.add_space(6.0);
                    if design::action(ui, "right", &i18n::t("preview.ocr_panel.retry"), true)
                        .clicked()
                    {
                        outcome = QrOutcome::Retry;
                    }
                });
            return outcome;
        }
        QrState::Ready => {}
    }

    if let Some(message) = panel.failure.clone() {
        EguiFrame::new()
            .fill(palette.danger_soft)
            .stroke(Stroke::new(1.0, palette.danger.gamma_multiply(0.35)))
            .corner_radius(CornerRadius::same(12))
            .inner_margin(egui::Margin::same(14))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(RichText::new(message).color(palette.danger));
                ui.add_space(6.0);
                if design::action(ui, "right", &i18n::t("preview.ocr_panel.retry"), true).clicked()
                {
                    outcome = QrOutcome::Retry;
                }
            });
        return outcome;
    }

    ui.horizontal(|ui| {
        ui.label(
            RichText::new(i18n::t("preview.qr_panel.text"))
                .strong()
                .size(13.0)
                .color(palette.ink),
        );
        design::status_badge(ui, &panel.codes.len().to_string(), BadgeTone::Accent);
    });
    // 复制入口放在列表之前：长结果列表会占满面板高度，按钮必须在可见区域。
    if let Some(code) = panel.selected_code().cloned() {
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = egui::vec2(6.0, 6.0);
            if design::action(ui, "copy", &i18n::t("preview.action.copy_all"), true).clicked() {
                let text = panel
                    .codes
                    .iter()
                    .map(|code| code.text.as_str())
                    .collect::<Vec<_>>()
                    .join("\n");
                if !text.trim().is_empty() {
                    outcome = QrOutcome::Copy(text);
                }
            }
            if ui
                .button(i18n::t("preview.ocr_panel.copy_selected"))
                .clicked()
            {
                outcome = QrOutcome::Copy(code.text.clone());
            }
        });
    }
    design::results(ui, |ui| {
        let codes = panel.codes.clone();
        for (index, code) in codes.iter().enumerate() {
            let selected = panel.selected == index;
            if ui
                .selectable_label(selected && codes.len() > 1, &code.text)
                .clicked()
            {
                panel.select(index);
            }
        }
    });

    outcome
}

#[cfg(test)]
mod tests {
    use super::*;

    fn code(text: &str, x: i32, y: i32) -> QrCode {
        QrCode {
            text: text.into(),
            x,
            y,
            width: 100,
            height: 100,
        }
    }

    #[test]
    fn payload_selects_first_code_and_reports_selection() {
        let mut panel = QrPanel::new();
        panel.set_payload(QrPayload {
            contents: vec!["https://a".into(), "b".into()],
            codes: vec![code("https://a", 10, 20), code("b", 200, 20)],
        });
        assert_eq!(panel.state, QrState::Ready);
        assert_eq!(panel.selected_code().unwrap().text, "https://a");
        panel.select(1);
        assert_eq!(panel.selected_code().unwrap().text, "b");
        panel.select(9);
        assert_eq!(panel.selected, 1);
    }

    #[test]
    fn empty_result_is_a_readable_failure_not_a_copy() {
        let mut panel = QrPanel::new();
        panel.set_payload(QrPayload {
            contents: Vec::new(),
            codes: Vec::new(),
        });
        assert!(panel.failure.is_some());
        assert!(panel.selected_code().is_none());
        panel.fail("boom");
        assert_eq!(panel.failure.as_deref(), Some("boom"));
        panel.invalidate();
        assert_eq!(panel.state, QrState::Idle);
        assert!(panel.failure.is_none());
    }
}
