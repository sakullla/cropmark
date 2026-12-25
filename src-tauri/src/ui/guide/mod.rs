//! 原生使用引导视图（R6）。
//!
//! 与首次引导和主中心「使用引导」页签共用同一内容：3 步现代上手视觉卡片、当前生效
//! 热键键帽、核心能力卡片、日志目录与完成入口。关闭只销毁本窗口或记录完成态，不退出
//! 常驻应用；独立窗口关闭动作由运行时记录为「引导已完成」。

use egui::{vec2, Align, Color32, CornerRadius, Frame, Key, Layout, RichText, Sense, Stroke, Ui};

use crate::hotkeys::{CaptureMode, Hotkeys};
use crate::i18n;
use crate::settings::StoredSettings;
use crate::ui::design;
use crate::ui::theme::Palette;
use crate::ui::window::WindowKey;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuideOutcome {
    None,
    Capture(CaptureMode),
    DirectOcr,
    Close,
}

pub struct GuideView {
    pub settings: StoredSettings,
    pub log_error: Option<String>,
    pub dirty: bool,
}

impl GuideView {
    pub fn new(settings: StoredSettings) -> Self {
        Self {
            settings,
            log_error: None,
            dirty: false,
        }
    }

    pub fn sync(&mut self, settings: &StoredSettings) {
        if self.settings == *settings {
            return;
        }
        self.settings = settings.clone();
        self.dirty = true;
    }
}

/// 独立引导窗口入口（保留既有签名，底层复用可嵌入的 [`guide_content_ui`]）。
pub fn guide_ui(ui: &mut Ui, view: &mut GuideView) -> GuideOutcome {
    let palette = Palette::from_ui(ui);
    let mut outcome = GuideOutcome::None;
    if ui.input(|input| input.key_pressed(Key::Escape)) && !ui.ctx().egui_wants_keyboard_input() {
        outcome = GuideOutcome::Close;
    }

    egui::Panel::bottom("cropmark-guide-footer")
        .resizable(false)
        .frame(
            Frame::new()
                .fill(palette.card)
                .stroke(Stroke::new(1.0, palette.line))
                .inner_margin(egui::Margin::symmetric(24, 12)),
        )
        .show(ui, |ui| {
            if footer_bar(ui, view) {
                outcome = GuideOutcome::Close;
            }
        });

    egui::CentralPanel::default()
        .frame(
            Frame::new()
                .fill(palette.bg)
                .inner_margin(egui::Margin::symmetric(24, 16)),
        )
        .show(ui, |ui| {
            if outcome == GuideOutcome::None {
                outcome = guide_body(ui, view, false);
            }
        });

    if outcome == GuideOutcome::Close {
        view.dirty = false;
    }
    outcome
}

/// 可嵌入主中心的使用引导内容渲染函数。
///
/// `embedded == true` 时不创建外层 `Panel::bottom` / `CentralPanel`，也不渲染独立关闭按钮，
/// 将日志目录与「知道了」完成入口自然排布在页面底部。
pub fn guide_content_ui(ui: &mut Ui, view: &mut GuideView, embedded: bool) -> GuideOutcome {
    let mut outcome = GuideOutcome::None;
    if !embedded
        && ui.input(|input| input.key_pressed(Key::Escape))
        && !ui.ctx().egui_wants_keyboard_input()
    {
        outcome = GuideOutcome::Close;
    }

    let palette = Palette::from_ui(ui);
    let footer_h = if view.log_error.is_some() { 76.0 } else { 54.0 };
    let body_h = (ui.available_height() - footer_h - 12.0).max(160.0);

    ui.allocate_ui_with_layout(
        vec2(ui.available_width(), body_h),
        Layout::top_down(Align::LEFT),
        |ui| {
            if outcome == GuideOutcome::None {
                outcome = guide_body(ui, view, embedded);
            }
        },
    );

    ui.add_space(8.0);
    Frame::new()
        .fill(palette.card)
        .stroke(Stroke::new(1.0, palette.line))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(egui::Margin::symmetric(16, 10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            if footer_bar(ui, view) {
                outcome = GuideOutcome::Close;
            }
        });

    if outcome == GuideOutcome::Close {
        view.dirty = false;
    }
    outcome
}

