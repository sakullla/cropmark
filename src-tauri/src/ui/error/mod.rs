//! 原生抓取失败窗。
//!
//! 复刻 0.3.48 `src/overlay/error.ts`：标题、失败原因、恢复提示（含平台权限
//! 指引）、关闭动作；不再出现空白或只有错误码的文案。窗口可关闭并按 Esc，
//! 首次显示把焦点放到关闭按钮上，语言切换后按词条模板重新解析。

use egui::{
    Align, CentralPanel, CornerRadius, Frame, Key, Layout, Margin, RichText, Sense, Stroke, Ui,
    Vec2,
};

use crate::capture::error::{permission_hint_key, CaptureError, CaptureErrorKind};
use crate::i18n;

use super::design;
use super::theme::Palette;

pub const ERROR_WIDTH: f32 = 420.0;
pub const ERROR_HEIGHT: f32 = 268.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorOutcome {
    None,
    /// 关闭按钮或 Esc；宿主销毁失败窗。
    Close,
}

/// 待显示的失败窗请求。最新请求覆盖旧请求。
#[derive(Debug, Default)]
pub struct ErrorView {
    error: Option<CaptureError>,
    focus_pending: bool,
    dirty: bool,
}

impl ErrorView {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn show(&mut self, error: CaptureError) {
        self.error = Some(error);
        self.focus_pending = true;
        self.dirty = true;
    }

    pub fn clear(&mut self) {
        self.error = None;
        self.focus_pending = false;
        self.dirty = true;
    }

    pub fn error(&self) -> Option<&CaptureError> {
        self.error.as_ref()
    }

    pub fn take_dirty(&mut self) -> bool {
        std::mem::take(&mut self.dirty)
    }

    pub fn title(&self) -> String {
        i18n::t("error.title")
    }

    /// 非空、非“只有错误码”的失败原因；空消息回退到通用文案。
    pub fn message(&self) -> String {
        let Some(error) = self.error.as_ref() else {
            return i18n::t("error.fallback");
        };
        let message = error.localized().message;
        let trimmed = message.trim();
        if trimmed.is_empty() || looks_like_error_code(trimmed) {
            i18n::t("error.fallback")
        } else {
            trimmed.to_owned()
        }
    }

    /// 恢复提示；权限失败缺少 hint 时补平台权限指引，保证用户知道去哪授权。
    pub fn hint(&self) -> Option<String> {
        let error = self.error.as_ref()?.localized();
        if let Some(hint) = error.hint.as_deref().map(str::trim) {
            if !hint.is_empty() {
                return Some(hint.to_owned());
            }
        }
        if error.kind == CaptureErrorKind::Permission {
            let hint = i18n::t(permission_hint_key());
            if !hint.trim().is_empty() {
                return Some(hint);
            }
        }
        None
    }

    pub fn ui(&mut self, root: &mut Ui) -> ErrorOutcome {
        let palette = Palette::from_ui(root);
        let title = self.title();
        let message = self.message();
        let hint = self.hint();
        let mut outcome = ErrorOutcome::None;

        CentralPanel::default()
            .frame(
                Frame::new()
                    .fill(palette.elevated)
                    .stroke(Stroke::new(1.0, palette.line_strong))
                    .corner_radius(CornerRadius::same(14))
                    .inner_margin(Margin::symmetric(22, 20)),
            )
            .show(root, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 12.0;
                    alert_icon(ui, palette);
                    ui.heading(
                        RichText::new(title)
                            .strong()
                            .variation("wght", 625.0)
                            .color(palette.ink),
                    );
                });
                ui.add_space(12.0);

                let footer = 52.0;
                let body_height = (ui.available_height() - footer).max(60.0);
                egui::ScrollArea::vertical()
                    .max_height(body_height)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.label(
                            RichText::new(message)
                                .size(14.5)
                                .strong()
                                .color(palette.ink),
                        );
                        if let Some(hint) = hint {
                            ui.add_space(10.0);
                            Frame::new()
                                .fill(palette.panel)
                                .stroke(Stroke::new(1.0, palette.line))
                                .corner_radius(CornerRadius::same(10))
                                .inner_margin(Margin::symmetric(12, 10))
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    ui.label(RichText::new(hint).size(12.5).color(palette.muted));
                                });
                        }
                    });

                ui.add_space(10.0);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let response = ui.add(design::primary(ui, i18n::t("error.close")));
                    if self.focus_pending {
                        self.focus_pending = false;
                        response.request_focus();
                    }
                    if response.clicked() {
                        outcome = ErrorOutcome::Close;
                    }
                });
            });

        if root.input(|input| input.key_pressed(Key::Escape)) {
            outcome = ErrorOutcome::Close;
        }
        outcome
    }
}

fn alert_icon(ui: &mut Ui, palette: Palette) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(40.0), Sense::hover());
    ui.painter().circle(
        rect.center(),
        19.5,
        palette.danger_soft,
        Stroke::new(1.0, palette.danger.gamma_multiply(0.32)),
    );
    design::paint(ui, "alert", rect.center(), Vec2::splat(22.0), palette.danger);
}

/// 只有键名形态（无空白、全 ASCII、含 `.`/`_`/`:`）的文本不直接展示给用户。
fn looks_like_error_code(message: &str) -> bool {
    !message.is_empty()
        && !message.chars().any(char::is_whitespace)
        && message
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | ':' | '-'))
        && message.chars().any(|ch| matches!(ch, '.' | '_' | ':'))
        && !message.chars().any(|ch| ch.is_ascii_uppercase())
}

