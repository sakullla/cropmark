//! 七个设置分类的具体控件。

use egui::{
    vec2, Align, Button, Color32, CornerRadius, Frame, Id, Layout, Rect, RichText, Sense, Slider,
    Stroke, StrokeKind, TextEdit, Ui, Vec2,
};

use crate::annotate::parse_hex_color;
use crate::beautify::{MAX_PADDING, MAX_RADIUS};
use crate::filename_template::NameParts;
use crate::hotkeys::Hotkeys;
use crate::i18n;
use crate::record::RecordFormat;
use crate::settings::{
    sanitize_language, DirectOcrMode, ExportFormat, ExportQuality, PinDoubleClickAction,
    PinPixelMode, PinSettings, PinTextSize, PinTextTheme, RegionTools, TrayLeftClickAction,
    MAX_DELAY_SECONDS, MAX_HISTORY_LIMIT, MAX_NUMBER_START, MIN_HISTORY_LIMIT, MIN_NUMBER_START,
};
use crate::ui::annotation::registry;
use crate::ui::design::{self, BadgeTone};
use crate::ui::theme::{Accent, Palette, ThemeMode};
use crate::ui::window::WindowKey;

use super::{
    display_accelerator, error_label, Filter, HotkeySlot, Section, SettingsCommand, SettingsView,
    TEMPLATE_MAX,
};

const TEMPLATE_TOKENS: [&str; 5] = ["{date}", "{time}", "{datetime}", "{mode}", "{seq}"];

const REGION_TOOL_FIELDS: [(&str, &str, &str); 15] = [
    ("arrow", "arrow", "selection.tool.arrow"),
    ("rect", "rect", "selection.tool.rect"),
    ("ellipse", "ellipse", "selection.tool.ellipse"),
    ("highlighter", "highlighter", "selection.tool.highlighter"),
    ("mosaic", "mosaic", "selection.tool.mosaic"),
    ("text", "text", "selection.tool.text"),
    ("number", "number", "selection.tool.number"),
    ("spotlight", "spotlight", "selection.tool.spotlight"),
    ("magnifier", "magnifier", "selection.tool.magnifier"),
    ("bubble", "bubble", "selection.tool.bubble"),
    ("sticker", "sticker", "selection.tool.sticker"),
    ("erase", "erase", "selection.tool.erase"),
    ("ocr", "ocr", "selection.action.ocr"),
    ("qr", "qr", "selection.action.qr"),
    ("quick_save", "quick-save", "selection.action.quick_save"),
];

/// 搜索面板需要知道每个分类包含哪些行；与渲染时的判定共用同一组词条。
pub(crate) fn row_keys(section: Section) -> &'static [(&'static str, &'static str)] {
    match section {
        Section::Capture => &[
            (
                "settings.capture.delay_label",
                "settings.capture.delay_hint",
            ),
            (
                "settings.capture.cursor_label",
                "settings.capture.cursor_hint",
            ),
            (
                "settings.capture.multi_monitor_label",
                "settings.capture.multi_monitor_hint",
            ),
            (
                "settings.capture.long_capture_label",
                "settings.capture.long_capture_hint",
            ),
            (
                "settings.capture.window_shadow_label",
                "settings.capture.window_shadow_hint",
            ),
            (
                "settings.capture.direct_ocr_mode_label",
                "settings.capture.direct_ocr_mode_hint",
            ),
            (
                "settings.annotation_defaults.title",
                "settings.annotation_defaults.hint",
            ),
            (
                "settings.annotation_defaults.color_label",
                "settings.annotation_defaults.hint",
            ),
            (
                "settings.annotation_defaults.width_label",
                "settings.annotation_defaults.hint",
            ),
            (
                "settings.annotation_defaults.text_size_label",
                "settings.annotation_defaults.hint",
            ),
            (
                "settings.annotation_defaults.number_start_label",
                "settings.annotation_defaults.number_start_hint",
            ),
            ("settings.region_tools.title", "settings.region_tools.hint"),
            ("selection.tool.arrow", ""),
            ("selection.tool.rect", ""),
            ("selection.tool.ellipse", ""),
            ("selection.tool.highlighter", ""),
            ("selection.tool.mosaic", ""),
            ("selection.tool.text", ""),
            ("selection.tool.number", ""),
            ("selection.tool.spotlight", ""),
            ("selection.tool.magnifier", ""),
            ("selection.tool.bubble", ""),
            ("selection.tool.sticker", ""),
            ("selection.tool.erase", ""),
            ("selection.action.ocr", ""),
            ("selection.action.qr", ""),
            ("selection.action.quick_save", ""),
            (
                "settings.region_tools.quick_save_dir_label",
                "settings.region_tools.quick_save_dir_hint",
            ),
        ],
        Section::Shortcuts => &[
            ("settings.mode.region", "settings.hotkeys.hint"),
            ("settings.mode.window", "settings.hotkeys.hint"),
            ("settings.mode.fullscreen", "settings.hotkeys.hint"),
            (
                "settings.hotkeys.clipboard_pin_label",
                "settings.hotkeys.hint",
            ),
            (
                "settings.hotkeys.repeat_last_region_label",
                "settings.hotkeys.hint",
            ),
            (
                "settings.hotkeys.direct_ocr_label",
                "settings.hotkeys.hint",
            ),
            (
                "settings.hotkeys.long_capture_label",
                "settings.hotkeys.hint",
            ),
            (
                "settings.hotkeys.recording_label",
                "settings.hotkeys.hint",
            ),
            (
                "settings.hotkeys.toggle_pins_label",
                "settings.hotkeys.hint",
            ),
        ],
        Section::Recording => &[
            (
                "settings.recording.enabled_label",
                "settings.recording.enabled_hint",
            ),
            (
                "settings.recording.format_label",
                "settings.recording.format_hint",
            ),
            (
                "settings.recording.fps_label",
                "settings.recording.fps_hint",
            ),
            ("settings.recording.format.gif", ""),
            ("settings.recording.format.webp", ""),
            ("settings.recording.format.mp4", ""),
        ],
        Section::History => &[
            (
                "settings.history.enabled_label",
                "settings.history.enabled_hint",
            ),
            (
                "settings.history.limit_label",
                "settings.history.limit_hint",
            ),
            (
                "settings.history.ocr_index_label",
                "settings.history.ocr_index_hint",
            ),
            (
                "settings.history.storage_label",
                "settings.history.storage_hint",
            ),
            ("settings.history.open_label", "settings.history.open_hint"),
        ],
        Section::Export => &[
            ("settings.export.dir_label", "settings.export.dir_hint"),
            ("settings.export.format_label", "settings.export.format_hint"),
            (
                "settings.export.quality_label",
                "settings.export.quality_hint",
            ),
            (
                "settings.export.auto_save_label",
                "settings.export.auto_save_hint",
            ),
            (
                "settings.export.auto_copy_label",
                "settings.export.auto_copy_hint",
            ),
            (
                "settings.quick_access.enabled_label",
                "settings.quick_access.enabled_hint",
            ),
            (
                "settings.quick_access.corner_label",
                "settings.quick_access.corner_hint",
            ),
            (
                "settings.quick_access.duration_label",
                "settings.quick_access.duration_hint",
            ),
            (
                "settings.export.apply_label",
                "settings.export.beautify_hint",
            ),
            (
                "settings.export.bg_mode_label",
                "settings.export.bg_mode_hint",
            ),
            (
                "settings.export.preset_label",
                "settings.export.beautify_hint",
            ),
            (
                "settings.export.aspect_label",
                "settings.export.aspect_hint",
            ),
            (
                "settings.export.padding_label",
                "settings.export.padding_hint",
            ),
            (
                "settings.export.radius_label",
                "settings.export.radius_hint",
            ),
            (
                "settings.export.frame_label",
                "settings.export.frame_hint",
            ),
            (
                "settings.export.shadow_label",
                "settings.export.shadow_hint",
            ),
            (
                "settings.export.watermark_label",
                "settings.export.watermark_hint",
            ),
            (
                "settings.export.apply_template_label",
                "settings.export.apply_template_hint",
            ),
            (
                "settings.export.template_label",
                "settings.export.template_hint",
            ),
            ("settings.export.preset.paper", ""),
            ("settings.export.preset.slate", ""),
            ("settings.export.preset.ink", ""),
            ("settings.export.preset.dawn", ""),
            ("settings.export.preset.ocean", ""),
            ("settings.export.preset.dusk", ""),
        ],
        Section::General => &[
            ("settings.appearance.label", "settings.appearance.hint"),
            (
                "settings.appearance.accent_label",
                "settings.appearance.accent_hint",
            ),
            ("settings.language.label", "settings.language.hint"),
            ("settings.autostart.label", "settings.autostart.title"),
            (
                "settings.update.startup_label",
                "settings.update.startup_hint",
            ),
            ("settings.pin.restore_label", "settings.pin.restore_hint"),
            (
                "settings.pin.double_click_label",
                "settings.pin.double_click_hint",
            ),
            (
                "settings.pin.pixel_mode_label",
                "settings.pin.pixel_mode_hint",
            ),
            (
                "settings.pin.text_theme_label",
                "settings.pin.text_theme_hint",
            ),
            (
                "settings.pin.text_size_label",
                "settings.pin.text_size_hint",
            ),
            (
                "settings.tray_left_click.label",
                "settings.tray_left_click.hint",
            ),
            ("settings.tray_left_click.menu", ""),
            ("settings.tray_left_click.region", ""),
            ("settings.tray_left_click.hub", ""),
            ("settings.help.label", "settings.help.hint"),
            ("settings.logs.label", "settings.logs.hint"),
            ("settings.config.title", "settings.config.hint"),
            ("settings.config.export_button", "settings.config.hint"),
            ("settings.config.import_button", "settings.config.hint"),
            ("settings.config.reset_label", "settings.config.reset_hint"),
            ("settings.appearance.system", ""),
            ("settings.appearance.light", ""),
            ("settings.appearance.dark", ""),
            ("settings.appearance.accent.cobalt", ""),
            ("settings.appearance.accent.iris", ""),
            ("settings.appearance.accent.amber", ""),
            ("settings.appearance.accent.jade", ""),
            ("settings.appearance.accent.graphite", ""),
            ("language.system", ""),
            ("language.zh_cn", ""),
            ("language.en", ""),
        ],
        Section::About => &[
            (
                "settings.about.version_label",
                "settings.about.version_label",
            ),
            ("settings.update.check_label", "settings.update.check_hint"),
            ("settings.about.quit_label", "settings.about.quit_hint"),
        ],
    }
}

/// 两列行：左侧标题+说明，右侧控件。标签 id 交给控件做 `labelled_by`，
/// 读屏与 kittest 都能从可见标签找到输入框/开关。
pub(crate) fn labeled_row(
    ui: &mut Ui,
    id: &str,
    label_key: &str,
    hint_key: &str,
    control: impl FnOnce(&mut Ui, Id) -> egui::Response,
) -> egui::Response {
    ui.push_id(id, |ui| {
        let width = ui.available_width();
        let compact = matches!(
            id,
            "capture-cursor"
                | "capture-multi-monitor"
                | "capture-long"
                | "capture-window-shadow"
                | "history-limit"
                | "history-enabled"
                | "history-ocr-index"
                | "annotation-default-number-start"
                | "recording-enabled"
                | "general-autostart"
                | "general-pin-restore"
                | "general-update-startup"
                | "export-use-template"
                | "export-shadow"
                | "export-apply-beautify"
        );
        let controls = if compact {
            if matches!(id, "history-limit" | "annotation-default-number-start") {
                94.0
            } else {
                44.0
            }
        } else if id == "capture-delay" {
            286.0
        } else if id == "export-preset" {
            (width - 116.0).clamp(440.0, 550.0)
        } else {
            (width * 0.48).clamp(240.0, 365.0)
        };
        let label = |ui: &mut Ui| {
            ui.spacing_mut().item_spacing.y = 3.0;
            let title = ui.label(
                RichText::new(i18n::t(label_key))
                    .size(14.5)
                    .variation("wght", 550.0),
            );
            if !hint_key.is_empty() {
                ui.label(
                    RichText::new(i18n::t(hint_key))
                        .size(13.0)
                        .weak()
                        .line_height(Some(18.0)),
                );
            }
            title.id
        };
        if width < controls + if id == "export-preset" { 110.0 } else { 200.0 } {
            let label_id = label(ui);
            return control(ui, label_id);
        }
        let left_width = (width - controls - 16.0).max(1.0);
        let left_min_height = if hint_key.is_empty() { 20.0 } else { 36.0 };
        let right_min_height = if id == "appearance-theme" { 66.0 } else { 31.0 };
        ui.horizontal(|ui| {
            let label_id = ui
                .allocate_ui_with_layout(
                    egui::vec2(left_width, 0.0),
                    Layout::top_down(Align::Min),
                    |ui| {
                        ui.set_width(left_width);
                        ui.set_min_height(left_min_height);
                        label(ui)
                    },
                )
                .inner;
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if compact
                    && !matches!(
                        id,
                        "capture-delay" | "history-limit" | "annotation-default-number-start"
                    )
                {
                    control(ui, label_id)
                } else {
                    ui.allocate_ui_with_layout(
                        egui::vec2(controls, 0.0),
                        Layout::top_down(Align::Min),
                        |ui| {
                            ui.set_width(controls);
                            ui.set_min_height(right_min_height);
                            control(ui, label_id)
                        },
                    )
                    .inner
                }
            })
            .inner
        })
        .inner
    })
    .inner
}

/// 单选组：水平排列，方向键/Home/End 在组内漫游并立即选中。
pub(crate) fn radio_group<T: PartialEq + Clone>(
    ui: &mut Ui,
    id_salt: &str,
    current: &mut T,
    options: &[(T, String)],
    enabled: bool,
) -> bool {
    choices(
        ui,
        id_salt,
        current,
        options,
        enabled,
        |ui, _, label, selected| design::choice(ui, label, selected, None),
    )
}

fn choices<T: PartialEq + Clone>(
    ui: &mut Ui,
    id_salt: &str,
    current: &mut T,
    options: &[(T, String)],
    enabled: bool,
    draw: impl Fn(&mut Ui, &T, &str, bool) -> egui::Response,
) -> bool {
    let mut changed = false;
    let mut responses: Vec<(T, egui::Response)> = Vec::new();
    ui.push_id(id_salt, |ui| {
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = egui::vec2(5.0, 5.0);
            for (value, label) in options {
                let selected = current == value;
                let response =
                    ui.add_enabled(enabled, |ui: &mut Ui| draw(ui, value, label, selected));
                if enabled && response.clicked() && !selected {
                    *current = value.clone();
                    changed = true;
                    response.request_focus();
                }
                responses.push((value.clone(), response));
            }
        });
    });
    if enabled {
        if let Some(index) = responses
            .iter()
            .position(|(_, response)| response.has_focus())
        {
            let len = responses.len();
            let next = ui.input(|input| {
                if input.key_pressed(egui::Key::Home) {
                    Some(0)
                } else if input.key_pressed(egui::Key::End) {
                    Some(len - 1)
                } else if input.key_pressed(egui::Key::ArrowLeft)
                    || input.key_pressed(egui::Key::ArrowUp)
                {
                    Some((index + len - 1) % len)
                } else if input.key_pressed(egui::Key::ArrowRight)
                    || input.key_pressed(egui::Key::ArrowDown)
                {
                    Some((index + 1) % len)
                } else {
                    None
                }
            });
            if let Some(next) = next {
                ui.memory_mut(|m| m.move_focus(egui::FocusDirection::None));
                responses[next].1.request_focus();
                if current != &options[next].0 {
                    *current = options[next].0.clone();
                    changed = true;
                }
            }
        }
    }
    changed
}

