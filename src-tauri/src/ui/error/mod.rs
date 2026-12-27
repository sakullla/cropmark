//! 原生抓取失败窗。
//!
//! 标题、失败原因、恢复提示（含平台权限指引）与按错误类型分层的恢复动作：
//! - 权限类错误（在支持直达系统设置的平台）提供「打开系统设置」直达按钮；
//! - 携带重试上下文的可恢复失败提供「重试」按钮；
//! - 始终提供「关闭 · Esc」并支持键盘 Esc 关闭，首次显示将焦点落到主动作按钮。

use egui::{
    Align, CentralPanel, CornerRadius, Frame, Key, Layout, Margin, RichText, Sense, Stroke, Ui,
    Vec2,
};

use crate::capture::error::{permission_hint_key, CaptureError, CaptureErrorKind, RetryRequest};
use crate::i18n;

use super::design;
use super::theme::Palette;

pub const ERROR_WIDTH: f32 = 420.0;
pub const ERROR_HEIGHT: f32 = 268.0;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ErrorOutcome {
    None,
    /// 关闭按钮或 Esc；宿主销毁失败窗。
    Close,
    /// 用户点击「重试」；宿主关闭失败窗并按原请求上下文重新发起抓取。
    Retry(RetryRequest),
    /// 用户点击「打开系统设置」；宿主调用平台权限设置入口。
    OpenPermissions,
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

    pub fn retry_request(&self) -> Option<RetryRequest> {
        let error = self.error.as_ref()?;
        error.can_retry().then(|| error.retry.clone()).flatten()
    }

    pub fn can_open_permissions(&self) -> bool {
        self.error
            .as_ref()
            .is_some_and(|error| error.kind == CaptureErrorKind::Permission)
            && crate::system::opener::system_permissions_supported()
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
        let retry_request = self.retry_request();
        let can_open_permissions = self.can_open_permissions();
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
                                .stroke(Stroke::NONE)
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
                    ui.spacing_mut().item_spacing.x = 8.0;
                    if can_open_permissions {
                        let primary =
                            ui.add(design::primary(ui, i18n::t("error.open_settings")));
                        if self.focus_pending {
                            self.focus_pending = false;
                            primary.request_focus();
                        }
                        if primary.clicked() {
                            outcome = ErrorOutcome::OpenPermissions;
                        }
                        if let Some(request) = retry_request {
                            if secondary_button(ui, palette, &i18n::t("error.retry")).clicked() {
                                outcome = ErrorOutcome::Retry(request);
                            }
                        }
                        if secondary_button(ui, palette, &i18n::t("error.close")).clicked() {
                            outcome = ErrorOutcome::Close;
                        }
                    } else if let Some(request) = retry_request {
                        let primary = ui.add(design::primary(ui, i18n::t("error.retry")));
                        if self.focus_pending {
                            self.focus_pending = false;
                            primary.request_focus();
                        }
                        if primary.clicked() {
                            outcome = ErrorOutcome::Retry(request);
                        }
                        if secondary_button(ui, palette, &i18n::t("error.close")).clicked() {
                            outcome = ErrorOutcome::Close;
                        }
                    } else {
                        let response = ui.add(design::primary(ui, i18n::t("error.close")));
                        if self.focus_pending {
                            self.focus_pending = false;
                            response.request_focus();
                        }
                        if response.clicked() {
                            outcome = ErrorOutcome::Close;
                        }
                    }
                });
            });

        if root.input(|input| input.key_pressed(Key::Escape)) {
            outcome = ErrorOutcome::Close;
        }
        outcome
    }
}

fn secondary_button(ui: &mut Ui, palette: Palette, text: &str) -> egui::Response {
    ui.add(
        egui::Button::new(RichText::new(text).size(13.5).color(palette.ink))
            .corner_radius(CornerRadius::same(9))
            .min_size(Vec2::new(72.0, 34.0)),
    )
    .on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn alert_icon(ui: &mut Ui, palette: Palette) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(38.0), Sense::hover());
    ui.painter()
        .circle_filled(rect.center(), 18.0, palette.danger_soft);
    design::paint(ui, "alert", rect.center(), Vec2::splat(20.0), palette.danger);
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