fn footer_bar(ui: &mut Ui, view: &mut GuideView) -> bool {
    let palette = Palette::from_ui(ui);
    let mut done = false;
    ui.horizontal(|ui| {
        let path = crate::ui::settings::log_display()
            .unwrap_or_else(|| i18n::t("guide.logs.unavailable"));
        if design::action(ui, "folder", &i18n::t("guide.logs.button"), false)
            .on_hover_text(path)
            .clicked()
        {
            view.log_error = crate::ui::settings::open_log_directory()
                .err()
                .map(|error| format!("{}: {error}", i18n::t("settings.logs.open_failed")));
            view.dirty = true;
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if ui.add(design::primary(ui, i18n::t("guide.done"))).clicked() {
                done = true;
            }
        });
    });
    if let Some(error) = &view.log_error {
        ui.add_space(4.0);
        ui.label(RichText::new(error).size(12.5).color(palette.danger));
    }
    done
}

fn welcome(ui: &mut Ui, embedded: bool) -> GuideOutcome {
    let mut outcome = GuideOutcome::None;
    let width = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(vec2(width, 190.0), Sense::hover());
    let navy = Color32::from_rgb(21, 35, 66);
    ui.painter().rect_filled(rect, 16, navy);
    // Preserve the illustration aspect ratio and bound the texture cache during resize.
    let art_width = 418.0;
    if width >= 630.0 {
        design::paint(
            ui,
            "guide-scene",
            rect.right_center() - vec2(art_width / 2.0, 0.0),
            vec2(art_width, rect.height()),
            Color32::WHITE,
        );
    }
    let mut copy = rect.shrink2(vec2(24.0, 20.0));
    if width >= 630.0 {
        copy.max.x = rect.right() - art_width * 0.72;
    }
    // The hero already owns the full rectangle. Its contents must not move the next row.
    {
        let ui = &mut ui.new_child(egui::UiBuilder::new().max_rect(copy));
        ui.spacing_mut().item_spacing.y = 7.0;
        ui.label(
            RichText::new(i18n::t("guide.offline_badge"))
                .size(12.5)
                .color(Color32::from_rgb(129, 234, 222)),
        );
        ui.label(
            RichText::new(i18n::t("guide.headline"))
                .size(26.0)
                .strong()
                .variation("wght", 680.0)
                .color(Color32::WHITE),
        );
        ui.label(
            RichText::new(i18n::t("guide.lead"))
                .size(13.5)
                .color(Color32::from_rgb(215, 226, 249)),
        );
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            let button = |ui: &mut Ui, key: &str, primary: bool| {
                let (fg, bg) = if primary {
                    (navy, Color32::WHITE)
                } else {
                    (Color32::WHITE, Color32::from_white_alpha(32))
                };
                ui.add(
                    egui::Button::new(RichText::new(i18n::t(key)).strong().color(fg))
                        .min_size(vec2(112.0, 34.0))
                        .corner_radius(9)
                        .fill(bg)
                        .stroke(Stroke::NONE),
                )
                .on_hover_cursor(egui::CursorIcon::PointingHand)
                .clicked()
            };
            if button(ui, "guide.start_capture", true) {
                outcome = GuideOutcome::Capture(CaptureMode::Region);
            }
            if button(ui, "guide.extract", false) {
                outcome = GuideOutcome::DirectOcr;
            }
        });
    }
    if !embedded {
        let close =
            egui::Rect::from_min_size(rect.right_top() + vec2(-36.0, 6.0), egui::Vec2::splat(30.0));
        let mut corner = ui.new_child(egui::UiBuilder::new().max_rect(close));
        if design::icon_button(&mut corner, "close", &i18n::t("guide.close")).clicked() {
            outcome = GuideOutcome::Close;
        }
    }
    outcome
}