impl SettingsView {
    pub(crate) fn render_section(&mut self, ui: &mut Ui, section: Section, filter: &Filter<'_>) {
        let palette = Palette::from_ui(ui);
        if !filter.query.is_empty() {
            ui.horizontal(|ui| {
                let (icon, _) =
                    ui.allocate_exact_size(egui::Vec2::splat(18.0), egui::Sense::hover());
                design::paint(
                    ui,
                    section.icon(),
                    icon.center(),
                    icon.size(),
                    palette.accent,
                );
                ui.label(
                    RichText::new(section.label())
                        .size(17.5)
                        .strong()
                        .variation("wght", 625.0)
                        .color(palette.ink),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let label = i18n::tp(
                        "settings.search.open_section",
                        &[("section", &section.label())],
                    );
                    let open = design::action(ui, "right", &label, false);
                    super::select_section(self, section, &open);
                });
            });
            ui.add_space(4.0);
        }
        match section {
            Section::Capture => {
                self.capture_section(ui, filter);
                self.annotation_defaults_section(ui, filter);
                self.region_tools(ui, filter);
            }
            Section::Shortcuts => self.shortcuts_section(ui, filter),
            Section::Recording => self.recording_section(ui, filter),
            Section::History => self.history_section(ui, filter),
            Section::Export => self.export_section(ui, filter),
            Section::General => self.general_section(ui, filter),
            Section::About => self.about_section(ui, filter),
        }
        ui.add_space(10.0);
    }

    fn capture_section(&mut self, ui: &mut Ui, filter: &Filter<'_>) {
        let show_delay = filter.row(
            "settings.capture.delay_label",
            "settings.capture.delay_hint",
        );
        let show_cursor = filter.row(
            "settings.capture.cursor_label",
            "settings.capture.cursor_hint",
        );
        let show_multi = filter.row(
            "settings.capture.multi_monitor_label",
            "settings.capture.multi_monitor_hint",
        );
        let show_long = filter.row(
            "settings.capture.long_capture_label",
            "settings.capture.long_capture_hint",
        );
        let show_window_shadow = filter.row(
            "settings.capture.window_shadow_label",
            "settings.capture.window_shadow_hint",
        );
        let show_direct_ocr_mode = filter.row(
            "settings.capture.direct_ocr_mode_label",
            "settings.capture.direct_ocr_mode_hint",
        );
        if !(show_delay
            || show_cursor
            || show_multi
            || show_long
            || show_window_shadow
            || show_direct_ocr_mode)
        {
            return;
        }
        let mut capture = self.settings.capture;
        design::sheet(ui).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 9.0;
            let mut drew = false;

            if show_delay {
                drew = true;
                let mut preset_picked: Option<u32> = None;
                let response = labeled_row(
                    ui,
                    "capture-delay",
                    "settings.capture.delay_label",
                    "settings.capture.delay_hint",
                    |ui, label| {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 5.0;
                            for preset in [0u32, 3, 5, 10] {
                                let selected =
                                    self.delay_error.is_none() && capture.delay_seconds == preset;
                                if design::pill_filter(ui, &format!("{preset}s"), selected, None)
                                    .clicked()
                                {
                                    preset_picked = Some(preset);
                                }
                            }
                            let response = ui
                                .add(TextEdit::singleline(&mut self.delay_draft).desired_width(48.0))
                                .labelled_by(label);
                            ui.label(i18n::t("settings.unit.seconds"));
                            response
                        })
                        .inner
                    },
                );
                if let Some(seconds) = preset_picked {
                    self.delay_error = None;
                    capture.delay_seconds = seconds;
                    self.delay_draft = seconds.to_string();
                } else if response.lost_focus() {
                    match self
                        .delay_draft
                        .trim()
                        .parse::<u32>()
                        .ok()
                        .filter(|seconds| *seconds <= MAX_DELAY_SECONDS)
                    {
                        Some(seconds) => {
                            self.delay_error = None;
                            capture.delay_seconds = seconds;
                        }
                        None => {
                            self.delay_error = Some(i18n::t("settings.capture.delay_error"));
                        }
                    }
                }
                if !response.has_focus() && self.delay_error.is_none() {
                    self.delay_draft = capture.delay_seconds.to_string();
                }
                if let Some(error) = self.delay_error.clone() {
                    error_label(ui, &error);
                }
            }

            if show_cursor {
                if drew {
                    ui.separator();
                }
                drew = true;
                let mut value = capture.capture_cursor;
                let response = labeled_row(
                    ui,
                    "capture-cursor",
                    "settings.capture.cursor_label",
                    "settings.capture.cursor_hint",
                    |ui, label| {
                        let name = i18n::t("settings.capture.cursor_label");
                        ui.add(design::toggle_labeled(&mut value, &name))
                            .labelled_by(label)
                    },
                );
                if response.changed() {
                    capture.capture_cursor = value;
                }
            }

            if show_multi {
                if drew {
                    ui.separator();
                }
                drew = true;
                let mut value = capture.multi_monitor;
                let response = labeled_row(
                    ui,
                    "capture-multi-monitor",
                    "settings.capture.multi_monitor_label",
                    "settings.capture.multi_monitor_hint",
                    |ui, label| {
                        let name = i18n::t("settings.capture.multi_monitor_label");
                        ui.add(design::toggle_labeled(&mut value, &name))
                            .labelled_by(label)
                    },
                );
                if response.changed() {
                    capture.multi_monitor = value;
                }
            }

            if show_long {
                if drew {
                    ui.separator();
                }
                drew = true;
                let mut value = capture.long_capture;
                let response = labeled_row(
                    ui,
                    "capture-long",
                    "settings.capture.long_capture_label",
                    "settings.capture.long_capture_hint",
                    |ui, label| {
                        let name = i18n::t("settings.capture.long_capture_label");
                        ui.add(design::toggle_labeled(&mut value, &name))
                            .labelled_by(label)
                    },
                );
                if response.changed() {
                    capture.long_capture = value;
                }
            }

            if show_window_shadow {
                if drew {
                    ui.separator();
                }
                drew = true;
                let mut value = capture.window_shadow;
                let response = labeled_row(
                    ui,
                    "capture-window-shadow",
                    "settings.capture.window_shadow_label",
                    "settings.capture.window_shadow_hint",
                    |ui, label| {
                        let name = i18n::t("settings.capture.window_shadow_label");
                        ui.add(design::toggle_labeled(&mut value, &name))
                            .labelled_by(label)
                    },
                );
                if response.changed() {
                    capture.window_shadow = value;
                }
            }

            if show_direct_ocr_mode {
                if drew {
                    ui.separator();
                }
                let mut mode = capture.direct_ocr_mode;
                let options = [
                    (
                        DirectOcrMode::Preview,
                        i18n::t("settings.capture.direct_ocr_mode.preview"),
                    ),
                    (
                        DirectOcrMode::SilentCopy,
                        i18n::t("settings.capture.direct_ocr_mode.silent_copy"),
                    ),
                ];
                labeled_row(
                    ui,
                    "capture-direct-ocr-mode",
                    "settings.capture.direct_ocr_mode_label",
                    "settings.capture.direct_ocr_mode_hint",
                    |ui, _label| {
                        radio_group(
                            ui,
                            "capture-direct-ocr-mode-group",
                            &mut mode,
                            &options,
                            true,
                        );
                        ui.allocate_response(egui::Vec2::ZERO, egui::Sense::hover())
                    },
                );
                if mode != capture.direct_ocr_mode {
                    capture.direct_ocr_mode = mode;
                }
            }
        });
        ui.add_space(12.0);

        if capture != self.settings.capture {
            self.settings.capture = capture.sanitized();
            self.mark_dirty();
        }
    }

    fn annotation_defaults_section(&mut self, ui: &mut Ui, filter: &Filter<'_>) {
        let show_title = filter.row(
            "settings.annotation_defaults.title",
            "settings.annotation_defaults.hint",
        );
        let show_color = show_title
            || filter.row(
                "settings.annotation_defaults.color_label",
                "settings.annotation_defaults.hint",
            );
        let show_width = show_title
            || filter.row(
                "settings.annotation_defaults.width_label",
                "settings.annotation_defaults.hint",
            );
        let show_text_size = show_title
            || filter.row(
                "settings.annotation_defaults.text_size_label",
                "settings.annotation_defaults.hint",
            );
        let show_number_start = show_title
            || filter.row(
                "settings.annotation_defaults.number_start_label",
                "settings.annotation_defaults.number_start_hint",
            );
        if !(show_color || show_width || show_text_size || show_number_start) {
            return;
        }
        let palette = Palette::from_ui(ui);
        let mut defaults = self.settings.annotation_defaults.clone();
        design::sheet(ui).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 8.0;
            ui.label(
                RichText::new(i18n::t("settings.annotation_defaults.title"))
                    .size(16.0)
                    .strong()
                    .variation("wght", 625.0)
                    .color(palette.ink),
            );
            ui.label(
                RichText::new(i18n::t("settings.annotation_defaults.hint"))
                    .size(13.0)
                    .color(palette.muted),
            );
            let mut drew = false;

            if show_color {
                drew = true;
                let mut selected_color = defaults.color.clone();
                labeled_row(
                    ui,
                    "annotation-default-color",
                    "settings.annotation_defaults.color_label",
                    "",
                    |ui, _label| {
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                            for hex in registry::STYLE_COLORS {
                                let is_selected = selected_color.eq_ignore_ascii_case(hex);
                                let swatch = parse_hex_color(hex)
                                    .map(|[r, g, b, _]| Color32::from_rgb(r, g, b))
                                    .unwrap_or(palette.accent);
                                let (rect, resp) =
                                    ui.allocate_exact_size(Vec2::splat(26.0), Sense::click());
                                resp.widget_info(|| {
                                    egui::WidgetInfo::selected(
                                        egui::accesskit::Role::RadioButton,
                                        ui.is_enabled(),
                                        is_selected,
                                        hex.to_string(),
                                    )
                                });
                                let stroke = if is_selected {
                                    Stroke::new(2.0, palette.accent)
                                } else {
                                    Stroke::new(1.0, palette.line_strong)
                                };
                                ui.painter().circle(rect.center(), 11.0, swatch, stroke);
                                if is_selected {
                                    let tick_color =
                                        Palette::on_accent_for(swatch, palette.is_dark);
                                    design::paint(
                                        ui,
                                        "check",
                                        rect.center(),
                                        Vec2::splat(12.0),
                                        tick_color,
                                    );
                                }
                                if resp
                                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                                    .on_hover_text(hex)
                                    .clicked()
                                {
                                    selected_color = hex.to_string();
                                }
                            }
                        });
                        ui.allocate_response(egui::Vec2::ZERO, egui::Sense::hover())
                    },
                );
                if selected_color != defaults.color {
                    defaults.color = selected_color;
                }
            }

            if show_width {
                if drew {
                    ui.separator();
                }
                drew = true;
                let mut width_choice = defaults.width.map(|w| w.round() as u32);
                let mut options = vec![(None, i18n::t("settings.annotation_defaults.auto"))];
                for width in registry::STYLE_WIDTHS {
                    let px = width.round() as u32;
                    options.push((Some(px), format!("{px} px")));
                }
                labeled_row(
                    ui,
                    "annotation-default-width",
                    "settings.annotation_defaults.width_label",
                    "",
                    |ui, _label| {
                        radio_group(
                            ui,
                            "annotation-default-width-group",
                            &mut width_choice,
                            &options,
                            true,
                        );
                        ui.allocate_response(egui::Vec2::ZERO, egui::Sense::hover())
                    },
                );
                let next_width = width_choice.map(f64::from);
                if next_width != defaults.width {
                    defaults.width = next_width;
                }
            }

            if show_text_size {
                if drew {
                    ui.separator();
                }
                drew = true;
                let mut size_choice = defaults.text_size.map(|s| s.round() as u32);
                let mut options = vec![(None, i18n::t("settings.annotation_defaults.auto"))];
                for size in registry::STYLE_TEXT_SIZES {
                    let px = size.round() as u32;
                    options.push((Some(px), format!("{px} px")));
                }
                labeled_row(
                    ui,
                    "annotation-default-text-size",
                    "settings.annotation_defaults.text_size_label",
                    "",
                    |ui, _label| {
                        radio_group(
                            ui,
                            "annotation-default-text-size-group",
                            &mut size_choice,
                            &options,
                            true,
                        );
                        ui.allocate_response(egui::Vec2::ZERO, egui::Sense::hover())
                    },
                );
                let next_size = size_choice.map(f64::from);
                if next_size != defaults.text_size {
                    defaults.text_size = next_size;
                }
            }

            if show_number_start {
                if drew {
                    ui.separator();
                }
                let response = labeled_row(
                    ui,
                    "annotation-default-number-start",
                    "settings.annotation_defaults.number_start_label",
                    "settings.annotation_defaults.number_start_hint",
                    |ui, label| {
                        ui.add(
                            TextEdit::singleline(&mut self.number_start_draft).desired_width(64.0),
                        )
                        .labelled_by(label)
                    },
                );
                if response.lost_focus() {
                    match self
                        .number_start_draft
                        .trim()
                        .parse::<u32>()
                        .ok()
                        .filter(|v| (MIN_NUMBER_START..=MAX_NUMBER_START).contains(v))
                    {
                        Some(v) => {
                            self.number_start_error = None;
                            defaults.number_start = v;
                        }
                        None => {
                            self.number_start_error =
                                Some(i18n::t("settings.annotation_defaults.number_start_error"));
                        }
                    }
                }
                if !response.has_focus() && self.number_start_error.is_none() {
                    self.number_start_draft = defaults.number_start.to_string();
                }
                if let Some(error) = self.number_start_error.clone() {
                    error_label(ui, &error);
                }
            }
        });
        ui.add_space(12.0);

        if defaults != self.settings.annotation_defaults {
            self.settings.annotation_defaults = defaults.sanitized();
            self.mark_dirty();
        }
    }

    fn region_tools(&mut self, ui: &mut Ui, filter: &Filter<'_>) {
        let tool_hit = REGION_TOOL_FIELDS
            .iter()
            .any(|(_, _, label_key)| filter.row(label_key, ""));
        let save_dir_hit = filter.row(
            "settings.region_tools.quick_save_dir_label",
            "settings.region_tools.quick_save_dir_hint",
        );
        if !filter.row("settings.region_tools.title", "settings.region_tools.hint")
            && !tool_hit
            && !save_dir_hit
        {
            return;
        }
        let palette = Palette::from_ui(ui);
        let mut tools = self.settings.region_tools;
        let enabled = REGION_TOOL_FIELDS
            .iter()
            .filter(|(field, _, _)| region_tool_get(&tools, field))
            .count();
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(i18n::t("settings.region_tools.title"))
                    .size(16.5)
                    .strong()
                    .variation("wght", 625.0)
                    .color(palette.ink),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                design::status_badge(
                    ui,
                    &i18n::tp(
                        "settings.region_tools.count",
                        &[
                            ("enabled", &enabled.to_string()),
                            ("total", &REGION_TOOL_FIELDS.len().to_string()),
                        ],
                    ),
                    BadgeTone::Accent,
                );
            });
        });
        ui.add_space(6.0);
        design::sheet(ui)
            .inner_margin(egui::Margin::symmetric(14, 12))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.spacing_mut().item_spacing.x = 3.0;
                let fields: Vec<_> = REGION_TOOL_FIELDS
                    .iter()
                    .filter(|(_, _, key)| filter.row(key, ""))
                    .collect();
                let columns = 5;
                for row in fields.chunks(columns) {
                    ui.columns(columns, |cells| {
                        for (cell, (field, icon, key)) in cells.iter_mut().zip(row.iter().copied())
                        {
                            let value = region_tool_get(&tools, field);
                            if design::tile(cell, icon, &i18n::t(key), value, false).clicked() {
                                region_tool_set(&mut tools, field, !value);
                            }
                        }
                    });
                }
                if tools.quick_save && (filter.query.is_empty() || save_dir_hit) {
                    ui.add_space(6.0);
                    ui.separator();
                    ui.add_space(4.0);
                    let (display_dir, hover_dir, missing) =
                        format_save_dir_display(&self.settings.export);
                    labeled_row(
                        ui,
                        "region-quick-save-dir",
                        "settings.region_tools.quick_save_dir_label",
                        "settings.region_tools.quick_save_dir_hint",
                        |ui, _label| {
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                                if design::action(
                                    ui,
                                    "folder",
                                    &i18n::t("settings.region_tools.quick_save_dir_choose"),
                                    false,
                                )
                                .clicked()
                                {
                                    self.commands.push(SettingsCommand::PickExportDirectory);
                                }
                                if ui
                                    .add(
                                        Button::new(
                                            RichText::new(i18n::t("settings.export.dir_open"))
                                                .size(12.5)
                                                .color(palette.ink),
                                        )
                                        .fill(palette.panel)
                                        .stroke(Stroke::new(1.0, palette.line))
                                        .corner_radius(7),
                                    )
                                    .clicked()
                                {
                                    self.commands.push(SettingsCommand::OpenExportDirectory);
                                }
                            });
                            ui.allocate_response(egui::Vec2::ZERO, egui::Sense::hover())
                        },
                    );
                    render_save_dir_banner(ui, &palette, &display_dir, &hover_dir, missing);
                }
                ui.add_space(6.0);
                let show_reset = !region_tools_at_defaults(&tools);
                if show_reset {
                    let avail_w = ui.available_width();
                    let reset_reserve = 148.0;
                    if avail_w >= 420.0 {
                        let left_w = (avail_w - reset_reserve - 16.0).max(200.0);
                        ui.horizontal(|ui| {
                            ui.allocate_ui_with_layout(
                                vec2(left_w, 0.0),
                                Layout::top_down(Align::Min),
                                |ui| {
                                    ui.set_width(left_w);
                                    ui.set_min_height(24.0);
                                    ui.label(
                                        RichText::new(i18n::t("settings.region_tools.hint"))
                                            .size(12.5)
                                            .color(palette.muted),
                                    );
                                },
                            );
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if ui.button(i18n::t("settings.region_tools.reset")).clicked() {
                                    tools = RegionTools::default();
                                }
                            });
                        });
                    } else {
                        ui.label(
                            RichText::new(i18n::t("settings.region_tools.hint"))
                                .size(12.5)
                                .color(palette.muted),
                        );
                        ui.add_space(4.0);
                        if ui.button(i18n::t("settings.region_tools.reset")).clicked() {
                            tools = RegionTools::default();
                        }
                    }
                } else {
                    ui.label(
                        RichText::new(i18n::t("settings.region_tools.hint"))
                            .size(12.5)
                            .color(palette.muted),
                    );
                }
            });
        if tools != self.settings.region_tools {
            self.settings.region_tools = tools;
            self.mark_dirty();
        }
    }

    fn shortcuts_section(&mut self, ui: &mut Ui, filter: &Filter<'_>) {
        let palette = Palette::from_ui(ui);
        let visible_slots: Vec<_> = HotkeySlot::ALL
            .into_iter()
            .filter(|slot| filter.row(slot.label_key(), "settings.hotkeys.hint"))
            .collect();
        if visible_slots.is_empty() {
            return;
        }
        design::sheet(ui).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 7.0;
            if self.settings.hotkeys != Hotkeys::default() {
                ui.horizontal(|ui| {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui
                            .add(
                                Button::new(
                                    RichText::new(i18n::t("settings.hotkeys.reset"))
                                        .size(12.5)
                                        .color(palette.accent),
                                )
                                .fill(palette.accent_soft)
                                .stroke(Stroke::new(1.0, palette.accent.gamma_multiply(0.35)))
                                .corner_radius(8),
                            )
                            .clicked()
                        {
                            self.settings.hotkeys = Hotkeys::default();
                            self.stop_recording();
                            self.refresh_hotkey_errors();
                            self.mark_dirty();
                        }
                    });
                });
                ui.separator();
            }
            for (idx, slot) in visible_slots.into_iter().enumerate() {
                if idx > 0 {
                    ui.separator();
                }
                let accelerator = slot.get(&self.settings.hotkeys).to_string();
                let bound = !accelerator.trim().is_empty();
                let recording = self.recording == Some(slot);
                let text = if recording {
                    self.recording_label()
                } else {
                    display_accelerator(&accelerator)
                };
                let mode = i18n::t(slot.label_key());
                let aria = if recording {
                    i18n::tp("settings.hotkey.aria_recording", &[("mode", &mode)])
                } else if bound {
                    i18n::tp(
                        "settings.hotkey.aria_current",
                        &[
                            ("mode", &mode),
                            ("accelerator", &display_accelerator(&accelerator)),
                        ],
                    )
                } else {
                    i18n::tp("settings.hotkey.aria_unbound", &[("mode", &mode)])
                };
                let error = slot
                    .error(&self.hotkey_errors)
                    .map(|detail| i18n::tp("settings.hotkey.error_prefix", &[("detail", detail)]));
                let mut start = false;
                let mut clear = false;
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(mode.clone())
                            .size(14.5)
                            .strong()
                            .variation("wght", 600.0)
                            .color(palette.ink),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if slot.optional()
                            && bound
                            && !recording
                            && ui
                                .add(
                                    Button::new(
                                        RichText::new(i18n::t("settings.hotkeys.clear"))
                                            .size(12.5)
                                            .color(palette.muted),
                                    )
                                    .fill(palette.panel)
                                    .stroke(Stroke::new(1.0, palette.line))
                                    .corner_radius(7),
                                )
                                .clicked()
                        {
                            clear = true;
                        }
                        let response = if bound && !recording {
                            design::keycaps(ui, &text, true)
                        } else {
                            let stroke = if recording {
                                Stroke::new(1.5, palette.accent)
                            } else {
                                Stroke::new(1.0, palette.line_strong)
                            };
                            let fill = if recording {
                                palette.accent_soft
                            } else {
                                palette.panel
                            };
                            let fg = if recording {
                                palette.accent
                            } else {
                                palette.muted
                            };
                            ui.add(
                                Button::new(RichText::new(text).color(fg).strong())
                                    .min_size(vec2(132.0, 32.0))
                                    .fill(fill)
                                    .stroke(stroke)
                                    .corner_radius(8),
                            )
                        }
                        .on_hover_text(aria);
                        if response.clicked() {
                            start = true;
                            response.request_focus();
                        }
                    });
                });
                if start {
                    self.start_recording(slot);
                    ui.ctx().request_repaint();
                }
                if clear {
                    slot.set(&mut self.settings.hotkeys, String::new());
                    self.stop_recording();
                    self.refresh_hotkey_errors();
                    self.mark_dirty();
                }
                if let Some(error) = error {
                    error_label(ui, &error);
                }
            }
        });
    }

    fn recording_section(&mut self, ui: &mut Ui, filter: &Filter<'_>) {
        let show_enabled = filter.row(
            "settings.recording.enabled_label",
            "settings.recording.enabled_hint",
        );
        let show_format = filter.row_with(&[
            "settings.recording.format_label",
            "settings.recording.format_hint",
            "settings.recording.format.gif",
            "settings.recording.format.webp",
            "settings.recording.format.mp4",
        ]);
        let show_fps = filter.row(
            "settings.recording.fps_label",
            "settings.recording.fps_hint",
        );
        let show_cursor = filter.row(
            "settings.recording.cursor_label",
            "settings.recording.cursor_hint",
        );
        let show_clicks = filter.row(
            "settings.recording.clicks_label",
            "settings.recording.clicks_hint",
        );
        let show_keys = filter.row(
            "settings.recording.keystrokes_label",
            "settings.recording.keystrokes_hint",
        );
        if !(show_enabled || show_format || show_fps || show_cursor || show_clicks || show_keys) {
            return;
        }
        let mut recording = self.settings.recording;
        design::sheet(ui).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 8.0;
            let mut drew = false;

            if show_enabled {
                drew = true;
                let mut value = recording.enabled;
                let response = labeled_row(
                    ui,
                    "recording-enabled",
                    "settings.recording.enabled_label",
                    "settings.recording.enabled_hint",
                    |ui, label| {
                        let name = i18n::t("settings.recording.enabled_label");
                        ui.add(design::toggle_labeled(&mut value, &name))
                            .labelled_by(label)
                    },
                );
                if response.changed() {
                    recording.enabled = value;
                }
            }

            let enabled = recording.enabled;
            if show_format {
                if drew {
                    ui.separator();
                }
                drew = true;
                let mut format = recording.format;
                let options = [
                    (RecordFormat::Gif, i18n::t("settings.recording.format.gif")),
                    (
                        RecordFormat::Webp,
                        i18n::t("settings.recording.format.webp"),
                    ),
                    (RecordFormat::Mp4, i18n::t("settings.recording.format.mp4")),
                ];
                labeled_row(
                    ui,
                    "recording-format",
                    "settings.recording.format_label",
                    "settings.recording.format_hint",
                    |ui, _label| {
                        radio_group(ui, "recording-format-group", &mut format, &options, enabled);
                        ui.allocate_response(egui::Vec2::ZERO, egui::Sense::hover())
                    },
                );
                if format != recording.format {
                    recording.format = format;
                }
            }

            if show_fps {
                if drew {
                    ui.separator();
                }
                let mut fps =
                    crate::record::resolve_recording_fps(recording.format, recording.fps);
                let options = [10_u32, 15, 30]
                    .into_iter()
                    .map(|value| {
                        (
                            value,
                            i18n::tp(
                                "settings.recording.fps_option",
                                &[("fps", &value.to_string())],
                            ),
                        )
                    })
                    .collect::<Vec<_>>();
                labeled_row(
                    ui,
                    "recording-fps",
                    "settings.recording.fps_label",
                    "settings.recording.fps_hint",
                    |ui, _label| {
                        radio_group(ui, "recording-fps-group", &mut fps, &options, enabled);
                        ui.allocate_response(egui::Vec2::ZERO, egui::Sense::hover())
                    },
                );
                if fps != crate::record::resolve_recording_fps(recording.format, recording.fps) {
                    recording.fps = Some(fps);
                }
            }

            if show_cursor {
                if drew {
                    ui.separator();
                }
                drew = true;
                let mut value = recording.capture_cursor;
                let response = labeled_row(
                    ui,
                    "recording-cursor",
                    "settings.recording.cursor_label",
                    "settings.recording.cursor_hint",
                    |ui, label| {
                        let name = i18n::t("settings.recording.cursor_label");
                        ui.add_enabled(enabled, design::toggle_labeled(&mut value, &name))
                            .labelled_by(label)
                    },
                );
                if response.changed() {
                    recording.capture_cursor = value;
                }
            }

            if show_clicks {
                if drew {
                    ui.separator();
                }
                drew = true;
                let supported = crate::record::input_overlay::clicks_supported();
                let mut value = supported && recording.highlight_clicks;
                let response = labeled_row(
                    ui,
                    "recording-clicks",
                    "settings.recording.clicks_label",
                    "settings.recording.clicks_hint",
                    |ui, label| {
                        let name = i18n::t("settings.recording.clicks_label");
                        let resp = ui
                            .add_enabled(enabled && supported, design::toggle_labeled(&mut value, &name))
                            .labelled_by(label);
                        if !supported {
                            resp.on_disabled_hover_text(i18n::t("record.input_overlay.unsupported"))
                        } else {
                            resp
                        }
                    },
                );
                if supported && response.changed() {
                    recording.highlight_clicks = value;
                }
                if !supported {
                    design::status_badge(
                        ui,
                        &i18n::t("record.input_overlay.unsupported"),
                        BadgeTone::Neutral,
                    );
                }
            }

            if show_keys {
                if drew {
                    ui.separator();
                }
                let supported = crate::record::input_overlay::keystrokes_supported();
                let mut value = supported && recording.show_keystrokes;
                let response = labeled_row(
                    ui,
                    "recording-keystrokes",
                    "settings.recording.keystrokes_label",
                    "settings.recording.keystrokes_hint",
                    |ui, label| {
                        let name = i18n::t("settings.recording.keystrokes_label");
                        let resp = ui
                            .add_enabled(enabled && supported, design::toggle_labeled(&mut value, &name))
                            .labelled_by(label);
                        if !supported {
                            resp.on_disabled_hover_text(i18n::t("record.input_overlay.unsupported"))
                        } else {
                            resp
                        }
                    },
                );
                if supported && response.changed() {
                    recording.show_keystrokes = value;
                }
                if !supported {
                    design::status_badge(
                        ui,
                        &i18n::t("record.input_overlay.unsupported"),
                        BadgeTone::Neutral,
                    );
                }
            }

            if !enabled {
                ui.add_space(4.0);
                design::status_badge(
                    ui,
                    &i18n::t("settings.recording.unavailable"),
                    BadgeTone::Neutral,
                );
            }
        });

        if recording != self.settings.recording {
            self.settings.recording = recording.sanitized();
            self.mark_dirty();
        }
    }

    fn history_section(&mut self, ui: &mut Ui, filter: &Filter<'_>) {
        let palette = Palette::from_ui(ui);
        let show_enabled = filter.row(
            "settings.history.enabled_label",
            "settings.history.enabled_hint",
        );
        let show_limit = filter.row(
            "settings.history.limit_label",
            "settings.history.limit_hint",
        );
        let show_ocr_index = filter.row(
            "settings.history.ocr_index_label",
            "settings.history.ocr_index_hint",
        );
        let show_storage = filter.row(
            "settings.history.storage_label",
            "settings.history.storage_hint",
        );
        let show_open = filter.row("settings.history.open_label", "settings.history.open_hint");
        if !(show_enabled || show_limit || show_ocr_index || show_storage || show_open) {
            return;
        }
        let mut history = self.settings.history;
        design::sheet(ui).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 8.0;
            let mut drew = false;

            if show_enabled {
                drew = true;
                let mut value = history.enabled;
                let response = labeled_row(
                    ui,
                    "history-enabled",
                    "settings.history.enabled_label",
                    "settings.history.enabled_hint",
                    |ui, label| {
                        let name = i18n::t("settings.history.enabled_label");
                        ui.add(design::toggle_labeled(&mut value, &name))
                            .labelled_by(label)
                    },
                );
                if response.changed() {
                    history.enabled = value;
                }
            }

            if show_limit {
                if drew {
                    ui.separator();
                }
                drew = true;
                let response = labeled_row(
                    ui,
                    "history-limit",
                    "settings.history.limit_label",
                    "settings.history.limit_hint",
                    |ui, label| {
                        ui.horizontal(|ui| {
                            let response = ui
                                .add(
                                    TextEdit::singleline(&mut self.history_draft)
                                        .desired_width(64.0),
                                )
                                .labelled_by(label);
                            ui.label(i18n::t("settings.unit.records"));
                            response
                        })
                        .inner
                    },
                );
                if response.lost_focus() {
                    match self
                        .history_draft
                        .trim()
                        .parse::<u32>()
                        .ok()
                        .filter(|limit| (MIN_HISTORY_LIMIT..=MAX_HISTORY_LIMIT).contains(limit))
                    {
                        Some(limit) => {
                            self.history_error = None;
                            history.limit = limit;
                        }
                        None => {
                            self.history_error = Some(i18n::t("settings.history.limit_error"));
                        }
                    }
                }
                if !response.has_focus() && self.history_error.is_none() {
                    self.history_draft = history.limit.to_string();
                }
                if let Some(error) = self.history_error.clone() {
                    error_label(ui, &error);
                }
            }

            if show_ocr_index {
                if drew {
                    ui.separator();
                }
                drew = true;
                let mut value = history.ocr_index_enabled;
                let response = labeled_row(
                    ui,
                    "history-ocr-index",
                    "settings.history.ocr_index_label",
                    "settings.history.ocr_index_hint",
                    |ui, label| {
                        let name = i18n::t("settings.history.ocr_index_label");
                        ui.add(design::toggle_labeled(&mut value, &name))
                            .labelled_by(label)
                    },
                );
                if response.changed() {
                    history.ocr_index_enabled = value;
                }
            }

            if show_storage {
                if drew {
                    ui.separator();
                }
                drew = true;
                let stats = self.history_disk_stats;
                let summary = i18n::tp(
                    "settings.history.storage_summary",
                    &[
                        ("size", &crate::updates::format_bytes(stats.total_bytes)),
                        ("count", &stats.entry_count.to_string()),
                        ("indexed", &stats.indexed_count.to_string()),
                    ],
                );
                labeled_row(
                    ui,
                    "history-storage",
                    "settings.history.storage_label",
                    "settings.history.storage_hint",
                    |ui, _label| {
                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing.y = 6.0;
                            ui.label(RichText::new(&summary).size(12.5).color(palette.ink));
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                                if ui
                                    .button(i18n::t("settings.history.cleanup_orphans"))
                                    .clicked()
                                {
                                    self.commands.push(SettingsCommand::CleanupHistoryOrphans);
                                }
                                if ui
                                    .button(i18n::t("settings.history.rebuild_ocr"))
                                    .clicked()
                                {
                                    self.commands.push(SettingsCommand::RebuildHistoryOcrIndex);
                                }
                                if ui
                                    .button(i18n::t("settings.history.clear_ocr"))
                                    .clicked()
                                {
                                    self.commands.push(SettingsCommand::ClearHistoryOcrIndex);
                                }
                            });
                        });
                        ui.allocate_response(egui::Vec2::ZERO, egui::Sense::hover())
                    },
                );
            }

            if show_open {
                if drew {
                    ui.separator();
                }
                labeled_row(
                    ui,
                    "history-open",
                    "settings.history.open_label",
                    "settings.history.open_hint",
                    |ui, _label| {
                        if design::action(
                            ui,
                            "history",
                            &i18n::t("settings.history.open_button"),
                            false,
                        )
                        .clicked()
                        {
                            self.commands
                                .push(SettingsCommand::Open(WindowKey::History));
                        }
                        ui.allocate_response(egui::Vec2::ZERO, egui::Sense::hover())
                    },
                );
            }
        });

        if history != self.settings.history {
            let next = history.sanitized();
            if next.limit != self.settings.history.limit {
                self.commands
                    .push(SettingsCommand::PruneHistory(next.limit));
            }
            self.settings.history = next;
            self.mark_dirty();
        }
    }

    fn export_section(&mut self, ui: &mut Ui, filter: &Filter<'_>) {
        let palette = Palette::from_ui(ui);
        let mut export = self.settings.export.clone();
        let mut slider_dragging = false;
        let mut slider_commit = false;
        let mut non_slider_export_changed = false;

        let show_dir = filter.row("settings.export.dir_label", "settings.export.dir_hint");
        let show_format = filter.row(
            "settings.export.format_label",
            "settings.export.format_hint",
        );
        let show_quality = filter.row(
            "settings.export.quality_label",
            "settings.export.quality_hint",
        );
        if show_dir || show_format || show_quality {
            design::sheet(ui).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.spacing_mut().item_spacing.y = 8.0;
                ui.label(
                    RichText::new(i18n::t("settings.export.defaults_title"))
                        .size(16.0)
                        .strong()
                        .variation("wght", 625.0)
                        .color(palette.ink),
                );
                let mut drew = false;

                if show_dir {
                    drew = true;
                    let has_configured = export.effective_configured_dir().is_some();
                    let (display_dir, hover_dir, missing) = format_save_dir_display(&export);
                    labeled_row(
                        ui,
                        "export-default-dir",
                        "settings.export.dir_label",
                        "settings.export.dir_hint",
                        |ui, _label| {
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                                if design::action(
                                    ui,
                                    "folder",
                                    &i18n::t("settings.export.dir_choose"),
                                    false,
                                )
                                .clicked()
                                {
                                    self.commands.push(SettingsCommand::PickExportDirectory);
                                }
                                if ui
                                    .add(
                                        Button::new(
                                            RichText::new(i18n::t("settings.export.dir_open"))
                                                .size(12.5)
                                                .color(palette.ink),
                                        )
                                        .fill(palette.panel)
                                        .stroke(Stroke::new(1.0, palette.line))
                                        .corner_radius(7),
                                    )
                                    .clicked()
                                {
                                    self.commands.push(SettingsCommand::OpenExportDirectory);
                                }
                                if has_configured
                                    && ui
                                        .add(
                                            Button::new(
                                                RichText::new(i18n::t("settings.export.dir_clear"))
                                                    .size(12.5)
                                                    .color(palette.muted),
                                            )
                                            .fill(palette.panel)
                                            .stroke(Stroke::new(1.0, palette.line))
                                            .corner_radius(7),
                                        )
                                        .clicked()
                                {
                                    export.save_dir = None;
                                    export.last_dir = None;
                                }
                            });
                            ui.allocate_response(egui::Vec2::ZERO, egui::Sense::hover())
                        },
                    );
                    render_save_dir_banner(ui, &palette, &display_dir, &hover_dir, missing);
                }

                if show_format {
                    if drew {
                        ui.separator();
                    }
                    drew = true;
                    let mut format = export.last_format;
                    let options = [
                        (ExportFormat::Png, ExportFormat::Png.label().to_string()),
                        (ExportFormat::Jpeg, ExportFormat::Jpeg.label().to_string()),
                        (ExportFormat::Webp, ExportFormat::Webp.label().to_string()),
                    ];
                    labeled_row(
                        ui,
                        "export-default-format",
                        "settings.export.format_label",
                        "settings.export.format_hint",
                        |ui, _label| {
                            radio_group(
                                ui,
                                "export-default-format-group",
                                &mut format,
                                &options,
                                true,
                            );
                            ui.allocate_response(egui::Vec2::ZERO, egui::Sense::hover())
                        },
                    );
                    if format != export.last_format {
                        export.last_format = format;
                    }
                }

                if show_quality {
                    if drew {
                        ui.separator();
                    }
                    let mut quality = export.quality;
                    let options = [
                        (ExportQuality::High, i18n::t("settings.export.quality.high")),
                        (
                            ExportQuality::Medium,
                            i18n::t("settings.export.quality.medium"),
                        ),
                        (ExportQuality::Low, i18n::t("settings.export.quality.low")),
                    ];
                    labeled_row(
                        ui,
                        "export-default-quality",
                        "settings.export.quality_label",
                        "settings.export.quality_hint",
                        |ui, _label| {
                            radio_group(
                                ui,
                                "export-default-quality-group",
                                &mut quality,
                                &options,
                                true,
                            );
                            ui.allocate_response(egui::Vec2::ZERO, egui::Sense::hover())
                        },
                    );
                    if quality != export.quality {
                        export.quality = quality;
                    }
                }
            });
            ui.add_space(12.0);
        }

        let show_apply = filter.row(
            "settings.export.apply_label",
            "settings.export.beautify_hint",
        );
        let show_bg_mode = filter.row(
            "settings.export.bg_mode_label",
            "settings.export.bg_mode_hint",
        );
        let show_preset = filter.row_with(&[
            "settings.export.preset_label",
            "settings.export.beautify_hint",
            "settings.export.preset.paper",
            "settings.export.preset.slate",
            "settings.export.preset.ink",
            "settings.export.preset.dawn",
            "settings.export.preset.ocean",
            "settings.export.preset.dusk",
        ]);
        let show_aspect = filter.row(
            "settings.export.aspect_label",
            "settings.export.aspect_hint",
        );
        let show_padding = filter.row(
            "settings.export.padding_label",
            "settings.export.padding_hint",
        );
        let show_radius = filter.row(
            "settings.export.radius_label",
            "settings.export.radius_hint",
        );
        let show_frame = filter.row(
            "settings.export.frame_label",
            "settings.export.frame_hint",
        );
        let show_shadow = filter.row(
            "settings.export.shadow_label",
            "settings.export.shadow_hint",
        );
        let show_watermark = filter.row(
            "settings.export.watermark_label",
            "settings.export.watermark_hint",
        );
        let show_beautify_card = show_apply
            || show_bg_mode
            || show_preset
            || show_aspect
            || show_padding
            || show_radius
            || show_frame
            || show_shadow
            || show_watermark;

        if show_beautify_card {
            design::sheet(ui).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.spacing_mut().item_spacing.y = 8.0;

                if !export.apply_beautify && ui.available_width() >= 380.0 {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(i18n::t("settings.export.beautify_title"))
                                .size(16.0)
                                .strong()
                                .variation("wght", 625.0)
                                .color(palette.ink),
                        );
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            design::status_badge(
                                ui,
                                &i18n::t("settings.export.beautify_disabled"),
                                BadgeTone::Neutral,
                            );
                        });
                    });
                } else {
                    ui.label(
                        RichText::new(i18n::t("settings.export.beautify_title"))
                            .size(16.0)
                            .strong()
                            .variation("wght", 625.0)
                            .color(palette.ink),
                    );
                    if !export.apply_beautify {
                        design::status_badge(
                            ui,
                            &i18n::t("settings.export.beautify_disabled"),
                            BadgeTone::Neutral,
                        );
                    }
                }
                ui.label(
                    RichText::new(i18n::t("settings.export.beautify_hint"))
                        .size(13.0)
                        .color(palette.muted),
                );

                // 默认美化实时缩略预览：随背景源、比例、内边距、圆角、边框与阴影即时变化。
                ui.add_space(4.0);
                Frame::new()
                    .fill(palette.panel)
                    .stroke(Stroke::new(1.0, palette.line))
                    .corner_radius(CornerRadius::same(12))
                    .inner_margin(egui::Margin::symmetric(14, 12))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.vertical_centered(|ui| {
                            let preview_w = ui.available_width().clamp(180.0, 360.0);
                            design::live_beautify_preview(
                                ui,
                                &export.beautify,
                                vec2(preview_w, 128.0),
                            );
                        });
                    });

                if show_apply {
                    let mut value = export.apply_beautify;
                    let response = labeled_row(
                        ui,
                        "export-apply-beautify",
                        "settings.export.apply_label",
                        "",
                        |ui, label| {
                            let name = i18n::t("settings.export.apply_label");
                            ui.add(design::toggle_labeled(&mut value, &name))
                                .labelled_by(label)
                        },
                    );
                    if response.changed() {
                        export.apply_beautify = value;
                        non_slider_export_changed = true;
                    }
                }

                let beautify_on = export.apply_beautify;
                let show_advanced = beautify_on || !self.search.trim().is_empty();
                if show_bg_mode && show_advanced {
                    ui.separator();
                    let current_kind = match &export.beautify.background_mode {
                        crate::beautify::BeautifyBackgroundMode::Preset => 0usize,
                        crate::beautify::BeautifyBackgroundMode::Solid { .. } => 1,
                        crate::beautify::BeautifyBackgroundMode::Gradient { .. } => 2,
                        crate::beautify::BeautifyBackgroundMode::Image { .. } => 3,
                        crate::beautify::BeautifyBackgroundMode::Transparent => 4,
                    };
                    let mut next_kind = current_kind;
                    let mode_options = [
                        (0usize, i18n::t("preview.beautify.bg_mode.preset")),
                        (1, i18n::t("preview.beautify.bg_mode.solid")),
                        (2, i18n::t("preview.beautify.bg_mode.gradient")),
                        (3, i18n::t("preview.beautify.bg_mode.image")),
                        (4, i18n::t("preview.beautify.bg_mode.transparent")),
                    ];
                    labeled_row(
                        ui,
                        "export-bg-mode",
                        "settings.export.bg_mode_label",
                        "settings.export.bg_mode_hint",
                        |ui, _label| {
                            radio_group(
                                ui,
                                "export-bg-mode-group",
                                &mut next_kind,
                                &mode_options,
                                beautify_on,
                            );
                            ui.allocate_response(egui::Vec2::ZERO, egui::Sense::hover())
                        },
                    );
                    if next_kind != current_kind {
                        export.beautify.background_mode = match next_kind {
                            0 => crate::beautify::BeautifyBackgroundMode::Preset,
                            1 => {
                                let color = crate::beautify::DEFAULT_SOLID_COLOR.to_string();
                                self.beautify_solid_draft = color.clone();
                                crate::beautify::BeautifyBackgroundMode::Solid { color }
                            }
                            2 => {
                                let start = crate::beautify::DEFAULT_GRADIENT_START.to_string();
                                let end = crate::beautify::DEFAULT_GRADIENT_END.to_string();
                                self.beautify_grad_start_draft = start.clone();
                                self.beautify_grad_end_draft = end.clone();
                                crate::beautify::BeautifyBackgroundMode::Gradient {
                                    start,
                                    end,
                                    angle_deg: crate::beautify::DEFAULT_GRADIENT_ANGLE,
                                }
                            }
                            3 => crate::beautify::BeautifyBackgroundMode::Image {
                                path: String::new(),
                                blur: 0.0,
                                fit: crate::beautify::BackgroundImageFit::Cover,
                            },
                            _ => crate::beautify::BeautifyBackgroundMode::Transparent,
                        };
                        non_slider_export_changed = true;
                    }

                    match &mut export.beautify.background_mode {
                        crate::beautify::BeautifyBackgroundMode::Solid { color } => {
                            ui.horizontal_wrapped(|ui| {
                                ui.add_enabled_ui(beautify_on, |ui| {
                                    let lbl = ui.label(
                                        RichText::new(i18n::t("preview.beautify.solid_color"))
                                            .size(12.5)
                                            .color(palette.muted),
                                    );
                                    let edit = ui
                                        .add(
                                            TextEdit::singleline(&mut self.beautify_solid_draft)
                                                .desired_width(92.0)
                                                .char_limit(9),
                                        )
                                        .labelled_by(lbl.id);
                                    if edit.changed() {
                                        let trimmed = self.beautify_solid_draft.trim();
                                        if parse_hex_color(trimmed).is_some() {
                                            *color = trimmed.to_string();
                                            non_slider_export_changed = true;
                                        }
                                    } else if edit.lost_focus()
                                        && parse_hex_color(self.beautify_solid_draft.trim())
                                            .is_none()
                                    {
                                        self.beautify_solid_draft = color.clone();
                                    }
                                });
                            });
                        }
                        crate::beautify::BeautifyBackgroundMode::Gradient {
                            start,
                            end,
                            angle_deg,
                        } => {
                            ui.horizontal_wrapped(|ui| {
                                ui.add_enabled_ui(beautify_on, |ui| {
                                    let s_lbl = ui.label(
                                        RichText::new(i18n::t("preview.beautify.gradient_start"))
                                            .size(12.5)
                                            .color(palette.muted),
                                    );
                                    let s_edit = ui
                                        .add(
                                            TextEdit::singleline(
                                                &mut self.beautify_grad_start_draft,
                                            )
                                            .desired_width(82.0)
                                            .char_limit(9),
                                        )
                                        .labelled_by(s_lbl.id);
                                    if s_edit.changed() {
                                        let trimmed = self.beautify_grad_start_draft.trim();
                                        if parse_hex_color(trimmed).is_some() {
                                            *start = trimmed.to_string();
                                            non_slider_export_changed = true;
                                        }
                                    } else if s_edit.lost_focus()
                                        && parse_hex_color(self.beautify_grad_start_draft.trim())
                                            .is_none()
                                    {
                                        self.beautify_grad_start_draft = start.clone();
                                    }
                                    let e_lbl = ui.label(
                                        RichText::new(i18n::t("preview.beautify.gradient_end"))
                                            .size(12.5)
                                            .color(palette.muted),
                                    );
                                    let e_edit = ui
                                        .add(
                                            TextEdit::singleline(
                                                &mut self.beautify_grad_end_draft,
                                            )
                                            .desired_width(82.0)
                                            .char_limit(9),
                                        )
                                        .labelled_by(e_lbl.id);
                                    if e_edit.changed() {
                                        let trimmed = self.beautify_grad_end_draft.trim();
                                        if parse_hex_color(trimmed).is_some() {
                                            *end = trimmed.to_string();
                                            non_slider_export_changed = true;
                                        }
                                    } else if e_edit.lost_focus()
                                        && parse_hex_color(self.beautify_grad_end_draft.trim())
                                            .is_none()
                                    {
                                        self.beautify_grad_end_draft = end.clone();
                                    }
                                    let a_lbl = ui.label(
                                        RichText::new(i18n::t("preview.beautify.gradient_angle"))
                                            .size(12.5)
                                            .color(palette.muted),
                                    );
                                    let angle_resp = ui
                                        .add(
                                            Slider::new(angle_deg, 0.0..=360.0)
                                                .step_by(5.0)
                                                .suffix("°"),
                                        )
                                        .labelled_by(a_lbl.id);
                                    if angle_resp.dragged() {
                                        slider_dragging = true;
                                        if angle_resp.changed() {
                                            self.pending_slider_save = true;
                                        }
                                    } else if angle_resp.drag_stopped() {
                                        if self.pending_slider_save || angle_resp.changed() {
                                            self.pending_slider_save = false;
                                            slider_commit = true;
                                        }
                                    } else if angle_resp.changed() {
                                        slider_commit = true;
                                    }
                                });
                            });
                        }
                        crate::beautify::BeautifyBackgroundMode::Image { path, blur, fit } => {
                            let has_path = !path.trim().is_empty();
                            ui.horizontal_wrapped(|ui| {
                                ui.add_enabled_ui(beautify_on, |ui| {
                                    if design::action(
                                        ui,
                                        "folder",
                                        &i18n::t("preview.beautify.image_choose"),
                                        false,
                                    )
                                    .clicked()
                                    {
                                        self.commands.push(SettingsCommand::PickBeautifyImage);
                                    }
                                    if has_path
                                        && design::choice(
                                            ui,
                                            &i18n::t("preview.beautify.image_clear"),
                                            false,
                                            None,
                                        )
                                        .clicked()
                                    {
                                        path.clear();
                                        non_slider_export_changed = true;
                                    }
                                    let b_lbl = ui.label(
                                        RichText::new(i18n::t("preview.beautify.image_blur"))
                                            .size(12.5)
                                            .color(palette.muted),
                                    );
                                    let blur_resp = ui
                                        .add(
                                            Slider::new(
                                                blur,
                                                0.0..=crate::beautify::MAX_BG_IMAGE_BLUR,
                                            )
                                            .step_by(1.0)
                                            .suffix(" px"),
                                        )
                                        .labelled_by(b_lbl.id);
                                    if blur_resp.dragged() {
                                        slider_dragging = true;
                                        if blur_resp.changed() {
                                            self.pending_slider_save = true;
                                        }
                                    } else if blur_resp.drag_stopped() {
                                        if self.pending_slider_save || blur_resp.changed() {
                                            self.pending_slider_save = false;
                                            slider_commit = true;
                                        }
                                    } else if blur_resp.changed() {
                                        slider_commit = true;
                                    }
                                    let mut next_fit = *fit;
                                    let fit_options = [
                                        (
                                            crate::beautify::BackgroundImageFit::Cover,
                                            i18n::t("preview.beautify.image_fit.cover"),
                                        ),
                                        (
                                            crate::beautify::BackgroundImageFit::Contain,
                                            i18n::t("preview.beautify.image_fit.contain"),
                                        ),
                                        (
                                            crate::beautify::BackgroundImageFit::Stretch,
                                            i18n::t("preview.beautify.image_fit.stretch"),
                                        ),
                                    ];
                                    radio_group(
                                        ui,
                                        "export-bg-fit-group",
                                        &mut next_fit,
                                        &fit_options,
                                        beautify_on,
                                    );
                                    if next_fit != *fit {
                                        *fit = next_fit;
                                        non_slider_export_changed = true;
                                    }
                                });
                            });
                            if crate::beautify::background_image_missing(&export.beautify) {
                                design::status_badge(
                                    ui,
                                    &i18n::t("preview.beautify.image_missing"),
                                    BadgeTone::Warning,
                                );
                            }
                        }
                        crate::beautify::BeautifyBackgroundMode::Transparent => {
                            if export.last_format == ExportFormat::Jpeg {
                                design::status_badge(
                                    ui,
                                    &i18n::t("preview.beautify.transparent_jpeg_hint"),
                                    BadgeTone::Warning,
                                );
                            }
                        }
                        crate::beautify::BeautifyBackgroundMode::Preset => {}
                    }
                }

                if show_preset {
                    ui.separator();
                    let mut preset = export.beautify.preset.clone();
                    let options = design::BEAUTIFY_PRESETS
                        .iter()
                        .map(|(id, label, ..)| ((*id).to_string(), i18n::t(label)))
                        .collect::<Vec<_>>();
                    labeled_row(
                        ui,
                        "export-preset",
                        "settings.export.preset_label",
                        "",
                        |ui, _label| {
                            choices(
                                ui,
                                "export-preset-group",
                                &mut preset,
                                &options,
                                beautify_on,
                                |ui, preset, label, selected| {
                                    let color = design::BEAUTIFY_PRESETS
                                        .iter()
                                        .find(|(id, ..)| *id == preset)
                                        .map(|(_, _, [r, g, b], _)| {
                                            Color32::from_rgb(*r, *g, *b)
                                        });
                                    design::choice(ui, label, selected, color)
                                },
                            );
                            ui.allocate_response(egui::Vec2::ZERO, egui::Sense::hover())
                        },
                    );
                    if preset != export.beautify.preset {
                        export.beautify.preset = preset;
                        non_slider_export_changed = true;
                    }
                }

                if show_aspect && show_advanced {
                    ui.separator();
                    let mut aspect = export.beautify.aspect_ratio;
                    let aspect_options = crate::beautify::BeautifyAspectRatio::ALL
                        .iter()
                        .map(|&ratio| {
                            let label = ratio
                                .short_label()
                                .map(str::to_owned)
                                .unwrap_or_else(|| i18n::t("preview.beautify.aspect.auto"));
                            (ratio, label)
                        })
                        .collect::<Vec<_>>();
                    labeled_row(
                        ui,
                        "export-aspect-ratio",
                        "settings.export.aspect_label",
                        "settings.export.aspect_hint",
                        |ui, _label| {
                            radio_group(
                                ui,
                                "export-aspect-group",
                                &mut aspect,
                                &aspect_options,
                                beautify_on,
                            );
                            ui.allocate_response(egui::Vec2::ZERO, egui::Sense::hover())
                        },
                    );
                    if aspect != export.beautify.aspect_ratio {
                        export.beautify.aspect_ratio = aspect;
                        non_slider_export_changed = true;
                    }
                }

                if show_padding {
                    ui.separator();
                    let mut padding = export.beautify.padding;
                    let response = labeled_row(
                        ui,
                        "export-padding",
                        "settings.export.padding_label",
                        "settings.export.padding_hint",
                        |ui, label| {
                            ui.add_enabled(
                                beautify_on,
                                Slider::new(&mut padding, 0..=MAX_PADDING).suffix(" px"),
                            )
                            .labelled_by(label)
                        },
                    );
                    if response.changed() {
                        export.beautify.padding = padding;
                    }
                    if response.dragged() {
                        slider_dragging = true;
                        if response.changed() {
                            self.pending_slider_save = true;
                        }
                    } else if response.drag_stopped() {
                        if self.pending_slider_save || response.changed() {
                            self.pending_slider_save = false;
                            slider_commit = true;
                        }
                    } else if response.changed() {
                        slider_commit = true;
                    }
                }

                if show_radius {
                    ui.separator();
                    let mut radius = export.beautify.radius;
                    let response = labeled_row(
                        ui,
                        "export-radius",
                        "settings.export.radius_label",
                        "settings.export.radius_hint",
                        |ui, label| {
                            ui.add_enabled(
                                beautify_on,
                                Slider::new(&mut radius, 0..=MAX_RADIUS).suffix(" px"),
                            )
                            .labelled_by(label)
                        },
                    );
                    if response.changed() {
                        export.beautify.radius = radius;
                    }
                    if response.dragged() {
                        slider_dragging = true;
                        if response.changed() {
                            self.pending_slider_save = true;
                        }
                    } else if response.drag_stopped() {
                        if self.pending_slider_save || response.changed() {
                            self.pending_slider_save = false;
                            slider_commit = true;
                        }
                    } else if response.changed() {
                        slider_commit = true;
                    }
                }

                if show_frame && show_advanced {
                    ui.separator();
                    let mut frame_style = export.beautify.frame_style;
                    let frame_options = [
                        (
                            crate::beautify::BeautifyFrameStyle::None,
                            i18n::t("preview.beautify.frame.none"),
                        ),
                        (
                            crate::beautify::BeautifyFrameStyle::MacTitlebar,
                            i18n::t("preview.beautify.frame.mac"),
                        ),
                        (
                            crate::beautify::BeautifyFrameStyle::MinimalBar,
                            i18n::t("preview.beautify.frame.minimal"),
                        ),
                    ];
                    labeled_row(
                        ui,
                        "export-frame-style",
                        "settings.export.frame_label",
                        "settings.export.frame_hint",
                        |ui, _label| {
                            radio_group(
                                ui,
                                "export-frame-group",
                                &mut frame_style,
                                &frame_options,
                                beautify_on,
                            );
                            ui.allocate_response(egui::Vec2::ZERO, egui::Sense::hover())
                        },
                    );
                    if frame_style != export.beautify.frame_style {
                        export.beautify.frame_style = frame_style;
                        non_slider_export_changed = true;
                    }
                    ui.horizontal_wrapped(|ui| {
                        ui.add_enabled_ui(beautify_on, |ui| {
                            let inset_lbl = ui.label(
                                RichText::new(i18n::t("preview.beautify.inset"))
                                    .size(12.5)
                                    .color(palette.muted),
                            );
                            let mut inset = export.beautify.inset;
                            let inset_resp = ui
                                .add(
                                    Slider::new(&mut inset, 0..=crate::beautify::MAX_INSET)
                                        .suffix(" px"),
                                )
                                .labelled_by(inset_lbl.id);
                            if inset_resp.changed() {
                                export.beautify.inset = inset;
                            }
                            if inset_resp.dragged() {
                                slider_dragging = true;
                                if inset_resp.changed() {
                                    self.pending_slider_save = true;
                                }
                            } else if inset_resp.drag_stopped() {
                                if self.pending_slider_save || inset_resp.changed() {
                                    self.pending_slider_save = false;
                                    slider_commit = true;
                                }
                            } else if inset_resp.changed() {
                                slider_commit = true;
                            }

                            let bw_lbl = ui.label(
                                RichText::new(i18n::t("preview.beautify.border"))
                                    .size(12.5)
                                    .color(palette.muted),
                            );
                            let mut bw = export.beautify.border_width;
                            let bw_resp = ui
                                .add(
                                    Slider::new(&mut bw, 0.0..=crate::beautify::MAX_BORDER_WIDTH)
                                        .step_by(1.0)
                                        .suffix(" px"),
                                )
                                .labelled_by(bw_lbl.id);
                            if bw_resp.changed() {
                                export.beautify.border_width = bw;
                            }
                            if bw_resp.dragged() {
                                slider_dragging = true;
                                if bw_resp.changed() {
                                    self.pending_slider_save = true;
                                }
                            } else if bw_resp.drag_stopped() {
                                if self.pending_slider_save || bw_resp.changed() {
                                    self.pending_slider_save = false;
                                    slider_commit = true;
                                }
                            } else if bw_resp.changed() {
                                slider_commit = true;
                            }
                        });
                    });
                }

                if show_shadow {
                    ui.separator();
                    let mut value = export.beautify.shadow;
                    let response = labeled_row(
                        ui,
                        "export-shadow",
                        "settings.export.shadow_label",
                        "settings.export.shadow_hint",
                        |ui, label| {
                            let name = i18n::t("settings.export.shadow_label");
                            ui.add_enabled(
                                beautify_on,
                                design::toggle_labeled(&mut value, &name),
                            )
                            .labelled_by(label)
                        },
                    );
                    if response.changed() {
                        export.beautify.shadow = value;
                        non_slider_export_changed = true;
                    }
                    if export.beautify.shadow && show_advanced {
                        ui.horizontal_wrapped(|ui| {
                            ui.add_enabled_ui(beautify_on, |ui| {
                                let s_lbl = ui.label(
                                    RichText::new(i18n::t("preview.beautify.shadow_strength"))
                                        .size(12.5)
                                        .color(palette.muted),
                                );
                                let mut strength = export.beautify.shadow_strength;
                                let s_resp = ui
                                    .add(Slider::new(&mut strength, 0.0..=1.0))
                                    .labelled_by(s_lbl.id);
                                if s_resp.changed() {
                                    export.beautify.shadow_strength = strength;
                                }
                                if s_resp.dragged() {
                                    slider_dragging = true;
                                    if s_resp.changed() {
                                        self.pending_slider_save = true;
                                    }
                                } else if s_resp.drag_stopped() {
                                    if self.pending_slider_save || s_resp.changed() {
                                        self.pending_slider_save = false;
                                        slider_commit = true;
                                    }
                                } else if s_resp.changed() {
                                    slider_commit = true;
                                }

                                let b_lbl = ui.label(
                                    RichText::new(i18n::t("preview.beautify.shadow_blur"))
                                        .size(12.5)
                                        .color(palette.muted),
                                );
                                let mut blur = export.beautify.shadow_blur;
                                let b_resp = ui
                                    .add(
                                        Slider::new(
                                            &mut blur,
                                            crate::beautify::MIN_SHADOW_BLUR
                                                ..=crate::beautify::MAX_SHADOW_BLUR,
                                        )
                                        .suffix("x"),
                                    )
                                    .labelled_by(b_lbl.id);
                                if b_resp.changed() {
                                    export.beautify.shadow_blur = blur;
                                }
                                if b_resp.dragged() {
                                    slider_dragging = true;
                                    if b_resp.changed() {
                                        self.pending_slider_save = true;
                                    }
                                } else if b_resp.drag_stopped() {
                                    if self.pending_slider_save || b_resp.changed() {
                                        self.pending_slider_save = false;
                                        slider_commit = true;
                                    }
                                } else if b_resp.changed() {
                                    slider_commit = true;
                                }
                            });
                        });
                    }
                }

                if show_watermark && show_advanced {
                    ui.separator();
                    let mut wm_on = export.beautify.watermark.enabled;
                    let response = labeled_row(
                        ui,
                        "export-watermark",
                        "settings.export.watermark_label",
                        "settings.export.watermark_hint",
                        |ui, label| {
                            let name = i18n::t("settings.export.watermark_label");
                            ui.add_enabled(
                                beautify_on,
                                design::toggle_labeled(&mut wm_on, &name),
                            )
                            .labelled_by(label)
                        },
                    );
                    if response.changed() {
                        export.beautify.watermark.enabled = wm_on;
                        non_slider_export_changed = true;
                    }
                    if export.beautify.watermark.enabled {
                        ui.horizontal_wrapped(|ui| {
                            ui.add_enabled_ui(beautify_on, |ui| {
                                let edit = ui.add(
                                    TextEdit::singleline(&mut export.beautify.watermark.text)
                                        .desired_width(180.0)
                                        .char_limit(crate::beautify::MAX_WATERMARK_CHARS)
                                        .hint_text(i18n::t(
                                            "preview.beautify.watermark_placeholder",
                                        )),
                                );
                                let wm_placeholder =
                                    i18n::t("preview.beautify.watermark_placeholder");
                                ui.ctx().accesskit_node_builder(edit.id, |node| {
                                    node.set_label(wm_placeholder);
                                });
                                if edit.lost_focus() {
                                    non_slider_export_changed = true;
                                }
                                let fs_lbl = ui.label(
                                    RichText::new(i18n::t("preview.beautify.watermark_size"))
                                        .size(12.5)
                                        .color(palette.muted),
                                );
                                let mut fs = export.beautify.watermark.font_size;
                                let fs_resp = ui
                                    .add(
                                        Slider::new(
                                            &mut fs,
                                            crate::beautify::MIN_WATERMARK_SIZE
                                                ..=crate::beautify::MAX_WATERMARK_SIZE,
                                        )
                                        .step_by(1.0)
                                        .suffix(" px"),
                                    )
                                    .labelled_by(fs_lbl.id);
                                if fs_resp.changed() {
                                    export.beautify.watermark.font_size = fs;
                                }
                                if fs_resp.dragged() {
                                    slider_dragging = true;
                                    if fs_resp.changed() {
                                        self.pending_slider_save = true;
                                    }
                                } else if fs_resp.drag_stopped() {
                                    if self.pending_slider_save || fs_resp.changed() {
                                        self.pending_slider_save = false;
                                        slider_commit = true;
                                    }
                                } else if fs_resp.changed() {
                                    slider_commit = true;
                                }

                                let op_lbl = ui.label(
                                    RichText::new(i18n::t("preview.beautify.watermark_opacity"))
                                        .size(12.5)
                                        .color(palette.muted),
                                );
                                let mut op = export.beautify.watermark.opacity;
                                let op_resp = ui
                                    .add(Slider::new(
                                        &mut op,
                                        crate::beautify::MIN_WATERMARK_OPACITY
                                            ..=crate::beautify::MAX_WATERMARK_OPACITY,
                                    ))
                                    .labelled_by(op_lbl.id);
                                if op_resp.changed() {
                                    export.beautify.watermark.opacity = op;
                                }
                                if op_resp.dragged() {
                                    slider_dragging = true;
                                    if op_resp.changed() {
                                        self.pending_slider_save = true;
                                    }
                                } else if op_resp.drag_stopped() {
                                    if self.pending_slider_save || op_resp.changed() {
                                        self.pending_slider_save = false;
                                        slider_commit = true;
                                    }
                                } else if op_resp.changed() {
                                    slider_commit = true;
                                }
                            });
                        });
                    }
                }
            });
            ui.add_space(12.0);
        }

        let show_apply_tpl = filter.row(
            "settings.export.apply_template_label",
            "settings.export.apply_template_hint",
        );
        let show_tpl = filter.row(
            "settings.export.template_label",
            "settings.export.template_hint",
        );
        if show_apply_tpl || show_tpl {
            design::sheet(ui).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.spacing_mut().item_spacing.y = 8.0;
                ui.label(
                    RichText::new(i18n::t("settings.section.naming"))
                        .size(16.0)
                        .strong()
                        .variation("wght", 625.0)
                        .color(palette.ink),
                );

                if show_apply_tpl {
                    let mut value = export.use_filename_template;
                    let response = labeled_row(
                        ui,
                        "export-use-template",
                        "settings.export.apply_template_label",
                        "settings.export.apply_template_hint",
                        |ui, label| {
                            let name = i18n::t("settings.export.apply_template_label");
                            ui.add(design::toggle_labeled(&mut value, &name))
                                .labelled_by(label)
                        },
                    );
                    if response.changed() {
                        export.use_filename_template = value;
                    }
                }

                let template_on = export.use_filename_template;
                if show_tpl {
                    if show_apply_tpl {
                        ui.separator();
                    }
                    let template_id = Id::unique("cropmark-filename-template");
                    let response = labeled_row(
                        ui,
                        "export-template",
                        "settings.export.template_label",
                        "settings.export.template_hint",
                        |ui, label| {
                            ui.add_enabled(
                                template_on,
                                TextEdit::singleline(&mut self.template_draft)
                                    .id(template_id)
                                    .desired_width(240.0)
                                    .char_limit(TEMPLATE_MAX),
                            )
                            .labelled_by(label)
                        },
                    );
                    if response.lost_focus() {
                        let sanitized =
                            crate::filename_template::sanitize_template(&self.template_draft);
                        self.template_draft = sanitized.clone();
                        if export.filename_template != sanitized {
                            export.filename_template = sanitized;
                        }
                    }

                    if template_on {
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                            for token in TEMPLATE_TOKENS {
                                if ui
                                    .add(
                                        Button::new(
                                            RichText::new(token)
                                                .monospace()
                                                .size(12.0)
                                                .color(palette.accent),
                                        )
                                        .fill(palette.accent_soft)
                                        .stroke(Stroke::new(
                                            1.0,
                                            palette.accent.gamma_multiply(0.3),
                                        ))
                                        .corner_radius(7),
                                    )
                                    .on_hover_text(i18n::tp(
                                        "settings.export.template_insert_title",
                                        &[("token", token)],
                                    ))
                                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                                    .clicked()
                                {
                                    insert_template_token(
                                        ui.ctx(),
                                        template_id,
                                        &mut self.template_draft,
                                        token,
                                    );
                                    let sanitized = crate::filename_template::sanitize_template(
                                        &self.template_draft,
                                    );
                                    if export.filename_template != sanitized {
                                        export.filename_template = sanitized;
                                    }
                                    self.dirty = true;
                                }
                            }
                        });

                        let example = crate::filename_template::suggest_with(
                            None,
                            true,
                            &self.template_draft,
                            &NameParts::now("region"),
                            "png",
                        );
                        Frame::new()
                            .fill(palette.panel)
                            .stroke(Stroke::new(1.0, palette.line))
                            .corner_radius(CornerRadius::same(9))
                            .inner_margin(egui::Margin::symmetric(12, 8))
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.label(
                                    RichText::new(i18n::tp(
                                        "settings.export.template_preview",
                                        &[("example", &example)],
                                    ))
                                    .monospace()
                                    .size(12.5)
                                    .color(palette.ink),
                                );
                            });
                    }
                    if let Some(notice) = template_notice(&self.template_draft) {
                        if !template_on {
                            ui.label(
                                RichText::new(i18n::t("settings.export.template_disabled"))
                                    .color(palette.muted),
                            );
                        } else {
                            error_label(ui, &notice);
                        }
                    }
                }
            });
            ui.add_space(12.0);
        }

        let mut quick_access = self.settings.quick_access;
        let show_auto_save = filter.row(
            "settings.export.auto_save_label",
            "settings.export.auto_save_hint",
        );
        let show_auto_copy = filter.row(
            "settings.export.auto_copy_label",
            "settings.export.auto_copy_hint",
        );
        let show_qa_enabled = filter.row(
            "settings.quick_access.enabled_label",
            "settings.quick_access.enabled_hint",
        );
        let show_qa_corner = filter.row(
            "settings.quick_access.corner_label",
            "settings.quick_access.corner_hint",
        );
        let show_qa_duration = filter.row(
            "settings.quick_access.duration_label",
            "settings.quick_access.duration_hint",
        );
        if show_auto_save
            || show_auto_copy
            || show_qa_enabled
            || show_qa_corner
            || show_qa_duration
        {
            design::sheet(ui).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.spacing_mut().item_spacing.y = 8.0;
                ui.label(
                    RichText::new(i18n::t("settings.export.workflow_title"))
                        .size(16.0)
                        .strong()
                        .variation("wght", 625.0)
                        .color(palette.ink),
                );
                let mut drew = false;

                if show_auto_save {
                    drew = true;
                    let mut value = export.auto_save;
                    let response = labeled_row(
                        ui,
                        "export-auto-save",
                        "settings.export.auto_save_label",
                        "settings.export.auto_save_hint",
                        |ui, label| {
                            let name = i18n::t("settings.export.auto_save_label");
                            ui.add(design::toggle_labeled(&mut value, &name))
                                .labelled_by(label)
                        },
                    );
                    if response.changed() {
                        export.auto_save = value;
                    }
                }

                if show_auto_copy {
                    if drew {
                        ui.separator();
                    }
                    drew = true;
                    let mut value = export.auto_copy;
                    let response = labeled_row(
                        ui,
                        "export-auto-copy",
                        "settings.export.auto_copy_label",
                        "settings.export.auto_copy_hint",
                        |ui, label| {
                            let name = i18n::t("settings.export.auto_copy_label");
                            ui.add(design::toggle_labeled(&mut value, &name))
                                .labelled_by(label)
                        },
                    );
                    if response.changed() {
                        export.auto_copy = value;
                    }
                }

                if show_qa_enabled {
                    if drew {
                        ui.separator();
                    }
                    drew = true;
                    let mut value = quick_access.enabled;
                    let response = labeled_row(
                        ui,
                        "quick-access-enabled",
                        "settings.quick_access.enabled_label",
                        "settings.quick_access.enabled_hint",
                        |ui, label| {
                            let name = i18n::t("settings.quick_access.enabled_label");
                            ui.add(design::toggle_labeled(&mut value, &name))
                                .labelled_by(label)
                        },
                    );
                    if response.changed() {
                        quick_access.enabled = value;
                    }
                }

                let qa_on = quick_access.enabled;
                if show_qa_corner {
                    if drew {
                        ui.separator();
                    }
                    drew = true;
                    let mut corner = quick_access.corner;
                    let options = [
                        (
                            crate::settings::QuickAccessCorner::TopLeft,
                            i18n::t("settings.quick_access.corner.top_left"),
                        ),
                        (
                            crate::settings::QuickAccessCorner::TopRight,
                            i18n::t("settings.quick_access.corner.top_right"),
                        ),
                        (
                            crate::settings::QuickAccessCorner::BottomLeft,
                            i18n::t("settings.quick_access.corner.bottom_left"),
                        ),
                        (
                            crate::settings::QuickAccessCorner::BottomRight,
                            i18n::t("settings.quick_access.corner.bottom_right"),
                        ),
                    ];
                    labeled_row(
                        ui,
                        "quick-access-corner",
                        "settings.quick_access.corner_label",
                        "settings.quick_access.corner_hint",
                        |ui, _label| {
                            radio_group(
                                ui,
                                "quick-access-corner-group",
                                &mut corner,
                                &options,
                                qa_on,
                            );
                            ui.allocate_response(egui::Vec2::ZERO, egui::Sense::hover())
                        },
                    );
                    if corner != quick_access.corner {
                        quick_access.corner = corner;
                    }
                }

                if show_qa_duration {
                    if drew {
                        ui.separator();
                    }
                    let mut secs = quick_access.duration_secs;
                    let response = labeled_row(
                        ui,
                        "quick-access-duration",
                        "settings.quick_access.duration_label",
                        "settings.quick_access.duration_hint",
                        |ui, label| {
                            ui.add_enabled(
                                qa_on,
                                Slider::new(
                                    &mut secs,
                                    crate::settings::MIN_QUICK_ACCESS_SECONDS
                                        ..=crate::settings::MAX_QUICK_ACCESS_SECONDS,
                                )
                                .suffix(" s"),
                            )
                            .labelled_by(label)
                        },
                    );
                    if response.changed() {
                        quick_access.duration_secs = secs;
                    }
                    if response.dragged() {
                        slider_dragging = true;
                        if response.changed() {
                            self.pending_slider_save = true;
                        }
                    } else if response.drag_stopped() {
                        if self.pending_slider_save || response.changed() {
                            self.pending_slider_save = false;
                            slider_commit = true;
                        }
                    } else if response.changed() {
                        slider_commit = true;
                    }
                }
            });
        }

        // 区分滑块拖动中（仅更新内存态供缩略图 60fps 预览，不触发写盘）与松手/非滑块改动（触发持久化）。
        let sanitized_export = export.sanitized();
        let sanitized_qa = quick_access.sanitized();
        let export_changed = sanitized_export != self.settings.export;
        let qa_changed = sanitized_qa != self.settings.quick_access;
        if export_changed {
            self.settings.export = sanitized_export;
            self.dirty = true;
        }
        if qa_changed {
            self.settings.quick_access = sanitized_qa;
            self.dirty = true;
        }
        if slider_commit
            || non_slider_export_changed
            || ((export_changed || qa_changed) && !slider_dragging && !self.pending_slider_save)
        {
            self.save_needed = true;
        }
    }

    fn general_section(&mut self, ui: &mut Ui, filter: &Filter<'_>) {
        let palette = Palette::from_ui(ui);

        let show_theme = filter.row_with(&[
            "settings.appearance.label",
            "settings.appearance.hint",
            "settings.appearance.system",
            "settings.appearance.light",
            "settings.appearance.dark",
        ]);
        let show_accent = filter.row_with(&[
            "settings.appearance.accent_label",
            "settings.appearance.accent_hint",
            "settings.appearance.accent.cobalt",
            "settings.appearance.accent.iris",
            "settings.appearance.accent.amber",
            "settings.appearance.accent.jade",
            "settings.appearance.accent.graphite",
        ]);
        let show_lang = filter.row_with(&[
            "settings.language.label",
            "settings.language.hint",
            "language.system",
            "language.zh_cn",
            "language.en",
        ]);
        if show_theme || show_accent || show_lang {
            design::sheet(ui).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.spacing_mut().item_spacing.y = 8.0;

                if show_theme || show_accent {
                    let preview_mode = ThemeMode::from_setting(&self.settings.theme);
                    let preview_accent = Accent::from_setting(&self.settings.accent);
                    ui.label(
                        RichText::new(i18n::t("settings.appearance.title"))
                            .size(16.0)
                            .strong()
                            .variation("wght", 625.0)
                            .color(palette.ink),
                    );
                    appearance_live_preview(ui, preview_mode, preview_accent);
                    ui.add_space(4.0);
                }

                if show_theme {
                    let mut mode = ThemeMode::from_setting(&self.settings.theme);
                    let options = [
                        (ThemeMode::System, i18n::t("settings.appearance.system")),
                        (ThemeMode::Light, i18n::t("settings.appearance.light")),
                        (ThemeMode::Dark, i18n::t("settings.appearance.dark")),
                    ];
                    labeled_row(
                        ui,
                        "appearance-theme",
                        "settings.appearance.label",
                        "settings.appearance.hint",
                        |ui, _label| {
                            choices(
                                ui,
                                "appearance-theme-group",
                                &mut mode,
                                &options,
                                true,
                                |ui, mode, label, selected| {
                                    design::theme_choice(ui, label, selected, *mode)
                                },
                            );
                            ui.allocate_response(egui::Vec2::ZERO, egui::Sense::hover())
                        },
                    );
                    if mode.setting() != self.settings.theme {
                        self.settings.theme = mode.setting().to_string();
                        self.mark_dirty();
                    }
                }

                if show_accent {
                    if show_theme {
                        ui.separator();
                    }
                    let mut accent = Accent::from_setting(&self.settings.accent);
                    let options = Accent::ALL
                        .into_iter()
                        .map(|value| (value, value.label()))
                        .collect::<Vec<_>>();
                    labeled_row(
                        ui,
                        "appearance-accent",
                        "settings.appearance.accent_label",
                        "settings.appearance.accent_hint",
                        |ui, _label| {
                            let dark = ui.visuals().dark_mode;
                            choices(
                                ui,
                                "appearance-accent-group",
                                &mut accent,
                                &options,
                                true,
                                |ui, accent, label, selected| {
                                    design::accent_choice(
                                        ui,
                                        label,
                                        selected,
                                        Palette::new(*accent, dark).accent,
                                    )
                                },
                            );
                            ui.allocate_response(egui::Vec2::ZERO, egui::Sense::hover())
                        },
                    );
                    if accent.setting() != self.settings.accent {
                        self.settings.accent = accent.setting().to_string();
                        self.mark_dirty();
                    }
                }

                if show_lang {
                    if show_theme || show_accent {
                        ui.separator();
                    }
                    let mut language = sanitize_language(&self.settings.language);
                    let options = [
                        ("system".to_string(), i18n::t("language.system")),
                        ("zh-CN".to_string(), i18n::t("language.zh_cn")),
                        ("en".to_string(), i18n::t("language.en")),
                    ];
                    labeled_row(
                        ui,
                        "general-language",
                        "settings.language.label",
                        "settings.language.hint",
                        |ui, _label| {
                            radio_group(ui, "general-language-group", &mut language, &options, true);
                            ui.allocate_response(egui::Vec2::ZERO, egui::Sense::hover())
                        },
                    );
                    if language != self.settings.language {
                        self.settings.language = sanitize_language(&language);
                        self.mark_dirty();
                    }
                }
            });
            ui.add_space(12.0);
        }

        let show_autostart = filter.row("settings.autostart.label", "settings.autostart.title");
        let show_update_startup = filter.row(
            "settings.update.startup_label",
            "settings.update.startup_hint",
        );
        let show_pin_restore =
            filter.row("settings.pin.restore_label", "settings.pin.restore_hint");
        let show_pin_double_click = filter.row(
            "settings.pin.double_click_label",
            "settings.pin.double_click_hint",
        );
        let show_pin_pixel_mode = filter.row(
            "settings.pin.pixel_mode_label",
            "settings.pin.pixel_mode_hint",
        );
        let show_pin_text_theme = filter.row(
            "settings.pin.text_theme_label",
            "settings.pin.text_theme_hint",
        );
        let show_pin_text_size = filter.row(
            "settings.pin.text_size_label",
            "settings.pin.text_size_hint",
        );
        let show_pin_extra = show_pin_double_click
            || show_pin_pixel_mode
            || show_pin_text_theme
            || show_pin_text_size;
        let show_tray_left_click = filter.row_with(&[
            "settings.tray_left_click.label",
            "settings.tray_left_click.hint",
            "settings.tray_left_click.menu",
            "settings.tray_left_click.region",
            "settings.tray_left_click.hub",
        ]);
        if show_autostart || show_update_startup || show_pin_restore || show_tray_left_click {
            design::sheet(ui).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.spacing_mut().item_spacing.y = 8.0;
                ui.label(
                    RichText::new(i18n::t("settings.autostart.title"))
                        .size(16.0)
                        .strong()
                        .variation("wght", 625.0)
                        .color(palette.ink),
                );
                let mut drew = false;

                if show_autostart {
                    drew = true;
                    let mut value = self.autostart.enabled;
                    let help = self.autostart.message.clone().unwrap_or_else(|| {
                        i18n::t(if value {
                            "autostart.help_enabled"
                        } else {
                            "autostart.help_disabled"
                        })
                    });
                    let response = labeled_row(
                        ui,
                        "general-autostart",
                        "settings.autostart.label",
                        "",
                        |ui, label| {
                            let name = i18n::t("settings.autostart.label");
                            ui.add(design::toggle_labeled(&mut value, &name))
                                .labelled_by(label)
                        },
                    );
                    ui.label(RichText::new(help).size(12.5).color(palette.muted));
                    if response.changed() {
                        self.autostart.enabled = value;
                        self.commands.push(SettingsCommand::Autostart(value));
                        self.dirty = true;
                    }
                }

                if show_update_startup {
                    if drew {
                        ui.separator();
                    }
                    drew = true;
                    let mut update = self.settings.update;
                    let mut value = update.check_on_startup;
                    let response = labeled_row(
                        ui,
                        "general-update-startup",
                        "settings.update.startup_label",
                        "settings.update.startup_hint",
                        |ui, label| {
                            let name = i18n::t("settings.update.startup_label");
                            ui.add(design::toggle_labeled(&mut value, &name))
                                .labelled_by(label)
                        },
                    );
                    if response.changed() {
                        update.check_on_startup = value;
                        self.settings.update = update;
                        self.mark_dirty();
                    }
                }

                if show_pin_restore {
                    if drew {
                        ui.separator();
                    }
                    drew = true;
                    let mut pin: PinSettings = self.settings.pin;
                    let mut value = pin.restore;
                    let response = labeled_row(
                        ui,
                        "general-pin-restore",
                        "settings.pin.restore_label",
                        "settings.pin.restore_hint",
                        |ui, label| {
                            let name = i18n::t("settings.pin.restore_label");
                            ui.add(design::toggle_labeled(&mut value, &name))
                                .labelled_by(label)
                        },
                    );
                    if response.changed() {
                        pin.restore = value;
                        self.settings.pin = pin;
                        self.mark_dirty();
                    }
                }

                if show_tray_left_click {
                    if drew {
                        ui.separator();
                    }
                    let mut action = self.settings.tray_left_click;
                    let options = [
                        (
                            TrayLeftClickAction::Menu,
                            i18n::t("settings.tray_left_click.menu"),
                        ),
                        (
                            TrayLeftClickAction::Region,
                            i18n::t("settings.tray_left_click.region"),
                        ),
                        (
                            TrayLeftClickAction::Hub,
                            i18n::t("settings.tray_left_click.hub"),
                        ),
                    ];
                    let enabled = self.tray_available && !cfg!(target_os = "linux");
                    labeled_row(
                        ui,
                        "general-tray-left-click",
                        "settings.tray_left_click.label",
                        "settings.tray_left_click.hint",
                        |ui, _label| {
                            radio_group(
                                ui,
                                "general-tray-left-click-group",
                                &mut action,
                                &options,
                                enabled,
                            );
                            ui.allocate_response(egui::Vec2::ZERO, egui::Sense::hover())
                        },
                    );
                    if cfg!(target_os = "linux") {
                        ui.label(
                            RichText::new(i18n::t("settings.tray_left_click.linux_note"))
                                .size(12.5)
                                .color(palette.muted),
                        );
                    }
                    if action != self.settings.tray_left_click {
                        self.settings.tray_left_click = action;
                        self.mark_dirty();
                    }
                }
            });
            ui.add_space(12.0);
        }

        if show_pin_extra {
            design::sheet(ui).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.spacing_mut().item_spacing.y = 8.0;
                ui.label(
                    RichText::new(i18n::t("hub.quick.pin_clipboard"))
                        .size(16.0)
                        .strong()
                        .variation("wght", 625.0)
                        .color(palette.ink),
                );
                let mut drew = false;

                if show_pin_double_click {
                    drew = true;
                    let mut action = self.settings.pin.double_click_action;
                    let options = [
                        (
                            PinDoubleClickAction::Close,
                            i18n::t("settings.pin.double_click.close"),
                        ),
                        (
                            PinDoubleClickAction::ToggleThumbnail,
                            i18n::t("settings.pin.double_click.thumbnail"),
                        ),
                        (
                            PinDoubleClickAction::Copy,
                            i18n::t("settings.pin.double_click.copy"),
                        ),
                        (
                            PinDoubleClickAction::Annotate,
                            i18n::t("settings.pin.double_click.annotate"),
                        ),
                    ];
                    labeled_row(
                        ui,
                        "general-pin-double-click",
                        "settings.pin.double_click_label",
                        "settings.pin.double_click_hint",
                        |ui, _label| {
                            radio_group(
                                ui,
                                "general-pin-double-click-group",
                                &mut action,
                                &options,
                                true,
                            );
                            ui.allocate_response(egui::Vec2::ZERO, egui::Sense::hover())
                        },
                    );
                    if action != self.settings.pin.double_click_action {
                        self.settings.pin.double_click_action = action;
                        self.mark_dirty();
                    }
                }

                if show_pin_pixel_mode {
                    if drew {
                        ui.separator();
                    }
                    drew = true;
                    let mut mode = self.settings.pin.pixel_mode;
                    let options = [
                        (PinPixelMode::Auto, i18n::t("settings.pin.pixel_mode.auto")),
                        (
                            PinPixelMode::Smooth,
                            i18n::t("settings.pin.pixel_mode.smooth"),
                        ),
                        (
                            PinPixelMode::Nearest,
                            i18n::t("settings.pin.pixel_mode.nearest"),
                        ),
                    ];
                    labeled_row(
                        ui,
                        "general-pin-pixel-mode",
                        "settings.pin.pixel_mode_label",
                        "settings.pin.pixel_mode_hint",
                        |ui, _label| {
                            radio_group(
                                ui,
                                "general-pin-pixel-mode-group",
                                &mut mode,
                                &options,
                                true,
                            );
                            ui.allocate_response(egui::Vec2::ZERO, egui::Sense::hover())
                        },
                    );
                    if mode != self.settings.pin.pixel_mode {
                        self.settings.pin.pixel_mode = mode;
                        self.mark_dirty();
                    }
                }

                if show_pin_text_theme {
                    if drew {
                        ui.separator();
                    }
                    drew = true;
                    let mut theme = self.settings.pin.text_theme;
                    let options = [
                        (PinTextTheme::Light, i18n::t("pin.text_theme.light")),
                        (PinTextTheme::Dark, i18n::t("pin.text_theme.dark")),
                    ];
                    labeled_row(
                        ui,
                        "general-pin-text-theme",
                        "settings.pin.text_theme_label",
                        "settings.pin.text_theme_hint",
                        |ui, _label| {
                            radio_group(
                                ui,
                                "general-pin-text-theme-group",
                                &mut theme,
                                &options,
                                true,
                            );
                            ui.allocate_response(egui::Vec2::ZERO, egui::Sense::hover())
                        },
                    );
                    if theme != self.settings.pin.text_theme {
                        self.settings.pin.text_theme = theme;
                        self.mark_dirty();
                    }
                }

                if show_pin_text_size {
                    if drew {
                        ui.separator();
                    }
                    let mut size = self.settings.pin.text_size;
                    let options = [
                        (PinTextSize::Compact, i18n::t("pin.text_size.compact")),
                        (PinTextSize::Normal, i18n::t("pin.text_size.normal")),
                        (PinTextSize::Large, i18n::t("pin.text_size.large")),
                    ];
                    labeled_row(
                        ui,
                        "general-pin-text-size",
                        "settings.pin.text_size_label",
                        "settings.pin.text_size_hint",
                        |ui, _label| {
                            radio_group(
                                ui,
                                "general-pin-text-size-group",
                                &mut size,
                                &options,
                                true,
                            );
                            ui.allocate_response(egui::Vec2::ZERO, egui::Sense::hover())
                        },
                    );
                    if size != self.settings.pin.text_size {
                        self.settings.pin.text_size = size;
                        self.mark_dirty();
                    }
                }
            });
            ui.add_space(12.0);
        }

        let show_config = filter.row_with(&[
            "settings.config.title",
            "settings.config.hint",
            "settings.config.export_button",
            "settings.config.import_button",
            "settings.config.reset_label",
            "settings.config.reset_hint",
        ]);
        if show_config {
            design::sheet(ui).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.spacing_mut().item_spacing.y = 8.0;
                ui.label(
                    RichText::new(i18n::t("settings.config.title"))
                        .size(16.0)
                        .strong()
                        .variation("wght", 625.0)
                        .color(palette.ink),
                );
                labeled_row(
                    ui,
                    "general-config-transfer",
                    "settings.config.transfer_label",
                    "settings.config.hint",
                    |ui, _label| {
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                            if ui.button(i18n::t("settings.config.export_button")).clicked() {
                                self.commands.push(SettingsCommand::ExportSettings);
                            }
                            if ui.button(i18n::t("settings.config.import_button")).clicked() {
                                self.commands.push(SettingsCommand::ImportSettings);
                            }
                        });
                        ui.allocate_response(egui::Vec2::ZERO, egui::Sense::hover())
                    },
                );
                ui.separator();
                labeled_row(
                    ui,
                    "general-config-reset",
                    "settings.config.reset_label",
                    "settings.config.reset_hint",
                    |ui, _label| {
                        if self.confirming_reset_defaults {
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                                if ui
                                    .add(
                                        Button::new(
                                            RichText::new(i18n::t("settings.config.reset_confirm"))
                                                .color(Palette::on_accent_for(
                                                    palette.danger,
                                                    palette.is_dark,
                                                ))
                                                .strong(),
                                        )
                                        .fill(palette.danger)
                                        .stroke(Stroke::NONE)
                                        .corner_radius(8),
                                    )
                                    .clicked()
                                {
                                    self.confirming_reset_defaults = false;
                                    self.commands.push(SettingsCommand::ResetDefaults);
                                    self.dirty = true;
                                }
                                if secondary_button(ui, palette, &i18n::t("settings.update.cancel"))
                                    .clicked()
                                {
                                    self.confirming_reset_defaults = false;
                                    self.dirty = true;
                                }
                            });
                        } else if ui
                            .add(
                                Button::new(
                                    RichText::new(i18n::t("settings.config.reset_button"))
                                        .color(palette.danger)
                                        .strong(),
                                )
                                .fill(palette.danger_soft)
                                .stroke(Stroke::new(1.0, palette.danger.gamma_multiply(0.4)))
                                .corner_radius(8),
                            )
                            .clicked()
                        {
                            self.confirming_reset_defaults = true;
                            self.dirty = true;
                        }
                        ui.allocate_response(egui::Vec2::ZERO, egui::Sense::hover())
                    },
                );
            });
            ui.add_space(12.0);
        }

        let show_help = filter.row("settings.help.label", "settings.help.hint");
        let show_logs = filter.row("settings.logs.label", "settings.logs.hint");
        if show_help || show_logs {
            design::sheet(ui).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.spacing_mut().item_spacing.y = 8.0;
                ui.label(
                    RichText::new(i18n::t("settings.help.title"))
                        .size(16.0)
                        .strong()
                        .variation("wght", 625.0)
                        .color(palette.ink),
                );

                if show_help {
                    labeled_row(
                        ui,
                        "general-help",
                        "settings.help.label",
                        "settings.help.hint",
                        |ui, _label| {
                            if ui.button(i18n::t("settings.help.button")).clicked() {
                                self.commands.push(SettingsCommand::Open(WindowKey::Guide));
                            }
                            ui.allocate_response(egui::Vec2::ZERO, egui::Sense::hover())
                        },
                    );
                }

                if show_logs {
                    if show_help {
                        ui.separator();
                    }
                    let _ = labeled_row(
                        ui,
                        "general-logs",
                        "settings.logs.label",
                        "settings.logs.hint",
                        |ui, _label| {
                            if ui.button(i18n::t("settings.logs.button")).clicked() {
                                if let Err(error) = super::logs::open_log_directory() {
                                    self.error = Some(format!(
                                        "{}: {error}",
                                        i18n::t("settings.logs.open_failed")
                                    ));
                                    self.dirty = true;
                                }
                            }
                            ui.allocate_response(egui::Vec2::ZERO, egui::Sense::hover())
                        },
                    );
                    let path = super::logs::log_display()
                        .unwrap_or_else(|| i18n::t("settings.logs.unavailable"));
                    Frame::new()
                        .fill(palette.panel)
                        .stroke(Stroke::new(1.0, palette.line))
                        .corner_radius(CornerRadius::same(8))
                        .inner_margin(egui::Margin::symmetric(10, 6))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.label(RichText::new(path).monospace().size(12.0).color(palette.muted));
                        });
                }
            });
        }
    }

    fn about_section(&mut self, ui: &mut Ui, filter: &Filter<'_>) {
        let palette = Palette::from_ui(ui);

        let show_version = filter.row(
            "settings.about.version_label",
            "settings.about.version_label",
        );
        if show_version {
            design::sheet(ui).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    design::brand(ui);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        design::status_badge(
                            ui,
                            &format!("v{}", crate::updates::current_version()),
                            BadgeTone::Accent,
                        );
                    });
                });
                ui.add_space(4.0);
                ui.label(RichText::new(i18n::t("settings.about.hint")).color(palette.muted));
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(i18n::t("settings.about.version_label"))
                            .strong()
                            .variation("wght", 600.0)
                            .color(palette.ink),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.label(
                            RichText::new(format!("v{}", crate::updates::current_version()))
                                .monospace()
                                .color(palette.muted),
                        );
                    });
                });
            });
            ui.add_space(12.0);
        }

        if filter.row("settings.update.check_label", "settings.update.check_hint") {
            if let Some(notice) = self.update.relaunch_notice.clone() {
                Frame::new()
                    .fill(palette.warning_soft)
                    .stroke(Stroke::new(1.0, palette.warning.gamma_multiply(0.45)))
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(egui::Margin::symmetric(14, 10))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.spacing_mut().item_spacing.y = 6.0;
                        ui.label(
                            RichText::new(notice)
                                .size(13.0)
                                .color(palette.warning),
                        );
                        ui.horizontal(|ui| {
                            if ui
                                .add(
                                    Button::new(
                                        RichText::new(i18n::t("settings.update.dismiss"))
                                            .size(12.5)
                                            .color(palette.ink),
                                    )
                                    .fill(palette.card)
                                    .stroke(Stroke::new(1.0, palette.line_strong))
                                    .corner_radius(7),
                                )
                                .clicked()
                            {
                                self.commands.push(SettingsCommand::DismissRelaunchNotice);
                            }
                        });
                    });
                ui.add_space(10.0);
            }

            self.update_card(ui, palette);
            ui.add_space(12.0);
        }

        if filter.row("settings.about.quit_label", "settings.about.quit_hint") {
            design::sheet(ui).show(ui, |ui| {
                ui.set_width(ui.available_width());
                let armed = self.quit_armed_at.is_some();
                let quit_text = if armed {
                    i18n::t("settings.about.quit_confirm")
                } else {
                    i18n::t("settings.about.quit_button")
                };
                let (fill, fg) = if armed {
                    (
                        palette.danger,
                        Palette::on_accent_for(palette.danger, palette.is_dark),
                    )
                } else {
                    (palette.danger_soft, palette.danger)
                };
                let mut clicked = false;
                let avail_w = ui.available_width();
                let button_reserve = 148.0;
                if avail_w >= 420.0 {
                    let left_w = (avail_w - button_reserve - 16.0).max(200.0);
                    ui.horizontal(|ui| {
                        ui.allocate_ui_with_layout(
                            vec2(left_w, 0.0),
                            Layout::top_down(Align::Min),
                            |ui| {
                                ui.set_width(left_w);
                                ui.set_min_height(36.0);
                                ui.spacing_mut().item_spacing.y = 2.0;
                                ui.label(
                                    RichText::new(i18n::t("settings.about.quit_label"))
                                        .size(15.0)
                                        .strong()
                                        .variation("wght", 625.0)
                                        .color(palette.ink),
                                );
                                ui.label(
                                    RichText::new(i18n::t("settings.about.quit_hint"))
                                        .color(palette.muted),
                                );
                            },
                        );
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui
                                .add(
                                    Button::new(RichText::new(&quit_text).color(fg).strong())
                                        .fill(fill)
                                        .stroke(Stroke::new(
                                            1.0,
                                            palette.danger.gamma_multiply(0.4),
                                        ))
                                        .corner_radius(8),
                                )
                                .clicked()
                            {
                                clicked = true;
                            }
                        });
                    });
                } else {
                    ui.spacing_mut().item_spacing.y = 4.0;
                    ui.label(
                        RichText::new(i18n::t("settings.about.quit_label"))
                            .size(15.0)
                            .strong()
                            .variation("wght", 625.0)
                            .color(palette.ink),
                    );
                    ui.label(
                        RichText::new(i18n::t("settings.about.quit_hint")).color(palette.muted),
                    );
                    ui.add_space(4.0);
                    if ui
                        .add(
                            Button::new(RichText::new(&quit_text).color(fg).strong())
                                .fill(fill)
                                .stroke(Stroke::new(1.0, palette.danger.gamma_multiply(0.4)))
                                .corner_radius(8),
                        )
                        .clicked()
                    {
                        clicked = true;
                    }
                }
                if clicked {
                    if armed {
                        self.quit_armed_at = None;
                        self.commands.push(SettingsCommand::Quit);
                    } else {
                        self.quit_armed_at = Some(std::time::Instant::now());
                        self.dirty = true;
                    }
                }
            });
        }
    }

    fn update_card(&mut self, ui: &mut Ui, palette: Palette) {
        use crate::updates::{format_bytes, FailureKind, UpdatePhase};

        let phase = self.update.phase.clone();
        design::sheet(ui).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 8.0;

            ui.label(
                RichText::new(i18n::t("settings.update.check_label"))
                    .size(15.0)
                    .strong()
                    .variation("wght", 625.0)
                    .color(palette.ink),
            );
            ui.label(RichText::new(i18n::t("settings.update.check_hint")).color(palette.muted));

            match phase {
                UpdatePhase::Idle => {
                    ui.horizontal_wrapped(|ui| {
                        if ui
                            .add(design::primary(ui, i18n::t("settings.update.button")))
                            .clicked()
                        {
                            self.commands.push(SettingsCommand::CheckUpdates);
                        }
                    });
                }
                UpdatePhase::Checking => {
                    ui.horizontal_wrapped(|ui| {
                        ui.add_enabled(
                            false,
                            design::primary(ui, i18n::t("settings.update.button")),
                        );
                        ui.add(egui::Spinner::new().size(15.0));
                        ui.label(
                            RichText::new(i18n::t("settings.update.checking"))
                                .color(palette.muted),
                        );
                    });
                }
                UpdatePhase::UpToDate { current } => {
                    ui.horizontal_wrapped(|ui| {
                        if ui
                            .add(design::primary(ui, i18n::t("settings.update.button")))
                            .clicked()
                        {
                            self.commands.push(SettingsCommand::CheckUpdates);
                        }
                        design::status_badge(
                            ui,
                            &i18n::tp("updates.uptodate", &[("version", &current)]),
                            BadgeTone::Success,
                        );
                    });
                }
                UpdatePhase::Available(release) => {
                    render_release_summary(ui, palette, &release, true);

                    if !release.can_install_in_app() {
                        ui.label(
                            RichText::new(i18n::t("settings.update.manual_install_hint"))
                                .size(13.0)
                                .color(palette.muted),
                        );
                        ui.horizontal_wrapped(|ui| {
                            if ui
                                .add(design::primary(
                                    ui,
                                    i18n::t("settings.update.open_release"),
                                ))
                                .clicked()
                            {
                                self.commands.push(SettingsCommand::OpenReleasePage {
                                    url: release.url.clone(),
                                });
                            }
                            if secondary_button(ui, palette, &i18n::t("settings.update.button"))
                                .clicked()
                            {
                                self.commands.push(SettingsCommand::CheckUpdates);
                            }
                        });
                    } else if self.confirming_update_install {
                        Frame::new()
                            .fill(palette.accent_soft)
                            .stroke(Stroke::new(1.0, palette.accent.gamma_multiply(0.45)))
                            .corner_radius(CornerRadius::same(9))
                            .inner_margin(egui::Margin::symmetric(12, 10))
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.spacing_mut().item_spacing.y = 8.0;
                                ui.label(
                                    RichText::new(crate::updates::confirm_prompt(
                                        release.install_form,
                                        &release.latest,
                                    ))
                                    .size(13.0)
                                    .color(palette.ink),
                                );
                                ui.horizontal_wrapped(|ui| {
                                    if ui
                                        .add(design::primary(
                                            ui,
                                            i18n::t("settings.update.confirm_button"),
                                        ))
                                        .clicked()
                                    {
                                        self.confirming_update_install = false;
                                        self.dirty = true;
                                        self.commands.push(SettingsCommand::InstallUpdate {
                                            version: release.latest.clone(),
                                        });
                                    }
                                    if secondary_button(
                                        ui,
                                        palette,
                                        &i18n::t("settings.update.cancel"),
                                    )
                                    .clicked()
                                    {
                                        self.confirming_update_install = false;
                                        self.dirty = true;
                                    }
                                });
                            });
                    } else {
                        ui.horizontal_wrapped(|ui| {
                            if ui
                                .add(design::primary(
                                    ui,
                                    i18n::t("settings.update.open_button"),
                                ))
                                .clicked()
                            {
                                self.confirming_update_install = true;
                                self.dirty = true;
                            }
                            if secondary_button(
                                ui,
                                palette,
                                &i18n::t("settings.update.open_release"),
                            )
                            .clicked()
                            {
                                self.commands.push(SettingsCommand::OpenReleasePage {
                                    url: release.url.clone(),
                                });
                            }
                            if secondary_button(ui, palette, &i18n::t("settings.update.button"))
                                .clicked()
                            {
                                self.commands.push(SettingsCommand::CheckUpdates);
                            }
                        });
                    }
                }
                UpdatePhase::Downloading {
                    release,
                    downloaded,
                    total,
                } => {
                    render_release_summary(ui, palette, &release, false);
                    match total.filter(|size| *size > 0) {
                        Some(total_bytes) => {
                            let fraction =
                                (downloaded as f64 / total_bytes as f64).clamp(0.0, 1.0) as f32;
                            let percent = ((downloaded.saturating_mul(100)) / total_bytes).min(100);
                            ui.label(
                                RichText::new(i18n::tp(
                                    "settings.update.downloading",
                                    &[
                                        ("downloaded", &format_bytes(downloaded)),
                                        ("total", &format_bytes(total_bytes)),
                                        ("percent", &percent.to_string()),
                                    ],
                                ))
                                .size(13.0)
                                .color(palette.ink),
                            );
                            ui.add(
                                egui::ProgressBar::new(fraction)
                                    .desired_height(8.0)
                                    .fill(palette.accent)
                                    .corner_radius(CornerRadius::same(4)),
                            );
                        }
                        None => {
                            ui.horizontal(|ui| {
                                ui.add(egui::Spinner::new().size(15.0));
                                ui.label(
                                    RichText::new(i18n::tp(
                                        "settings.update.downloading_unknown",
                                        &[("downloaded", &format_bytes(downloaded))],
                                    ))
                                    .size(13.0)
                                    .color(palette.ink),
                                );
                            });
                        }
                    }
                    ui.horizontal_wrapped(|ui| {
                        if ui
                            .add(
                                Button::new(
                                    RichText::new(i18n::t("settings.update.cancel"))
                                        .color(palette.danger)
                                        .strong(),
                                )
                                .fill(palette.danger_soft)
                                .stroke(Stroke::new(1.0, palette.danger.gamma_multiply(0.4)))
                                .corner_radius(8),
                            )
                            .clicked()
                        {
                            self.commands.push(SettingsCommand::CancelUpdate);
                        }
                    });
                }
                UpdatePhase::Verifying { release } => {
                    render_release_summary(ui, palette, &release, false);
                    ui.add(
                        egui::ProgressBar::new(1.0)
                            .desired_height(8.0)
                            .fill(palette.accent)
                            .corner_radius(CornerRadius::same(4)),
                    );
                    ui.horizontal(|ui| {
                        ui.add(egui::Spinner::new().size(15.0));
                        ui.label(
                            RichText::new(i18n::t("settings.update.verifying"))
                                .size(13.0)
                                .color(palette.ink),
                        );
                    });
                }
                UpdatePhase::Installing { release } => {
                    render_release_summary(ui, palette, &release, false);
                    ui.horizontal(|ui| {
                        ui.add(egui::Spinner::new().size(15.0));
                        ui.label(
                            RichText::new(i18n::t("settings.update.installing"))
                                .size(13.0)
                                .color(palette.ink),
                        );
                    });
                }
                UpdatePhase::Failed {
                    kind,
                    message,
                    release,
                } => {
                    if let Some(release) = release.as_ref() {
                        render_release_summary(ui, palette, release, false);
                    }
                    error_label(ui, &message);
                    let fallback_url = release
                        .as_ref()
                        .map(|item| item.url.clone())
                        .unwrap_or_else(|| crate::updater::RELEASES_PAGE.to_owned());
                    ui.horizontal_wrapped(|ui| {
                        if ui
                            .add(design::primary(ui, i18n::t("settings.update.retry")))
                            .clicked()
                        {
                            match (kind, release.as_ref()) {
                                (
                                    FailureKind::Busy
                                    | FailureKind::Download
                                    | FailureKind::Verify
                                    | FailureKind::Install,
                                    Some(info),
                                ) if info.can_install_in_app() => {
                                    self.commands.push(SettingsCommand::InstallUpdate {
                                        version: info.latest.clone(),
                                    });
                                }
                                (FailureKind::OpenPage, _) => {
                                    self.commands.push(SettingsCommand::OpenReleasePage {
                                        url: fallback_url.clone(),
                                    });
                                }
                                _ => {
                                    self.commands.push(SettingsCommand::CheckUpdates);
                                }
                            }
                        }
                        if secondary_button(
                            ui,
                            palette,
                            &i18n::t("settings.update.open_release"),
                        )
                        .clicked()
                        {
                            self.commands.push(SettingsCommand::OpenReleasePage {
                                url: fallback_url,
                            });
                        }
                    });
                }
            }
        });
    }
}

