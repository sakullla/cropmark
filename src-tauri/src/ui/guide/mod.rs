//! 原生使用引导视图（R6）。
//!
//! 与首次引导和主中心「使用引导」页签共用同一内容：3 步现代上手视觉卡片、当前生效
//! 热键键帽、核心能力卡片、日志目录与完成入口。关闭只销毁本窗口或记录完成态，不退出
//! 常驻应用；独立窗口关闭动作由运行时记录为「引导已完成」。

use egui::{vec2, Align, Color32, CornerRadius, Frame, Key, Layout, RichText, Sense, Stroke, Ui};

use crate::hotkeys::Hotkeys;
use crate::i18n;
use crate::settings::StoredSettings;
use crate::ui::design::{self, BadgeTone};
use crate::ui::theme::Palette;
use crate::ui::window::WindowKey;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuideOutcome {
    None,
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
    let mut close = false;
    if ui.input(|input| input.key_pressed(Key::Escape)) && !ui.ctx().egui_wants_keyboard_input() {
        close = true;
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
                close = true;
            }
        });

    egui::CentralPanel::default()
        .frame(
            Frame::new()
                .fill(palette.bg)
                .inner_margin(egui::Margin::symmetric(24, 16)),
        )
        .show(ui, |ui| {
            if guide_body(ui, view, false) {
                close = true;
            }
        });

    if close {
        view.dirty = false;
        GuideOutcome::Close
    } else {
        GuideOutcome::None
    }
}

/// 可嵌入主中心的使用引导内容渲染函数。
///
/// `embedded == true` 时不创建外层 `Panel::bottom` / `CentralPanel`，也不渲染独立关闭按钮，
/// 将日志目录与「知道了」完成入口自然排布在页面底部。
pub fn guide_content_ui(ui: &mut Ui, view: &mut GuideView, embedded: bool) -> GuideOutcome {
    let mut close = false;
    if !embedded
        && ui.input(|input| input.key_pressed(Key::Escape))
        && !ui.ctx().egui_wants_keyboard_input()
    {
        close = true;
    }

    let palette = Palette::from_ui(ui);
    let footer_h = if view.log_error.is_some() { 76.0 } else { 54.0 };
    let body_h = (ui.available_height() - footer_h - 12.0).max(160.0);

    ui.allocate_ui_with_layout(
        vec2(ui.available_width(), body_h),
        Layout::top_down(Align::LEFT),
        |ui| {
            if guide_body(ui, view, embedded) {
                close = true;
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
                close = true;
            }
        });

    if close {
        view.dirty = false;
        GuideOutcome::Close
    } else {
        GuideOutcome::None
    }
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

fn guide_body(ui: &mut Ui, view: &mut GuideView, embedded: bool) -> bool {
    let palette = Palette::from_ui(ui);
    let mut close = false;

    if !embedded {
        let corner = ui.max_rect().right_top() - vec2(30.0, 0.0);
        ui.scope_builder(
            egui::UiBuilder::new().max_rect(egui::Rect::from_min_size(corner, vec2(30.0, 30.0))),
            |ui| {
                if design::icon_button(ui, "close", &i18n::t("guide.close")).clicked() {
                    close = true;
                }
            },
        );
    }

    let hero_fill = palette.card.lerp_to_gamma(palette.accent_soft, 0.36);
    egui::ScrollArea::vertical()
        .id_salt(("cropmark-guide-scroll", embedded))
        .auto_shrink([false, false])
        .show(ui, |ui| {
            Frame::new()
                .fill(hero_fill)
                .stroke(Stroke::new(1.0, palette.accent.gamma_multiply(0.22)))
                .corner_radius(CornerRadius::same(16))
                .shadow(palette.card_shadow())
                .inner_margin(egui::Margin::symmetric(24, 22))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.vertical_centered(|ui| {
                        ui.spacing_mut().item_spacing.y = 6.0;
                        let (rect, _) =
                            ui.allocate_exact_size(egui::Vec2::splat(54.0), Sense::hover());
                        design::paint(ui, "brand", rect.center(), rect.size(), Color32::WHITE);
                        ui.label(
                            RichText::new(i18n::t("guide.headline"))
                                .size(24.0)
                                .strong()
                                .variation("wght", 625.0)
                                .color(palette.ink),
                        );
                        ui.label(
                            RichText::new(i18n::t("guide.lead"))
                                .size(14.0)
                                .color(palette.muted),
                        );
                        ui.add_space(2.0);
                        design::status_badge(
                            ui,
                            &i18n::t("guide.offline_badge"),
                            BadgeTone::Accent,
                        );
                    });
                });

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

            // 实时热键键帽卡片
            ui.add_space(12.0);
            design::sheet(ui)
                .inner_margin(egui::Margin::symmetric(16, 14))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        let (r, _) =
                            ui.allocate_exact_size(egui::Vec2::splat(18.0), Sense::hover());
                        design::paint(ui, "keyboard", r.center(), r.size(), palette.accent);
                        ui.label(
                            RichText::new(i18n::t("settings.hotkeys.title"))
                                .size(15.0)
                                .strong()
                                .variation("wght", 625.0)
                                .color(palette.ink),
                        );
                    });
                    ui.add_space(6.0);
                    hotkey_lines(ui, &view.settings.hotkeys);
                });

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

    close
}