fn guide_body(ui: &mut Ui, view: &mut GuideView, embedded: bool) -> GuideOutcome {
    let palette = Palette::from_ui(ui);
    let mut outcome = GuideOutcome::None;
    egui::ScrollArea::vertical()
        .id_salt(("cropmark-guide-scroll", embedded))
        .auto_shrink([false, false])
        .show(ui, |ui| {
            outcome = welcome(ui, embedded);
            ui.add_space(10.0);
            if let Some(mode) = hotkey_lines(ui, &view.settings.hotkeys) {
                outcome = GuideOutcome::Capture(mode);
            }
            ui.add_space(16.0);
            ui.label(
                RichText::new(i18n::t("guide.quickstart.title"))
                    .size(18.0)
                    .strong()
                    .variation("wght", 625.0)
                    .color(palette.ink),
            );
            ui.add_space(8.0);

            // 3 步现代上手视觉卡片
            let steps = [
                (
                    1,
                    "capture",
                    "guide.quickstart.step1.title",
                    "guide.quickstart.step1.body",
                ),
                (
                    2,
                    "edit",
                    "guide.quickstart.step2.title",
                    "guide.quickstart.step2.body",
                ),
                (
                    3,
                    "pin",
                    "guide.quickstart.step3.title",
                    "guide.quickstart.step3.body",
                ),
            ];
            if ui.available_width() >= 560.0 {
                ui.columns(3, |cells| {
                    for (cell, (num, icon, title, body)) in cells.iter_mut().zip(steps) {
                        step_card(cell, num, icon, title, body);
                    }
                });
            } else {
                for (num, icon, title, body) in steps {
                    step_card(ui, num, icon, title, body);
                    ui.add_space(8.0);
                }
            }

            // 更多能力卡片网格
            ui.add_space(16.0);
            ui.label(
                RichText::new(i18n::t("guide.feature.title"))
                    .size(18.0)
                    .strong()
                    .variation("wght", 625.0)
                    .color(palette.ink),
            );
            ui.add_space(8.0);

            let mut features = vec![("general", "guide.tray.title", "guide.tray.body")];
            if cfg!(target_os = "macos") {
                features.push(("window", "guide.dock.title", "guide.dock.body"));
            }
            features.push(("pin", "guide.pin.title", "guide.pin.body"));
            features.push(("ocr", "guide.ocr.title", "guide.ocr.body"));
            features.push(("history", "guide.history.title", "guide.history.body"));

            let feat_cols = if ui.available_width() >= 540.0 { 2 } else { 1 };
            for row in features.chunks(feat_cols) {
                ui.columns(feat_cols, |cells| {
                    for (cell, (icon, title, body)) in cells.iter_mut().zip(row.iter().copied()) {
                        feature_card(cell, icon, title, body);
                    }
                });
                ui.add_space(8.0);
            }
        });

    outcome
}

fn step_card(ui: &mut Ui, number: u32, icon: &str, title_key: &str, body_key: &str) {
    let palette = Palette::from_ui(ui);
    design::sheet(ui)
        .inner_margin(egui::Margin::symmetric(16, 14))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.set_min_height(70.0);
            ui.spacing_mut().item_spacing.y = 6.0;
            ui.horizontal(|ui| {
                let (r, _) = ui.allocate_exact_size(vec2(24.0, 24.0), Sense::hover());
                ui.painter()
                    .circle_filled(r.center(), 12.0, palette.accent_soft);
                ui.painter().text(
                    r.center(),
                    egui::Align2::CENTER_CENTER,
                    number.to_string(),
                    egui::FontId::proportional(13.5),
                    palette.accent,
                );
                ui.add(
                    egui::Label::new(
                        RichText::new(i18n::t(title_key))
                            .size(15.0)
                            .strong()
                            .variation("wght", 625.0)
                            .color(palette.ink),
                    )
                    .wrap(),
                );
                if ui.available_width() >= 26.0 {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let (r, _) = ui.allocate_exact_size(vec2(18.0, 18.0), Sense::hover());
                        design::paint(ui, icon, r.center(), r.size(), palette.muted);
                    });
                }
            });
            ui.label(
                RichText::new(i18n::t(body_key))
                    .size(13.0)
                    .color(palette.muted)
                    .line_height(Some(18.0)),
            );
        });
}