fn secondary_button(ui: &mut Ui, palette: Palette, label: &str) -> egui::Response {
    ui.add(
        Button::new(RichText::new(label).color(palette.ink))
            .fill(palette.panel)
            .stroke(Stroke::new(1.0, palette.line_strong))
            .corner_radius(8),
    )
}

fn render_release_summary(
    ui: &mut Ui,
    palette: Palette,
    release: &crate::updates::ReleaseInfo,
    show_notes: bool,
) {
    Frame::new()
        .fill(palette.panel)
        .stroke(Stroke::new(1.0, palette.line))
        .corner_radius(CornerRadius::same(9))
        .inner_margin(egui::Margin::symmetric(12, 10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 4.0;
            ui.horizontal_wrapped(|ui| {
                design::status_badge(
                    ui,
                    &i18n::tp("updates.available", &[("version", &release.latest)]),
                    BadgeTone::Accent,
                );
                ui.label(
                    RichText::new(format!("v{}", release.current))
                        .monospace()
                        .size(12.5)
                        .color(palette.muted),
                );
                ui.label(RichText::new("→").size(12.5).color(palette.muted));
                ui.label(
                    RichText::new(format!("v{}", release.latest))
                        .monospace()
                        .strong()
                        .size(12.5)
                        .color(palette.accent),
                );
                if let Some(date) = release.pub_date.as_deref() {
                    let formatted = crate::updates::format_pub_date(date);
                    if !formatted.is_empty() {
                        ui.label(
                            RichText::new(i18n::tp(
                                "settings.update.release_date",
                                &[("date", &formatted)],
                            ))
                            .size(12.0)
                            .color(palette.muted),
                        );
                    }
                }
            });
            if show_notes {
                if let Some(notes) = release.notes.as_deref() {
                    let summary = truncate_release_notes(notes, 320, 6);
                    if !summary.is_empty() {
                        ui.add_space(2.0);
                        ui.label(
                            RichText::new(i18n::t("settings.update.notes_title"))
                                .size(12.5)
                                .strong()
                                .color(palette.ink),
                        );
                        ui.label(
                            RichText::new(summary)
                                .size(12.5)
                                .color(palette.muted)
                                .line_height(Some(17.5)),
                        );
                    }
                }
            }
        });
}

