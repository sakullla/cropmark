//! 原生使用帮助窗口（R5/R13）。
//!
//! 与首次引导共用一扇窗口：三步上手、能力说明、当前热键、日志目录与关闭按钮。
//! 关闭只销毁本窗口，不退出常驻应用；关闭动作由运行时记录为「引导已完成」。

use egui::{vec2, Align, Color32, Frame, Key, Layout, RichText, Ui};

use crate::hotkeys::Hotkeys;
use crate::i18n;
use crate::settings::StoredSettings;
use crate::ui::design;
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
        .frame(
            Frame::new()
                .fill(ui.visuals().window_fill)
                .inner_margin(egui::Margin::symmetric(24, 12)),
        )
        .show(ui, |ui| {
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
                        close = true;
                    }
                });
            });
            if let Some(error) = &view.log_error {
                ui.colored_label(ui.visuals().error_fg_color, error);
            }
        });

    egui::CentralPanel::default()
        .frame(
            Frame::new()
                .fill(ui.visuals().extreme_bg_color)
                .inner_margin(egui::Margin::symmetric(24, 16)),
        )
        .show(ui, |ui| {
            let bg = ui.visuals().extreme_bg_color;
            let top = if ui.visuals().dark_mode {
                [Color32::from_rgb(32, 48, 55), Color32::from_rgb(40, 42, 62)]
            } else {
                [
                    Color32::from_rgb(222, 242, 243),
                    Color32::from_rgb(231, 232, 254),
                ]
            };
            let mut wash = ui.clip_rect();
            wash.max.y = wash.top() + 245.0;
            design::wash(ui, wash, [top[0], top[1], bg, bg]);
            let corner = ui.max_rect().right_top() - vec2(30.0, 0.0);
            ui.scope_builder(
                egui::UiBuilder::new()
                    .max_rect(egui::Rect::from_min_size(corner, vec2(30.0, 30.0))),
                |ui| {
                    if design::icon_button(ui, "close", &i18n::t("guide.close")).clicked() {
                        close = true;
                    }
                },
            );
            egui::ScrollArea::vertical()
                .id_salt("cropmark-guide-scroll")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    ui.vertical_centered(|ui| {
                        ui.spacing_mut().item_spacing.y = 6.0;
                        let (rect, _) =
                            ui.allocate_exact_size(egui::Vec2::splat(68.0), egui::Sense::hover());
                        design::paint(ui, "brand", rect.center(), rect.size(), Color32::WHITE);
                        ui.label(
                            RichText::new(i18n::t("guide.headline"))
                                .size(26.0)
                                .variation("wght", 625.0),
                        );
                        ui.label(RichText::new(i18n::t("guide.lead")).size(14.0).weak());
                        ui.label(
                            RichText::new(i18n::t("guide.offline_badge"))
                                .size(12.0)
                                .color(ui.visuals().hyperlink_color),
                        );
                    });
                    ui.add_space(9.0);
                    ui.label(
                        RichText::new(i18n::t("guide.quickstart.title"))
                            .size(19.0)
                            .strong()
                            .variation("wght", 625.0),
                    );
                    ui.add_space(3.0);
                    design::sheet(ui).show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        step(
                            ui,
                            1,
                            "guide.quickstart.step1.title",
                            "guide.quickstart.step1.body",
                        );
                        hotkey_lines(ui, &view.settings.hotkeys);
                        ui.separator();
                        step(
                            ui,
                            2,
                            "guide.quickstart.step2.title",
                            "guide.quickstart.step2.body",
                        );
                        ui.separator();
                        step(
                            ui,
                            3,
                            "guide.quickstart.step3.title",
                            "guide.quickstart.step3.body",
                        );
                    });
                    ui.add_space(12.0);
                    ui.label(
                        RichText::new(i18n::t("guide.feature.title"))
                            .size(19.0)
                            .strong()
                            .variation("wght", 625.0),
                    );
                    design::sheet(ui).show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        feature(ui, "guide.tray.title", "guide.tray.body");
                        if cfg!(target_os = "macos") {
                            feature(ui, "guide.dock.title", "guide.dock.body");
                        }
                        feature(ui, "guide.pin.title", "guide.pin.body");
                        feature(ui, "guide.ocr.title", "guide.ocr.body");
                        feature(ui, "guide.history.title", "guide.history.body");
                    });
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
        let (r, _) = ui.allocate_exact_size(egui::Vec2::splat(28.0), egui::Sense::hover());
        ui.painter()
            .circle_filled(r.center(), 14.0, ui.visuals().widgets.active.weak_bg_fill);
        ui.painter().text(
            r.center(),
            egui::Align2::CENTER_CENTER,
            number.to_string(),
            egui::FontId::proportional(14.0),
            ui.visuals().hyperlink_color,
        );
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            ui.label(
                RichText::new(i18n::t(title_key))
                    .size(15.0)
                    .strong()
                    .variation("wght", 625.0),
            );
            ui.label(RichText::new(i18n::t(body_key)).size(13.0).weak());
        });
    });
}

fn feature(ui: &mut Ui, title_key: &str, body_key: &str) {
    ui.add_space(4.0);
    ui.label(
        RichText::new(i18n::t(title_key))
            .strong()
            .variation("wght", 625.0),
    );
    ui.label(RichText::new(i18n::t(body_key)).weak());
}

fn hotkey_lines(ui: &mut Ui, hotkeys: &Hotkeys) {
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
    ui.add_space(3.0);
    let columns = if ui.available_width() > 565.0 { 3 } else { 2 };
    for row in rows.chunks(columns) {
        ui.columns(columns, |cells| {
            for (ui, (icon, key, value)) in cells.iter_mut().zip(row) {
                Frame::new()
                    .fill(ui.visuals().extreme_bg_color)
                    .corner_radius(9)
                    .inner_margin(10)
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            let (rect, _) = ui
                                .allocate_exact_size(egui::Vec2::splat(17.0), egui::Sense::hover());
                            design::paint(
                                ui,
                                icon,
                                rect.center(),
                                rect.size(),
                                ui.visuals().weak_text_color(),
                            );
                            ui.label(RichText::new(i18n::t(key)).size(13.0).weak());
                        });
                        design::keycaps(
                            ui,
                            &crate::ui::settings::display_accelerator(value),
                            false,
                        );
                    });
            }
        });
    }
}

/// 帮助窗口关闭对应的稳定键，供运行时记录引导完成。
pub const WINDOW: WindowKey = WindowKey::Guide;

#[cfg(test)]
mod tests;
