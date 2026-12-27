//! 原生使用引导视图（R5）。
//!
//! 与首次引导和主中心「使用引导」页签共用同一极简内容：轻渐变头区 + 立即截图/直接取字
//! 主入口 + 紧凑可点击核心热键区 + 无框 3 步上手指引 + 无框底栏（日志目录与「知道了」）。
//! 关闭只销毁本窗口或记录完成态，不退出常驻应用；独立窗口关闭动作由运行时记录为「引导已完成」。

use egui::{
    vec2, Align, Color32, CornerRadius, Frame, Key, Layout, RichText, Sense, Shape, Stroke,
    StrokeKind, Ui,
};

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
                .fill(palette.bg)
                .stroke(Stroke::NONE)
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

    let footer_h = if view.log_error.is_some() { 76.0 } else { 52.0 };
    let body_h = (ui.available_height() - footer_h - 8.0).max(160.0);

    ui.allocate_ui_with_layout(
        vec2(ui.available_width(), body_h),
        Layout::top_down(Align::LEFT),
        |ui| {
            if outcome == GuideOutcome::None {
                outcome = guide_body(ui, view, embedded);
            }
        },
    );

    ui.add_space(6.0);
    if footer_bar(ui, view) {
        outcome = GuideOutcome::Close;
    }

    if outcome == GuideOutcome::Close {
        view.dirty = false;
    }
    outcome
}

fn footer_bar(ui: &mut Ui, view: &mut GuideView) -> bool {
    let palette = Palette::from_ui(ui);
    let mut done = false;
    ui.separator();
    ui.add_space(8.0);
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
    let palette = Palette::from_ui(ui);
    let mut outcome = GuideOutcome::None;
    let bg_idx = ui.painter().add(Shape::Noop);
    let inner = Frame::new()
        .fill(Color32::TRANSPARENT)
        .stroke(Stroke::NONE)
        .inner_margin(egui::Margin::symmetric(20, 18))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 7.0;
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(i18n::t("guide.offline_badge"))
                        .size(12.0)
                        .color(palette.accent),
                );
                if !embedded {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if design::icon_button(ui, "close", &i18n::t("guide.close")).clicked() {
                            outcome = GuideOutcome::Close;
                        }
                    });
                }
            });
            ui.label(
                RichText::new(i18n::t("guide.headline"))
                    .size(24.0)
                    .strong()
                    .variation("wght", 660.0)
                    .color(palette.ink),
            );
            ui.label(
                RichText::new(i18n::t("guide.lead"))
                    .size(13.5)
                    .color(palette.muted)
                    .line_height(Some(19.0)),
            );
            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
                if ui
                    .add(design::primary(ui, i18n::t("guide.start_capture")))
                    .clicked()
                {
                    outcome = GuideOutcome::Capture(CaptureMode::Region);
                }
                if design::action_sized(
                    ui,
                    "ocr",
                    &i18n::t("guide.extract"),
                    false,
                    vec2(0.0, 34.0),
                )
                .clicked()
                {
                    outcome = GuideOutcome::DirectOcr;
                }
            });
        });

    // 轻渐变头区严格限定在已分配头区矩形内，不越界侵入父容器顶栏。
    let rect = inner.response.rect;
    let top_right = if palette.is_dark {
        palette.panel
    } else {
        palette.card
    };
    let mut mesh = egui::Mesh::default();
    for (point, color) in [
        (rect.left_top(), palette.accent_soft),
        (rect.right_top(), top_right),
        (rect.right_bottom(), palette.bg),
        (rect.left_bottom(), palette.bg),
    ] {
        mesh.colored_vertex(point, color);
    }
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(0, 2, 3);
    ui.painter().set(bg_idx, Shape::mesh(mesh));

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
            ui.add_space(16.0);
            if let Some(mode) = hotkey_lines(ui, &view.settings.hotkeys) {
                outcome = GuideOutcome::Capture(mode);
            }
            ui.add_space(14.0);
            ui.separator();
            ui.add_space(12.0);
            ui.label(
                RichText::new(i18n::t("guide.quickstart.title"))
                    .size(15.5)
                    .strong()
                    .variation("wght", 625.0)
                    .color(palette.ink),
            );
            ui.add_space(10.0);

            let steps = [
                (
                    1,
                    "guide.quickstart.step1.title",
                    "guide.quickstart.step1.body",
                ),
                (
                    2,
                    "guide.quickstart.step2.title",
                    "guide.quickstart.step2.body",
                ),
                (
                    3,
                    "guide.quickstart.step3.title",
                    "guide.quickstart.step3.body",
                ),
            ];
            if ui.available_width() >= 500.0 {
                ui.columns(3, |cells| {
                    for (cell, (num, title, body)) in cells.iter_mut().zip(steps) {
                        step_item(cell, num, title, body);
                    }
                });
            } else {
                for (idx, (num, title, body)) in steps.into_iter().enumerate() {
                    if idx > 0 {
                        ui.add_space(10.0);
                    }
                    step_item(ui, num, title, body);
                }
            }
        });

    outcome
}