fn truncate_release_notes(notes: &str, max_chars: usize, max_lines: usize) -> String {
    let mut lines = Vec::new();
    let mut char_count = 0usize;
    let mut truncated = false;
    for raw_line in notes.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        if lines.len() >= max_lines {
            truncated = true;
            break;
        }
        let remaining = max_chars.saturating_sub(char_count);
        if remaining == 0 {
            truncated = true;
            break;
        }
        let line_len = line.chars().count();
        if line_len > remaining {
            let clipped: String = line.chars().take(remaining).collect();
            lines.push(clipped);
            truncated = true;
            break;
        }
        char_count += line_len;
        lines.push(line.to_owned());
    }
    let mut out = lines.join("\n");
    if truncated && !out.is_empty() {
        out.push('…');
    }
    out
}

/// 实时明暗主题 + 5 强调色预览卡，随用户切换即时反馈表面层级与强调色对比度。
fn appearance_live_preview(ui: &mut Ui, mode: ThemeMode, accent: Accent) {
    let sample = Palette::new(accent, mode.is_dark(ui.visuals().dark_mode));
    let width = ui.available_width().max(220.0);
    let (rect, response) = ui.allocate_exact_size(vec2(width, 76.0), Sense::hover());
    let accessible = format!("{} · {}", mode.label(), accent.label());
    response.widget_info(|| {
        egui::WidgetInfo::labeled(
            egui::accesskit::Role::Image,
            ui.is_enabled(),
            accessible.clone(),
        )
    });

    let painter = ui.painter();
    painter.rect(
        rect,
        CornerRadius::same(11),
        sample.bg,
        Stroke::new(1.0, sample.line_strong),
        StrokeKind::Inside,
    );

    // 左侧模拟导航条
    let side_w = (rect.width() * 0.25).clamp(64.0, 128.0);
    let side_rect = Rect::from_min_max(
        rect.min + vec2(1.0, 1.0),
        egui::pos2(rect.left() + side_w, rect.bottom() - 1.0),
    );
    painter.rect_filled(
        side_rect,
        CornerRadius {
            nw: 10,
            sw: 10,
            ne: 0,
            se: 0,
        },
        sample.panel,
    );
    // 语义状态点
    for (idx, dot_color) in [sample.danger, sample.warning, sample.success]
        .into_iter()
        .enumerate()
    {
        painter.circle_filled(
            side_rect.left_top() + vec2(12.0 + idx as f32 * 9.0, 12.0),
            2.6,
            dot_color,
        );
    }
    // 激活导航高亮条
    let nav_active = Rect::from_min_size(
        side_rect.left_top() + vec2(8.0, 24.0),
        vec2((side_w - 16.0).max(20.0), 16.0),
    );
    painter.rect_filled(nav_active, CornerRadius::same(5), sample.accent_soft);
    painter.rect_filled(
        Rect::from_min_size(nav_active.left_top() + vec2(6.0, 5.5), vec2(26.0, 5.0)),
        CornerRadius::same(2),
        sample.accent,
    );
    let nav_idle = Rect::from_min_size(
        side_rect.left_top() + vec2(14.0, 48.0),
        vec2((side_w - 30.0).max(16.0), 4.5),
    );
    painter.rect_filled(nav_idle, CornerRadius::same(2), sample.line_strong);

    // 右侧模拟卡片与主操作胶囊按钮
    let card_rect = Rect::from_min_max(
        egui::pos2(side_rect.right() + 12.0, rect.top() + 11.0),
        egui::pos2(rect.right() - 12.0, rect.bottom() - 11.0),
    );
    painter.rect(
        card_rect,
        CornerRadius::same(9),
        sample.card,
        Stroke::new(1.0, sample.line),
        StrokeKind::Inside,
    );
    let title_bar = Rect::from_min_size(
        card_rect.left_top() + vec2(12.0, 12.0),
        vec2((card_rect.width() * 0.36).clamp(36.0, 110.0), 7.0),
    );
    painter.rect_filled(title_bar, CornerRadius::same(3), sample.ink);
    let sub_bar = Rect::from_min_size(
        card_rect.left_top() + vec2(12.0, 26.0),
        vec2((card_rect.width() * 0.52).clamp(48.0, 160.0), 5.0),
    );
    painter.rect_filled(sub_bar, CornerRadius::same(2), sample.muted);
    let badge_pill = Rect::from_min_size(
        card_rect.left_top() + vec2(12.0, 37.0),
        vec2(44.0, 10.0),
    );
    painter.rect_filled(badge_pill, CornerRadius::same(5), sample.success_soft);
    painter.rect_filled(
        Rect::from_min_size(badge_pill.left_top() + vec2(6.0, 3.0), vec2(26.0, 4.0)),
        CornerRadius::same(2),
        sample.success,
    );

    // 强调色主按钮（带高对比度 on_accent 文案条）
    let btn_rect = Rect::from_min_size(
        egui::pos2(card_rect.right() - 78.0, card_rect.center().y - 12.0),
        vec2(66.0, 24.0),
    );
    if btn_rect.left() > title_bar.right() + 8.0 {
        painter.rect_filled(btn_rect, CornerRadius::same(7), sample.accent);
        painter.rect_filled(
            Rect::from_center_size(btn_rect.center(), vec2(32.0, 5.0)),
            CornerRadius::same(2),
            sample.on_accent,
        );
    }
}

