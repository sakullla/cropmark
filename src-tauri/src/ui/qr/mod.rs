//! 原生二维码面板（R11）。
//!
//! 解码与复制校验复用 `crate::qr`；面板只负责展示、选中与把复制动作交给
//! 运行时。识别结果不自动打开链接，也不自动写剪贴板。

use std::sync::OnceLock;

use egui::{Color32, CornerRadius, Frame as EguiFrame, RichText, Stroke, Ui};

use crate::capture::buffer::Frame;
use crate::i18n;
use crate::qr::{self as core, QrCode, QrPayload, QrRuntime};
use crate::ui::design;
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
    /// 待用户二次确认后打开的 http(s) 链接（绝不自动跳转）。
    pub confirm_open_url: Option<String>,
    dirty: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QrOutcome {
    None,
    Close,
    Copy(String),
    OpenUrl(String),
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
        self.confirm_open_url = None;
        self.dirty = true;
    }

    pub fn show(&mut self) {
        self.open = true;
        self.dirty = true;
    }

    pub fn close(&mut self) {
        self.open = false;
        self.confirm_open_url = None;
        self.dirty = true;
    }

    pub fn start(&mut self) {
        self.open = true;
        self.state = QrState::Running;
        self.codes.clear();
        self.selected = 0;
        self.failure = None;
        self.confirm_open_url = None;
        self.dirty = true;
    }

    pub fn set_payload(&mut self, payload: QrPayload) {
        self.codes = payload.codes;
        self.state = QrState::Ready;
        self.selected = 0;
        self.confirm_open_url = None;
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
        self.confirm_open_url = None;
        self.dirty = true;
    }

    /// 旋转/裁剪后旧内容与矩形都已过期，清空缓存等下一次识别。
    #[allow(dead_code)]
    pub fn invalidate(&mut self) {
        self.state = QrState::Idle;
        self.codes.clear();
        self.failure = None;
        self.selected = 0;
        self.confirm_open_url = None;
        runtime().store_contents(None);
        self.dirty = true;
    }

    /// R7: 旋转、翻转或裁剪后按 `FrameTransform` 重映射已有二维码定位框，
    /// 裁剪到框外则移除该码，并同步更新运行时允许复制的二维码内容白名单。
    pub fn remap(
        &mut self,
        transform: crate::annotate::FrameTransform,
        new_width: u32,
        new_height: u32,
    ) {
        if self.state != QrState::Ready || self.codes.is_empty() {
            return;
        }
        let remapped = core::remap_codes(&self.codes, transform, new_width, new_height);
        self.codes = remapped;
        self.confirm_open_url = None;
        if self.codes.is_empty() {
            self.selected = 0;
            self.failure = Some(core::QrError::NoCode.user_message());
            runtime().store_contents(None);
        } else {
            self.selected = self.selected.min(self.codes.len() - 1);
            self.failure = None;
            let contents: Vec<String> = self.codes.iter().map(|code| code.text.clone()).collect();
            runtime().store_contents(Some(contents));
        }
        self.dirty = true;
    }

    /// 保存当前二维码识别状态快照（供预览统一撤销栈无损还原）。
    pub fn snapshot(&self) -> (QrState, Vec<QrCode>, Option<String>) {
        (self.state, self.codes.clone(), self.failure.clone())
    }

    /// 从统一撤销栈快照还原二维码识别状态与复制白名单。
    pub fn restore(&mut self, state: QrState, codes: Vec<QrCode>, failure: Option<String>) {
        self.state = state;
        self.codes = codes;
        self.failure = failure;
        self.selected = if self.codes.is_empty() {
            0
        } else {
            self.selected.min(self.codes.len() - 1)
        };
        self.confirm_open_url = None;
        if self.state == QrState::Ready && !self.codes.is_empty() {
            let contents: Vec<String> = self.codes.iter().map(|code| code.text.clone()).collect();
            runtime().store_contents(Some(contents));
        } else {
            runtime().store_contents(None);
        }
        self.dirty = true;
    }

    pub fn selected_code(&self) -> Option<&QrCode> {
        self.codes.get(self.selected)
    }

    pub fn select(&mut self, index: usize) {
        if index < self.codes.len() {
            self.selected = index;
            self.confirm_open_url = None;
            self.dirty = true;
        }
    }

    /// 画布点选命中检测（帧坐标）：选中包含该点的最小二维码框，返回是否命中。
    pub fn hit_at(&mut self, x: f64, y: f64) -> bool {
        let hit = self
            .codes
            .iter()
            .enumerate()
            .filter_map(|(index, code)| {
                if code.width <= 0 || code.height <= 0 {
                    return None;
                }
                let x0 = f64::from(code.x);
                let y0 = f64::from(code.y);
                let w = f64::from(code.width);
                let h = f64::from(code.height);
                (x >= x0 && x <= x0 + w && y >= y0 && y <= y0 + h).then_some((index, w * h))
            })
            .min_by(|(_, a), (_, b)| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal))
            .map(|(index, _)| index);
        if let Some(index) = hit {
            if self.selected != index {
                self.selected = index;
                self.confirm_open_url = None;
                self.dirty = true;
            }
            true
        } else {
            false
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
                .stroke(Stroke::NONE)
                .corner_radius(CornerRadius::same(10))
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
                .stroke(Stroke::NONE)
                .corner_radius(CornerRadius::same(10))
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
            .corner_radius(CornerRadius::same(10))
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

    let multiple = panel.codes.len() > 1;
    ui.horizontal(|ui| {
        ui.label(
            RichText::new(i18n::t("preview.qr_panel.text"))
                .strong()
                .size(13.0)
                .color(palette.ink),
        );
        if multiple {
            ui.label(
                RichText::new(panel.codes.len().to_string())
                    .size(12.0)
                    .color(palette.muted),
            );
        }
    });
    // 复制入口放在列表之前：单码只提供单一主复制按钮，多码提供复制全部与复制所选。
    if let Some(code) = panel.selected_code().cloned() {
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = egui::vec2(6.0, 6.0);
            if multiple {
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
            } else if design::action(ui, "copy", &i18n::t("preview.qr_panel.copy"), true).clicked()
            {
                outcome = QrOutcome::Copy(code.text.clone());
            }
        });
    }
    if let Some(url) = panel.confirm_open_url.clone() {
        EguiFrame::new()
            .fill(palette.accent_soft)
            .stroke(Stroke::NONE)
            .corner_radius(CornerRadius::same(10))
            .inner_margin(egui::Margin::same(10))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.spacing_mut().item_spacing.y = 6.0;
                ui.label(
                    RichText::new(i18n::t("preview.qr_panel.open_confirm_title"))
                        .strong()
                        .size(12.5)
                        .color(palette.ink),
                );
                ui.add(
                    egui::Label::new(
                        RichText::new(&url)
                            .monospace()
                            .size(12.0)
                            .color(palette.accent),
                    )
                    .wrap(),
                );
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    if ui
                        .add(
                            design::primary(ui, i18n::t("preview.qr_panel.open_confirm"))
                                .min_size(egui::vec2(68.0, 26.0)),
                        )
                        .clicked()
                    {
                        panel.confirm_open_url = None;
                        panel.dirty = true;
                        outcome = QrOutcome::OpenUrl(url.clone());
                    }
                    if ui.button(i18n::t("preview.crop.cancel")).clicked() {
                        panel.confirm_open_url = None;
                        panel.dirty = true;
                    }
                });
            });
    }

    design::results(ui, |ui| {
        let codes = panel.codes.clone();
        let copy_tip = i18n::t("preview.qr_panel.copy");
        let open_tip = i18n::t("preview.qr_panel.open_url");
        for (index, code) in codes.iter().enumerate() {
            if index > 0 {
                ui.add_space(4.0);
                let y = ui.cursor().top();
                let left = ui.min_rect().left();
                let right = left + ui.available_width();
                ui.painter().line_segment(
                    [egui::pos2(left, y), egui::pos2(right, y)],
                    Stroke::new(1.0, palette.line),
                );
                ui.add_space(4.0);
            }
            let selected = panel.selected == index;
            let structured = core::parse_structured(&code.text);
            let fields = structured.copyable_fields();
            let valid_url = crate::system::opener::validate_url(&code.text)
                .ok()
                .map(str::to_owned);
            let show_inline_copy = multiple;
            let buttons_w =
                if show_inline_copy { 32.0 } else { 0.0 } + if valid_url.is_some() { 32.0 } else { 0.0 };
            if !matches!(structured, core::QrStructured::Text) {
                ui.label(
                    RichText::new(i18n::t(structured.kind_label_key()))
                        .size(11.5)
                        .color(palette.muted),
                );
            }
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                let text_w = (ui.available_width() - buttons_w).max(60.0);
                let response = ui
                    .allocate_ui_with_layout(
                        egui::vec2(text_w, 22.0),
                        egui::Layout::top_down(egui::Align::LEFT),
                        |ui| ui.selectable_label(selected && multiple, &code.text),
                    )
                    .inner;
                if response.clicked() {
                    panel.select(index);
                }
                if show_inline_copy || valid_url.is_some() {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if show_inline_copy
                            && design::icon_button_with_tip(ui, "copy", &copy_tip, &copy_tip)
                                .clicked()
                        {
                            panel.select(index);
                            outcome = QrOutcome::Copy(code.text.clone());
                        }
                        if let Some(url) = valid_url {
                            if design::icon_button_with_tip(ui, "export", &open_tip, &open_tip)
                                .clicked()
                            {
                                panel.select(index);
                                panel.confirm_open_url = Some(url);
                                panel.dirty = true;
                            }
                        }
                    });
                }
            });
            if !fields.is_empty() {
                ui.indent(("qr-structured-fields", index), |ui| {
                    ui.spacing_mut().item_spacing.y = 4.0;
                    for field in fields {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 6.0;
                            ui.label(
                                RichText::new(i18n::t(field.label_key))
                                    .size(11.5)
                                    .color(palette.muted),
                            );
                            let value_w = (ui.available_width() - 68.0).max(50.0);
                            ui.allocate_ui_with_layout(
                                egui::vec2(value_w, 20.0),
                                egui::Layout::left_to_right(egui::Align::Center),
                                |ui| {
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(&field.value)
                                                .monospace()
                                                .size(12.0)
                                                .color(palette.ink),
                                        )
                                        .truncate(),
                                    );
                                },
                            );
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if field.primary_copy {
                                        if ui
                                            .small_button(i18n::t("preview.qr_panel.copy"))
                                            .on_hover_text(&field.value)
                                            .clicked()
                                        {
                                            panel.select(index);
                                            outcome = QrOutcome::Copy(field.value.clone());
                                        }
                                    } else if design::icon_button_with_tip(
                                        ui,
                                        "copy",
                                        &copy_tip,
                                        &copy_tip,
                                    )
                                    .clicked()
                                    {
                                        panel.select(index);
                                        outcome = QrOutcome::Copy(field.value.clone());
                                    }
                                },
                            );
                        });
                    }
                });
            }
        }
    });

    outcome
}