fn step_item(ui: &mut Ui, number: u32, title_key: &str, body_key: &str) {
    let palette = Palette::from_ui(ui);
    ui.vertical(|ui| {
        ui.set_width(ui.available_width());
        ui.spacing_mut().item_spacing.y = 5.0;
        ui.horizontal(|ui| {
            let (r, _) = ui.allocate_exact_size(vec2(22.0, 22.0), Sense::hover());
            ui.painter()
                .circle_filled(r.center(), 11.0, palette.accent_soft);
            ui.painter().text(
                r.center(),
                egui::Align2::CENTER_CENTER,
                number.to_string(),
                egui::FontId::proportional(12.5),
                palette.accent,
            );
            ui.add(
                egui::Label::new(
                    RichText::new(i18n::t(title_key))
                        .size(14.0)
                        .strong()
                        .variation("wght", 600.0)
                        .color(palette.ink),
                )
                .wrap(),
            );
        });
        ui.label(
            RichText::new(i18n::t(body_key))
                .size(12.5)
                .color(palette.muted)
                .line_height(Some(18.0)),
        );
    });
}

fn hotkey_lines(ui: &mut Ui, hotkeys: &Hotkeys) -> Option<CaptureMode> {
    let palette = Palette::from_ui(ui);
    let mut capture = None;
    let columns = if ui.available_width() >= 500.0 { 3 } else { 1 };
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
                let title = if cell.available_width() < 200.0 {
                    i18n::t(short_key)
                } else {
                    label.clone()
                };
                let shortcut = crate::ui::settings::display_accelerator(hotkeys.get(mode));
                let bg_idx = cell.painter().add(Shape::Noop);
                let frame = Frame::new()
                    .fill(Color32::TRANSPARENT)
                    .stroke(Stroke::NONE)
                    .inner_margin(egui::Margin::symmetric(10, 8))
                    .show(cell, |ui| {
                        ui.set_width(ui.available_width());
                        ui.spacing_mut().item_spacing.y = 6.0;
                        ui.horizontal(|ui| {
                            let (rect, _) =
                                ui.allocate_exact_size(vec2(24.0, 24.0), Sense::hover());
                            ui.painter().rect_filled(rect, 7, tint);
                            design::paint(ui, icon, rect.center(), vec2(15.0, 15.0), color);
                            ui.add(
                                egui::Label::new(
                                    RichText::new(title)
                                        .strong()
                                        .size(13.5)
                                        .color(palette.ink),
                                )
                                .selectable(false)
                                .truncate(),
                            );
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
                let fill = if response.hovered() {
                    palette.hover
                } else {
                    Color32::TRANSPARENT
                };
                let stroke = if response.has_focus() {
                    Stroke::new(1.5, palette.accent)
                } else {
                    Stroke::NONE
                };
                if fill != Color32::TRANSPARENT || stroke != Stroke::NONE {
                    cell.painter().set(
                        bg_idx,
                        Shape::Rect(egui::epaint::RectShape::new(
                            response.rect,
                            CornerRadius::same(10),
                            fill,
                            stroke,
                            StrokeKind::Inside,
                        )),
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
    let extra: Vec<_> = [
        (
            "settings.hotkeys.clipboard_pin_label",
            hotkeys.pin_clipboard(),
        ),
        ("tray.direct_ocr", hotkeys.direct_ocr()),
    ]
    .into_iter()
    .filter(|(_, shortcut)| !shortcut.trim().is_empty())
    .collect();
    if !extra.is_empty() {
        ui.add_space(6.0);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(10.0, 6.0);
            for (key, shortcut) in extra {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    ui.label(RichText::new(i18n::t(key)).size(12.5).color(palette.muted));
                    design::keycaps(
                        ui,
                        &crate::ui::settings::display_accelerator(shortcut),
                        false,
                    );
                });
            }
        });
    }
    capture
}

/// 帮助窗口关闭对应的稳定键，供运行时记录引导完成。
pub const WINDOW: WindowKey = WindowKey::Guide;

#[cfg(test)]
mod tests;