fn format_save_dir_display(export: &crate::settings::ExportSettings) -> (String, String, bool) {
    if let Some(dir) = export.configured_save_dir() {
        let missing = !std::path::Path::new(dir).is_dir();
        return (dir.to_owned(), dir.to_owned(), missing);
    }
    if let Some(last) = export
        .last_dir
        .as_deref()
        .map(str::trim)
        .filter(|d| !d.is_empty())
    {
        let missing = !std::path::Path::new(last).is_dir();
        return (
            i18n::tp("settings.export.dir_last_prefix", &[("path", last)]),
            last.to_owned(),
            missing,
        );
    }
    let fallback = crate::export::default_save_dir_preview()
        .display()
        .to_string();
    (
        i18n::tp("settings.export.dir_default_prefix", &[("path", &fallback)]),
        fallback,
        false,
    )
}

fn render_save_dir_banner(
    ui: &mut Ui,
    palette: &Palette,
    display_dir: &str,
    hover_dir: &str,
    missing: bool,
) {
    Frame::new()
        .fill(palette.panel)
        .stroke(Stroke::new(
            1.0,
            if missing {
                palette.danger.gamma_multiply(0.55)
            } else {
                palette.line
            },
        ))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(egui::Margin::symmetric(10, 6))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                if missing {
                    design::status_badge(
                        ui,
                        &i18n::t("settings.export.dir_missing"),
                        BadgeTone::Warning,
                    );
                }
                let resp = ui.add(
                    egui::Label::new(
                        RichText::new(display_dir)
                            .monospace()
                            .size(12.0)
                            .color(palette.muted),
                    )
                    .truncate(),
                );
                resp.on_hover_text(hover_dir);
            });
        });
}

