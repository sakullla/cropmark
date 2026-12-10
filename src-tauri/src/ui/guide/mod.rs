//! 原生使用帮助窗口（R5/R13）。
//!
//! 与首次引导共用一扇窗口：三步上手、能力说明、当前热键、日志目录与关闭按钮。
//! 关闭只销毁本窗口，不退出常驻应用；关闭动作由运行时记录为「引导已完成」。

use egui::{Align, Key, Layout, RichText, Ui};

use crate::hotkeys::Hotkeys;
use crate::i18n;
use crate::settings::StoredSettings;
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

pub fn guide_ui(ui: &mut Ui, view: &mut GuideView) -> GuideOutcome {
    let mut close = false;
    if ui.input(|input| input.key_pressed(Key::Escape)) && !ui.ctx().egui_wants_keyboard_input() {
        close = true;
    }

    egui::Panel::bottom("cropmark-guide-footer")
        .resizable(false)
        .show(ui, |ui| {
            ui.separator();
            ui.horizontal_wrapped(|ui| {
                let path = crate::ui::settings::log_display()
                    .unwrap_or_else(|| i18n::t("guide.logs.unavailable"));
                ui.label(RichText::new(path).small().weak());
                if ui.button(i18n::t("guide.open_logs")).clicked() {
                    if let Err(error) = crate::ui::settings::open_log_directory() {
                        view.log_error =
                            Some(format!("{}: {error}", i18n::t("settings.logs.open_failed")));
                    } else {
                        view.log_error = None;
                    }
                    view.dirty = true;
                }
                if let Some(error) = &view.log_error {
                    ui.colored_label(ui.visuals().error_fg_color, error);
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.button(i18n::t("guide.done")).clicked() {
                        close = true;
                    }
                });
            });
        });

    egui::CentralPanel::default().show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.heading(i18n::t("guide.title"));
                ui.label(RichText::new("Cropmark").small().weak());
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.button(i18n::t("guide.close")).clicked() {
                    close = true;
                }
            });
        });
        ui.separator();

        egui::ScrollArea::vertical()
            .id_salt("cropmark-guide-scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.heading(i18n::t("guide.headline"));
                ui.label(RichText::new(i18n::t("guide.lead")).weak());
                ui.label(
                    RichText::new(i18n::t("guide.offline_badge"))
                        .small()
                        .color(ui.visuals().hyperlink_color),
                );
                ui.add_space(12.0);

                ui.heading(i18n::t("guide.quickstart.title"));
                ui.add_space(4.0);
                step(
                    ui,
                    1,
                    "guide.quickstart.step1.title",
                    "guide.quickstart.step1.body",
                );
                hotkey_lines(ui, &view.settings.hotkeys);
                step(
                    ui,
                    2,
                    "guide.quickstart.step2.title",
                    "guide.quickstart.step2.body",
                );
                step(
                    ui,
                    3,
                    "guide.quickstart.step3.title",
                    "guide.quickstart.step3.body",
                );

                ui.add_space(12.0);
                ui.heading(i18n::t("guide.feature.title"));
                feature(ui, "guide.tray.title", "guide.tray.body");
                if cfg!(target_os = "macos") {
                    feature(ui, "guide.dock.title", "guide.dock.body");
                }
                feature(ui, "guide.pin.title", "guide.pin.body");
                feature(ui, "guide.ocr.title", "guide.ocr.body");
                feature(ui, "guide.history.title", "guide.history.body");
            });
    });

    if close {
        view.dirty = false;
        GuideOutcome::Close
    } else {
        GuideOutcome::None
    }
}

fn step(ui: &mut Ui, number: u32, title_key: &str, body_key: &str) {
    ui.horizontal(|ui| {
        ui.label(
            RichText::new(format!("{number}."))
                .strong()
                .color(ui.visuals().selection.bg_fill),
        );
        ui.vertical(|ui| {
            ui.label(RichText::new(i18n::t(title_key)).strong());
            ui.label(RichText::new(i18n::t(body_key)).weak());
        });
    });
    ui.add_space(4.0);
}

fn feature(ui: &mut Ui, title_key: &str, body_key: &str) {
    ui.add_space(4.0);
    ui.label(RichText::new(i18n::t(title_key)).strong());
    ui.label(RichText::new(i18n::t(body_key)).weak());
}

fn hotkey_lines(ui: &mut Ui, hotkeys: &Hotkeys) {
    for (mode_key, value) in [
        ("settings.mode.region", hotkeys.region.as_str()),
        ("settings.mode.window", hotkeys.window.as_str()),
        ("settings.mode.fullscreen", hotkeys.fullscreen.as_str()),
    ] {
        ui.horizontal(|ui| {
            ui.label(i18n::t(mode_key));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.label(
                    RichText::new(crate::ui::settings::display_accelerator(value))
                        .color(ui.visuals().selection.bg_fill),
                );
            });
        });
    }
    if !hotkeys.pin_clipboard().trim().is_empty() {
        ui.horizontal(|ui| {
            ui.label(i18n::t("settings.hotkeys.clipboard_pin_label"));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.label(
                    RichText::new(crate::ui::settings::display_accelerator(
                        hotkeys.pin_clipboard(),
                    ))
                    .color(ui.visuals().selection.bg_fill),
                );
            });
        });
    }
}

/// 帮助窗口关闭对应的稳定键，供运行时记录引导完成。
pub const WINDOW: WindowKey = WindowKey::Guide;

#[cfg(test)]
mod tests;