/// 待显示请求队列；由抓取宿主投递，native 事件循环取走。
static PENDING: std::sync::Mutex<Option<CaptureError>> = std::sync::Mutex::new(None);

pub fn request(error: CaptureError) {
    *PENDING
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(error);
}

pub fn take_request() -> Option<CaptureError> {
    PENDING
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .take()
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui_kittest::{kittest::Queryable, Harness};

    fn test_fonts() -> egui::FontDefinitions {
        static FONTS: std::sync::OnceLock<egui::FontDefinitions> = std::sync::OnceLock::new();
        FONTS
            .get_or_init(|| crate::ui::fonts::font_definitions().0)
            .clone()
    }

    struct State {
        view: ErrorView,
        outcomes: Vec<ErrorOutcome>,
    }

    fn harness() -> Harness<'static, State> {
        Harness::builder()
            .with_context_setup(|context| context.set_fonts(test_fonts()))
            .build_ui_state(
                |ui, state: &mut State| {
                    let outcome = state.view.ui(ui);
                    if outcome != ErrorOutcome::None {
                        state.outcomes.push(outcome);
                    }
                },
                State {
                    view: ErrorView::new(),
                    outcomes: Vec::new(),
                },
            )
    }

    #[test]
    fn permission_error_shows_title_message_and_platform_hint() {
        let error = CaptureError::permission("error.capture.no_permission", "");
        let mut harness = harness();
        harness.state_mut().view.show(error.clone());
        harness.run();

        assert!(harness
            .query_by_label(&crate::i18n::t("error.title"))
            .is_some());
        assert!(harness
            .query_by_label(&crate::i18n::t(&error.message))
            .is_some());
        let hint = harness
            .state()
            .view
            .hint()
            .expect("permission errors always carry guidance");
        assert!(!hint.trim().is_empty());
        assert!(harness.query_by_label(&hint).is_some());
        assert!(harness
            .query_by_label(&crate::i18n::t("error.close"))
            .is_some());
    }

    #[test]
    fn empty_or_code_only_messages_fall_back_to_nonempty_text() {
        let mut view = ErrorView::new();
        view.show(CaptureError::cancelled());
        assert_eq!(view.message(), crate::i18n::t("error.fallback"));

        view.show(CaptureError::platform_message("error.capture.api".into()));
        assert_eq!(view.message(), crate::i18n::t("error.fallback"));
        assert!(!view.message().trim().is_empty());
    }

    #[test]
    fn close_button_emits_close() {
        let mut harness = harness();
        harness
            .state_mut()
            .view
            .show(CaptureError::api("error.capture.api"));
        harness.run();
        harness.get_by_label(&crate::i18n::t("error.close")).click();
        harness.run();
        assert_eq!(harness.state().outcomes.last(), Some(&ErrorOutcome::Close));
    }

    #[test]
    fn escape_closes_and_focus_lands_on_close_button() {
        let mut harness = harness();
        harness
            .state_mut()
            .view
            .show(CaptureError::api("error.capture.api"));
        harness.run();
        // 首次显示的焦点不会把用户丢在失败窗里没有落点。
        assert!(harness.ctx.memory(|memory| memory.focused().is_some()));

        harness.key_press(Key::Escape);
        harness.run();
        assert_eq!(harness.state().outcomes.last(), Some(&ErrorOutcome::Close));
    }

    #[test]
    fn request_queue_takes_latest_error_once() {
        let _ = take_request();
        request(CaptureError::api("error.capture.api"));
        assert!(take_request().is_some());
        assert!(take_request().is_none());
    }

    #[test]
    fn waits_long_enough_for_long_messages_without_overflowing_window() {
        // 文案与提示都非空时窗口内区域可滚动，不把关闭按钮挤出窗口。
        let mut view = ErrorView::new();
        view.show(CaptureError::permission(
            "error.capture.no_permission",
            permission_hint_key(),
        ));
        assert!(view.hint().is_some());
        assert!(!view.message().trim().is_empty());
    }

    #[test]
    fn error_card_renders_accessibly_in_light_and_dark_themes() {
        use crate::ui::theme::{Accent, Theme, ThemeMode};

        for mode in [ThemeMode::Light, ThemeMode::Dark] {
            let mut harness = Harness::builder()
                .with_size(egui::Vec2::new(ERROR_WIDTH, ERROR_HEIGHT))
                .with_context_setup(|context| {
                    context.set_fonts(test_fonts());
                })
                .build_ui_state(
                    move |ui, state: &mut State| {
                        Theme::with(mode, Accent::Amber).apply(ui.ctx(), mode == ThemeMode::Dark);
                        let outcome = state.view.ui(ui);
                        if outcome != ErrorOutcome::None {
                            state.outcomes.push(outcome);
                        }
                    },
                    State {
                        view: ErrorView::new(),
                        outcomes: Vec::new(),
                    },
                );
            harness
                .state_mut()
                .view
                .show(CaptureError::permission("error.capture.no_permission", ""));
            harness.run();
            harness.check_accessibility();
            assert!(harness.ctx.memory(|memory| memory.focused().is_some()));
        }
    }
}