fn region_tool_get(tools: &RegionTools, field: &str) -> bool {
    match field {
        "arrow" => tools.arrow,
        "rect" => tools.rect,
        "ellipse" => tools.ellipse,
        "highlighter" => tools.highlighter,
        "mosaic" => tools.mosaic,
        "text" => tools.text,
        "number" => tools.number,
        "spotlight" => tools.spotlight,
        "magnifier" => tools.magnifier,
        "bubble" => tools.bubble,
        "sticker" => tools.sticker,
        "erase" => tools.erase,
        "ocr" => tools.ocr,
        "qr" => tools.qr,
        "quick_save" => tools.quick_save,
        _ => false,
    }
}

fn region_tool_set(tools: &mut RegionTools, field: &str, value: bool) {
    match field {
        "arrow" => tools.arrow = value,
        "rect" => tools.rect = value,
        "ellipse" => tools.ellipse = value,
        "highlighter" => tools.highlighter = value,
        "mosaic" => tools.mosaic = value,
        "text" => tools.text = value,
        "number" => tools.number = value,
        "spotlight" => tools.spotlight = value,
        "magnifier" => tools.magnifier = value,
        "bubble" => tools.bubble = value,
        "sticker" => tools.sticker = value,
        "erase" => tools.erase = value,
        "ocr" => tools.ocr = value,
        "qr" => tools.qr = value,
        "quick_save" => tools.quick_save = value,
        _ => {}
    }
}