fn step_card(ui: &mut Ui, number: u32, icon: &str, title_key: &str, body_key: &str) {
    let palette = Palette::from_ui(ui);
    design::sheet(ui)
        .inner_margin(egui::Margin::symmetric(16, 14))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.set_min_height(110.0);
            ui.spacing_mut().item_spacing.y = 6.0;
            ui.horizontal(|ui| {
                let (r, _) = ui.allocate_exact_size(egui::Vec2::splat(26.0), Sense::hover());
                ui.painter().circle_filled(r.center(), 13.0, palette.accent_soft);
                ui.painter().text(
                    r.center(),
                    egui::Align2::CENTER_CENTER,
                    number.to_string(),
                    egui::FontId::proportional(13.5),
                    palette.accent,
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let (icon_rect, _) =
                        ui.allocate_exact_size(egui::Vec2::splat(20.0), Sense::hover());
                    design::paint(
                        ui,
                        icon,
                        icon_rect.center(),
                        icon_rect.size(),
                        palette.muted,
                    );
                });
            });
            ui.label(
                RichText::new(i18n::t(title_key))
                    .size(15.5)
                    .strong()
                    .variation("wght", 625.0)
                    .color(palette.ink),
            );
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

fn hotkey_lines(ui: &mut Ui, hotkeys: &Hotkeys) {
    let palette = Palette::from_ui(ui);
    let mut rows = vec![
        ("capture", "settings.mode.region", hotkeys.region.as_str()),
        ("window", "settings.mode.window", hotkeys.window.as_str()),
        (
            "full",
            "settings.mode.fullscreen",
            hotkeys.fullscreen.as_str(),
        ),
    ];
    if !hotkeys.pin_clipboard().trim().is_empty() {
        rows.push((
            "pin",
            "settings.hotkeys.clipboard_pin_label",
            hotkeys.pin_clipboard(),
        ));
    }
    let columns = if ui.available_width() > 540.0 {
        rows.len().min(3)
    } else {
        2
    };
    for row in rows.chunks(columns) {
        ui.columns(columns, |cells| {
            for (ui, (icon, key, value)) in cells.iter_mut().zip(row) {
                Frame::new()
                    .fill(palette.panel)
                    .stroke(Stroke::new(1.0, palette.line))
                    .corner_radius(CornerRadius::same(9))
                    .inner_margin(10)
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.spacing_mut().item_spacing.y = 6.0;
                        ui.horizontal(|ui| {
                            let (rect, _) =
                                ui.allocate_exact_size(egui::Vec2::splat(16.0), Sense::hover());
                            design::paint(ui, icon, rect.center(), rect.size(), palette.muted);
                            ui.label(RichText::new(i18n::t(key)).size(13.0).color(palette.muted));
                        });
                        design::keycaps(
                            ui,
                            &crate::ui::settings::display_accelerator(value),
                            false,
                        );
                    });
            }
        });
        ui.add_space(6.0);
    }
}

/// 帮助窗口关闭对应的稳定键，供运行时记录引导完成。
pub const WINDOW: WindowKey = WindowKey::Guide;

#[cfg(test)]
mod tests;