fn feature_card(ui: &mut Ui, icon: &str, title_key: &str, body_key: &str) {
    let palette = Palette::from_ui(ui);
    Frame::new()
        .fill(palette.card)
        .stroke(Stroke::new(1.0, palette.line))
        .corner_radius(CornerRadius::same(12))
        .shadow(palette.card_shadow())
        .inner_margin(egui::Margin::symmetric(14, 12))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 4.0;
            ui.horizontal(|ui| {
                let (r, _) = ui.allocate_exact_size(egui::Vec2::splat(24.0), Sense::hover());
                ui.painter().rect_filled(r, CornerRadius::same(7), palette.accent_soft);
                design::paint(ui, icon, r.center(), egui::Vec2::splat(15.0), palette.accent);
                ui.label(
                    RichText::new(i18n::t(title_key))
                        .size(14.5)
                        .strong()
                        .variation("wght", 625.0)
                        .color(palette.ink),
                );
            });
            ui.label(
                RichText::new(i18n::t(body_key))
                    .size(13.0)
                    .color(palette.muted)
                    .line_height(Some(18.0)),
            );
        });
}

fn hotkey_lines(ui: &mut Ui, hotkeys: &Hotkeys) -> Option<CaptureMode> {
    let palette = Palette::from_ui(ui);
    let mut capture = None;
    let columns = if ui.available_width() >= 540.0 { 3 } else { 1 };
    let modes = [
        (
            CaptureMode::Region,
            "capture",
            "settings.mode.region",
            "history.filter.mode_region",
            palette.accent,
            palette.accent_soft,
        ),
        (
            CaptureMode::Window,
            "window",
            "settings.mode.window",
            "history.filter.mode_window",
            palette.success,
            palette.success_soft,
        ),
        (
            CaptureMode::Fullscreen,
            "full",
            "settings.mode.fullscreen",
            "history.filter.mode_fullscreen",
            palette.warning,
            palette.warning_soft,
        ),
    ];
    for row in modes.chunks(columns) {
        ui.columns(columns, |cells| {
            for (cell, &(mode, icon, key, short_key, color, tint)) in cells.iter_mut().zip(row) {
                let label = i18n::t(key);
                let title = if cell.available_width() < 220.0 {
                    i18n::t(short_key)
                } else {
                    label.clone()
                };
                let shortcut = crate::ui::settings::display_accelerator(hotkeys.get(mode));
                let frame = design::sheet(cell)
                    .inner_margin(egui::Margin::symmetric(14, 12))
                    .show(cell, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            let (rect, _) =
                                ui.allocate_exact_size(vec2(28.0, 28.0), Sense::hover());
                            ui.painter().rect_filled(rect, 8, tint);
                            design::paint(ui, icon, rect.center(), vec2(17.0, 17.0), color);
                            ui.add(
                                egui::Label::new(RichText::new(title).strong().size(14.0))
                                    .selectable(false)
                                    .truncate(),
                            );
                            if ui.available_width() >= 18.0 {
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    let (r, _) =
                                        ui.allocate_exact_size(vec2(14.0, 14.0), Sense::hover());
                                    design::paint(ui, "play", r.center(), r.size(), palette.muted);
                                });
                            }
                        });
                        design::keycaps(ui, &shortcut, false);
                    });
                let response = frame.response.interact(Sense::click());
                response.widget_info(|| {
                    egui::WidgetInfo::labeled(
                        egui::accesskit::Role::Button,
                        cell.is_enabled(),
                        &label,
                    )
                });
                if response.hovered() || response.has_focus() {
                    cell.painter().rect_stroke(
                        response.rect,
                        14,
                        Stroke::new(1.5, color),
                        egui::StrokeKind::Inside,
                    );
                }
                if response
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .clicked()
                {
                    capture = Some(mode);
                }
            }
        });
    }
    for (key, shortcut) in [
        (
            "settings.hotkeys.clipboard_pin_label",
            hotkeys.pin_clipboard(),
        ),
        ("tray.direct_ocr", hotkeys.direct_ocr()),
    ] {
        if !shortcut.trim().is_empty() {
            ui.horizontal_wrapped(|ui| {
                ui.label(i18n::t(key));
                design::keycaps(
                    ui,
                    &crate::ui::settings::display_accelerator(shortcut),
                    false,
                );
            });
        }
    }
    capture
}

/// 帮助窗口关闭对应的稳定键，供运行时记录引导完成。
pub const WINDOW: WindowKey = WindowKey::Guide;

#[cfg(test)]
mod tests;