fn region_tools_at_defaults(tools: &RegionTools) -> bool {
    let defaults = RegionTools::default();
    REGION_TOOL_FIELDS
        .iter()
        .all(|(field, _, _)| region_tool_get(tools, field) == region_tool_get(&defaults, field))
}

/// 与 legacy `settings/index.ts` 相同的顺序：非法字符、保留名、首尾空白、超长。
fn template_notice(template: &str) -> Option<String> {
    if template.chars().count() >= TEMPLATE_MAX {
        return Some(i18n::tp(
            "settings.export.template_limit",
            &[("max", &TEMPLATE_MAX.to_string())],
        ));
    }
    if template
        .chars()
        .any(|ch| matches!(ch, '\\' | '/' | ':' | '*' | '?' | '<' | '>' | '|' | '"'))
    {
        return Some(i18n::t("settings.export.template_unsafe"));
    }
    if template.starts_with([' ', '.']) || template.ends_with([' ', '.']) {
        return Some(i18n::t("settings.export.template_trim"));
    }
    if reserved_filename_stem(template) {
        return Some(i18n::t("settings.export.template_reserved"));
    }
    None
}

fn reserved_filename_stem(template: &str) -> bool {
    const RESERVED: [&str; 22] = [
        "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
        "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
    ];
    let expanded = template
        .replace("{date}", "x")
        .replace("{time}", "x")
        .replace("{datetime}", "x")
        .replace("{mode}", "x");
    let cleaned: String = expanded
        .chars()
        .map(|ch| {
            if matches!(ch, '\\' | '/' | ':' | '*' | '?' | '<' | '>' | '|' | '"') {
                '_'
            } else {
                ch
            }
        })
        .collect();
    let cleaned = cleaned.trim_matches(|ch: char| ch == ' ' || ch == '.');
    let stem = cleaned.split('.').next().unwrap_or("");
    if stem.contains('{') {
        return false;
    }
    RESERVED.iter().any(|name| stem.eq_ignore_ascii_case(name))
}

fn insert_template_token(ctx: &egui::Context, id: Id, draft: &mut String, token: &str) {
    let range =
        egui::text_edit::TextEditState::load(ctx, id).and_then(|state| state.cursor.char_range());
    let chars: Vec<char> = draft.chars().collect();
    let (start, end) = match range {
        Some(range) => (
            range.primary.index.0.min(chars.len()),
            range.secondary.index.0.min(chars.len()),
        ),
        None => (chars.len(), chars.len()),
    };
    let (start, end) = if start <= end {
        (start, end)
    } else {
        (end, start)
    };
    let mut next: String = chars[..start].iter().collect();
    next.push_str(token);
    next.extend(chars[end..].iter());
    if next.chars().count() > TEMPLATE_MAX {
        next = next.chars().take(TEMPLATE_MAX).collect();
    }
    let caret = (start + token.chars().count()).min(next.chars().count());
    *draft = next;
    if let Some(mut state) = egui::text_edit::TextEditState::load(ctx, id) {
        state
            .cursor
            .set_char_range(Some(egui::text::CCursorRange::one(
                egui::text::CCursor::new(caret),
            )));
        state.store(ctx, id);
    }
}

// 模板占位符插入后把光标停在插入内容之后，保持连续输入的位置。

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::theme::{Accent, Theme, ThemeMode};
    use egui_kittest::Harness;

    #[test]
    fn labeled_row_expands_naturally_for_multiline_hints_without_clipping() {
        let first_row_top = std::cell::Cell::new(0.0f32);
        let first_row_bottom = std::cell::Cell::new(0.0f32);
        let second_row_top = std::cell::Cell::new(0.0f32);
        let checked = std::cell::Cell::new(false);
        let fonts_installed = std::cell::Cell::new(false);
        let mut harness = Harness::builder()
            .with_size(vec2(320.0, 320.0))
            .build_ui(|ui| {
                if !fonts_installed.get() {
                    crate::ui::fonts::install(ui.ctx());
                    fonts_installed.set(true);
                }
                Theme::with(ThemeMode::Light, Accent::Cobalt).apply(ui.ctx(), false);
                let mut value = checked.get();
                let r1 = ui.scope(|ui| {
                    labeled_row(
                        ui,
                        "capture-long",
                        "settings.capture.long_capture_label",
                        "settings.capture.long_capture_hint",
                        |ui, label| {
                            ui.add(design::toggle_labeled(&mut value, "Long capture"))
                                .labelled_by(label)
                        },
                    );
                });
                first_row_top.set(r1.response.rect.top());
                first_row_bottom.set(r1.response.rect.bottom());
                ui.separator();
                let r2 = ui.scope(|ui| {
                    labeled_row(
                        ui,
                        "capture-window-shadow",
                        "settings.capture.window_shadow_label",
                        "settings.capture.window_shadow_hint",
                        |ui, label| {
                            ui.add(design::toggle_labeled(&mut value, "Window shadow"))
                                .labelled_by(label)
                        },
                    );
                });
                second_row_top.set(r2.response.rect.top());
                checked.set(value);
            });
        harness.run();
        assert!(
            first_row_bottom.get() - first_row_top.get() > 40.0,
            "narrow wrapped row must grow beyond old 40px cap (got {})",
            first_row_bottom.get() - first_row_top.get()
        );
        assert!(
            second_row_top.get() >= first_row_bottom.get(),
            "second row ({}) must not overlap first row ({})",
            second_row_top.get(),
            first_row_bottom.get()
        );
    }

    #[test]
    fn settings_beautify_slider_updates_memory_during_drag_and_persists_once_on_release() {
        use crate::autostart::AutostartState;
        use crate::settings::StoredSettings;
        use crate::ui::settings::{settings_ui, Section, SettingsCommand, SettingsOutcome, SettingsView};
        use egui_kittest::kittest::Queryable;

        let mut stored = StoredSettings::default();
        stored.export.apply_beautify = true;
        stored.export.beautify.padding = 32;
        let mut view = SettingsView::new(
            stored,
            AutostartState {
                enabled: false,
                message: None,
                rejection: None,
            },
        );
        view.section = Section::Export;

        let mut harness = Harness::builder()
            .with_size(vec2(960.0, 1100.0))
            .with_context_setup(|ctx| {
                crate::ui::fonts::install(ctx);
                Theme::with(ThemeMode::Light, Accent::Cobalt).apply(ctx, false);
            })
            .build_ui_state(
                |ui, state: &mut (SettingsView, Vec<SettingsCommand>)| {
                    if let SettingsOutcome::Commands(cmds) = settings_ui(ui, &mut state.0) {
                        state.1.extend(cmds);
                    }
                },
                (view, Vec::new()),
            );
        harness.run_steps(2);
        harness.state_mut().1.clear();

        let slider_rect = harness
            .get_by_role_and_label(
                egui::accesskit::Role::Slider,
                &i18n::t("settings.export.padding_label"),
            )
            .rect();
        let p0 = egui::pos2(slider_rect.left() + 8.0, slider_rect.center().y);
        let p1 = egui::pos2(slider_rect.center().x, slider_rect.center().y);
        let p2 = egui::pos2(slider_rect.right() - 10.0, slider_rect.center().y);

        // 按下并拖动滑块：期间内存态实时更新，但不发任何 Save 写盘命令。
        harness.input_mut().events.push(egui::Event::PointerMoved(p0));
        harness.input_mut().events.push(egui::Event::PointerButton {
            pos: p0,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: egui::Modifiers::NONE,
        });
        harness.step();
        harness.input_mut().events.push(egui::Event::PointerMoved(p1));
        harness.step();
        harness.input_mut().events.push(egui::Event::PointerMoved(p2));
        harness.step();

        let during_drag_saves = harness
            .state()
            .1
            .iter()
            .filter(|cmd| matches!(cmd, SettingsCommand::Save(_)))
            .count();
        assert_eq!(
            during_drag_saves, 0,
            "dragging settings beautify slider must emit 0 Save commands during drag"
        );
        let dragged_padding = harness.state().0.settings.export.beautify.padding;
        assert_ne!(
            dragged_padding, 32,
            "dragging slider should update in-memory preview state immediately"
        );

        // 松手（drag_stopped）后应精确下发 1 次 Save 命令持久化最终值。
        harness.input_mut().events.push(egui::Event::PointerButton {
            pos: p2,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: egui::Modifiers::NONE,
        });
        harness.step();
        let after_release_saves: Vec<_> = harness
            .state()
            .1
            .iter()
            .filter_map(|cmd| match cmd {
                SettingsCommand::Save(s) => Some(s.export.beautify.padding),
                _ => None,
            })
            .collect();
        assert_eq!(
            after_release_saves,
            vec![dragged_padding],
            "releasing slider must commit exactly 1 Save with final value"
        );
    }

    #[test]
    fn settings_beautify_solid_and_gradient_hex_inputs_allow_incremental_editing() {
        use crate::autostart::AutostartState;
        use crate::beautify::BeautifyBackgroundMode;
        use crate::settings::StoredSettings;
        use crate::ui::settings::{settings_ui, Section, SettingsCommand, SettingsOutcome, SettingsView};
        use egui_kittest::kittest::Queryable;

        // 1. 自定义单色：在已有自定义颜色上按退格产生不完整 Hex 时不得重置为默认色，补全合法字符后才保存。
        let mut stored = StoredSettings::default();
        stored.export.apply_beautify = true;
        stored.export.beautify.background_mode = BeautifyBackgroundMode::Solid {
            color: "#112233".into(),
        };
        let mut view = SettingsView::new(
            stored,
            AutostartState {
                enabled: false,
                message: None,
                rejection: None,
            },
        );
        view.section = Section::Export;

        let mut harness = Harness::builder()
            .with_size(vec2(960.0, 1100.0))
            .with_context_setup(|ctx| {
                crate::ui::fonts::install(ctx);
                Theme::with(ThemeMode::Light, Accent::Cobalt).apply(ctx, false);
            })
            .build_ui_state(
                |ui, state: &mut (SettingsView, Vec<SettingsCommand>)| {
                    if let SettingsOutcome::Commands(cmds) = settings_ui(ui, &mut state.0) {
                        state.1.extend(cmds);
                    }
                },
                (view, Vec::new()),
            );
        harness.run_steps(2);
        harness.state_mut().1.clear();

        let solid_label = i18n::t("preview.beautify.solid_color");
        let solid_input =
            harness.get_by_role_and_label(egui::accesskit::Role::TextInput, &solid_label);
        solid_input.focus();
        harness.run_steps(1);
        harness.key_press(egui::Key::End);
        harness.key_press(egui::Key::Backspace);
        harness.run_steps(2);

        // 退格后草稿应保留 "#11223"，且已存储色值不被 sanitized() 覆写为默认色、也不触发误落盘。
        assert_eq!(harness.state().0.beautify_solid_draft, "#11223");
        assert_eq!(
            harness.state().0.settings.export.beautify.background_mode,
            BeautifyBackgroundMode::Solid {
                color: "#112233".into()
            }
        );
        assert!(
            harness.state().1.is_empty(),
            "incomplete hex must not emit Save: {:?}",
            harness.state().1
        );

        // 键入合法末尾字符 'a' -> "#11223a"，立即更新并触发 Save。
        harness
            .get_by_role_and_label(
                egui::accesskit::Role::TextInput,
                &i18n::t("preview.beautify.solid_color"),
            )
            .type_text("a");
        harness.run_steps(2);
        assert_eq!(
            harness.state().0.settings.export.beautify.background_mode,
            BeautifyBackgroundMode::Solid {
                color: "#11223a".into()
            }
        );
        assert!(
            harness.state().1.iter().any(|cmd| matches!(
                cmd,
                SettingsCommand::Save(s)
                    if s.export.beautify.background_mode
                        == BeautifyBackgroundMode::Solid { color: "#11223a".into() }
            )),
            "completing valid solid hex must emit Save"
        );

        // 2. 自定义双色渐变：起止色输入框同样允许退格与逐字编辑而不被重置。
        harness.state_mut().1.clear();
        let mut grad_settings = harness.state().0.settings.clone();
        grad_settings.export.beautify.background_mode = BeautifyBackgroundMode::Gradient {
            start: "#102030".into(),
            end: "#405060".into(),
            angle_deg: 135.0,
        };
        harness.state_mut().0.sync(&grad_settings);
        harness.run_steps(2);
        harness.state_mut().1.clear();

        let grad_start_label = i18n::t("preview.beautify.gradient_start");
        let start_input =
            harness.get_by_role_and_label(egui::accesskit::Role::TextInput, &grad_start_label);
        start_input.focus();
        harness.run_steps(1);
        harness.key_press(egui::Key::End);
        harness.key_press(egui::Key::Backspace);
        harness.run_steps(2);
        assert_eq!(harness.state().0.beautify_grad_start_draft, "#10203");
        assert!(harness.state().1.is_empty());

        harness
            .get_by_role_and_label(
                egui::accesskit::Role::TextInput,
                &i18n::t("preview.beautify.gradient_start"),
            )
            .type_text("f");
        harness.run_steps(2);
        assert_eq!(
            harness.state().0.settings.export.beautify.background_mode,
            BeautifyBackgroundMode::Gradient {
                start: "#10203f".into(),
                end: "#405060".into(),
                angle_deg: 135.0,
            }
        );
        assert!(harness.state().1.iter().any(|cmd| matches!(
            cmd,
            SettingsCommand::Save(s)
                if s.export.beautify.background_mode
                    == BeautifyBackgroundMode::Gradient {
                        start: "#10203f".into(),
                        end: "#405060".into(),
                        angle_deg: 135.0,
                    }
        )));
    }
}
