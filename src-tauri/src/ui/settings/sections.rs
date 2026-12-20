//! 七个设置分类的具体控件。

use egui::{Align, Button, Id, Layout, RichText, Slider, TextEdit, Ui};

use crate::beautify::{MAX_PADDING, MAX_RADIUS};
use crate::filename_template::NameParts;
use crate::i18n;
use crate::record::RecordFormat;
use crate::settings::{
    sanitize_language, PinSettings, RegionTools, MAX_DELAY_SECONDS, MAX_HISTORY_LIMIT,
    MIN_HISTORY_LIMIT,
};
use crate::ui::design;
use crate::ui::theme::{Accent, ThemeMode};
use crate::ui::window::WindowKey;

use super::{
    display_accelerator, error_label, Filter, HotkeySlot, Section, SettingsCommand, SettingsView,
    TEMPLATE_MAX,
};

const TEMPLATE_TOKENS: [&str; 5] = ["{date}", "{time}", "{datetime}", "{mode}", "{seq}"];

const REGION_TOOL_FIELDS: [(&str, &str); 14] = [
    ("arrow", "selection.tool.arrow"),
    ("rect", "selection.tool.rect"),
    ("ellipse", "selection.tool.ellipse"),
    ("highlighter", "selection.tool.highlighter"),
    ("mosaic", "selection.tool.mosaic"),
    ("text", "selection.tool.text"),
    ("number", "selection.tool.number"),
    ("spotlight", "selection.tool.spotlight"),
    ("magnifier", "selection.tool.magnifier"),
    ("bubble", "selection.tool.bubble"),
    ("sticker", "selection.tool.sticker"),
    ("erase", "selection.tool.erase"),
    ("ocr", "selection.action.ocr"),
    ("qr", "selection.action.qr"),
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
        ],
        Section::Shortcuts => &[
            ("settings.mode.region", "settings.hotkeys.hint"),
            ("settings.mode.window", "settings.hotkeys.hint"),
            ("settings.mode.fullscreen", "settings.hotkeys.hint"),
            (
                "settings.hotkeys.clipboard_pin_label",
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
            ("settings.history.open_label", "settings.history.open_hint"),
        ],
        Section::Export => &[
            (
                "settings.export.apply_label",
                "settings.export.beautify_hint",
            ),
            (
                "settings.export.preset_label",
                "settings.export.beautify_hint",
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
                "settings.export.shadow_label",
                "settings.export.shadow_hint",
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
            ("settings.help.label", "settings.help.hint"),
            ("settings.logs.label", "settings.logs.hint"),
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
                | "capture-delay"
                | "history-limit"
                | "history-enabled"
                | "recording-enabled"
                | "general-autostart"
                | "general-pin-restore"
                | "general-update-startup"
                | "export-use-template"
                | "export-shadow"
                | "export-apply-beautify"
        );
        let controls = if compact {
            if matches!(id, "capture-delay" | "history-limit") {
                94.0
            } else {
                44.0
            }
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
        ui.horizontal(|ui| {
            let label_id = ui
                .allocate_ui_with_layout(
                    egui::vec2(
                        width - controls - 16.0,
                        if hint_key.is_empty() { 20.0 } else { 40.0 },
                    ),
                    Layout::top_down(Align::Min),
                    label,
                )
                .inner;
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if compact && !matches!(id, "capture-delay" | "history-limit") {
                    control(ui, label_id)
                } else {
                    ui.allocate_ui_with_layout(
                        egui::vec2(controls, if id == "appearance-theme" { 66.0 } else { 31.0 }),
                        Layout::top_down(Align::Min),
                        |ui| control(ui, label_id),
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
        if !filter.query.is_empty() {
            ui.label(
                RichText::new(section.label())
                    .size(18.0)
                    .strong()
                    .variation("wght", 625.0),
            );
        }
        design::sheet(ui).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = if section == Section::Capture {
                9.0
            } else {
                6.0
            };
            match section {
                Section::Capture => self.capture_section(ui, filter),
                Section::Shortcuts => self.shortcuts_section(ui, filter),
                Section::Recording => self.recording_section(ui, filter),
                Section::History => self.history_section(ui, filter),
                Section::Export => self.export_section(ui, filter),
                Section::General => self.general_section(ui, filter),
                Section::About => self.about_section(ui, filter),
            }
        });
        ui.add_space(10.0);
        if section == Section::Capture {
            self.region_tools(ui, filter);
        }
    }

    fn capture_section(&mut self, ui: &mut Ui, filter: &Filter<'_>) {
        let mut capture = self.settings.capture;

        if filter.row(
            "settings.capture.delay_label",
            "settings.capture.delay_hint",
        ) {
            let response = labeled_row(
                ui,
                "capture-delay",
                "settings.capture.delay_label",
                "settings.capture.delay_hint",
                |ui, label| {
                    ui.horizontal(|ui| {
                        let response = ui
                            .add(TextEdit::singleline(&mut self.delay_draft).desired_width(50.0))
                            .labelled_by(label);
                        ui.label(i18n::t("settings.unit.seconds"));
                        response
                    })
                    .inner
                },
            );
            if response.lost_focus() {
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
            ui.separator();
        }

        if filter.row(
            "settings.capture.cursor_label",
            "settings.capture.cursor_hint",
        ) {
            let mut value = capture.capture_cursor;
            let response = labeled_row(
                ui,
                "capture-cursor",
                "settings.capture.cursor_label",
                "settings.capture.cursor_hint",
                |ui, label| ui.add(design::toggle(&mut value)).labelled_by(label),
            );
            if response.changed() {
                capture.capture_cursor = value;
            }
            ui.separator();
        }

        if filter.row(
            "settings.capture.multi_monitor_label",
            "settings.capture.multi_monitor_hint",
        ) {
            let mut value = capture.multi_monitor;
            let response = labeled_row(
                ui,
                "capture-multi-monitor",
                "settings.capture.multi_monitor_label",
                "settings.capture.multi_monitor_hint",
                |ui, label| ui.add(design::toggle(&mut value)).labelled_by(label),
            );
            if response.changed() {
                capture.multi_monitor = value;
            }
            ui.separator();
        }

        if filter.row(
            "settings.capture.long_capture_label",
            "settings.capture.long_capture_hint",
        ) {
            let mut value = capture.long_capture;
            let response = labeled_row(
                ui,
                "capture-long",
                "settings.capture.long_capture_label",
                "settings.capture.long_capture_hint",
                |ui, label| ui.add(design::toggle(&mut value)).labelled_by(label),
            );
            if response.changed() {
                capture.long_capture = value;
            }
        }

        if capture != self.settings.capture {
            self.settings.capture = capture.sanitized();
            self.mark_dirty();
        }
    }

    fn region_tools(&mut self, ui: &mut Ui, filter: &Filter<'_>) {
        let tool_hit = REGION_TOOL_FIELDS
            .iter()
            .any(|(_, label_key)| filter.row(label_key, ""));
        if !filter.row("settings.region_tools.title", "settings.region_tools.hint") && !tool_hit {
            return;
        }
        let mut tools = self.settings.region_tools;
        let enabled = REGION_TOOL_FIELDS
            .iter()
            .filter(|(field, _)| region_tool_get(&tools, field))
            .count();
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(i18n::t("settings.region_tools.title"))
                    .size(18.0)
                    .strong()
                    .variation("wght", 625.0),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.label(
                    RichText::new(i18n::tp(
                        "settings.region_tools.count",
                        &[
                            ("enabled", &enabled.to_string()),
                            ("total", &REGION_TOOL_FIELDS.len().to_string()),
                        ],
                    ))
                    .small()
                    .weak(),
                );
            });
        });
        ui.add_space(3.0);
        design::sheet(ui)
            .inner_margin(egui::Margin::symmetric(12, 10))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.spacing_mut().item_spacing.x = 3.0;
                let fields: Vec<_> = REGION_TOOL_FIELDS
                    .iter()
                    .filter(|(_, key)| filter.row(key, ""))
                    .collect();
                let columns = if ui.available_width() >= 552.0 { 7 } else { 5 };
                for row in fields.chunks(columns) {
                    ui.columns(columns, |cells| {
                        for (cell, (field, key)) in cells.iter_mut().zip(row.iter().copied()) {
                            let value = region_tool_get(&tools, field);
                            if design::tile(cell, field, &i18n::t(key), value, false).clicked() {
                                region_tool_set(&mut tools, field, !value);
                            }
                        }
                    });
                }
            });
        ui.label(
            RichText::new(i18n::t("settings.region_tools.hint"))
                .size(12.5)
                .weak(),
        );
        if !region_tools_at_defaults(&tools)
            && ui.button(i18n::t("settings.region_tools.reset")).clicked()
        {
            tools = RegionTools::default();
        }
        if tools != self.settings.region_tools {
            self.settings.region_tools = tools;
            self.mark_dirty();
        }
    }

    fn shortcuts_section(&mut self, ui: &mut Ui, filter: &Filter<'_>) {
        for slot in HotkeySlot::ALL {
            if !filter.row(slot.label_key(), "settings.hotkeys.hint") {
                continue;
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
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(mode.clone())
                        .strong()
                        .variation("wght", 625.0),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if slot.optional()
                        && bound
                        && !recording
                        && ui
                            .add(Button::new(i18n::t("settings.hotkeys.clear")))
                            .clicked()
                    {
                        clear = true;
                    }
                    let response = if bound && !recording {
                        design::keycaps(ui, &text, true)
                    } else {
                        ui.add(
                            Button::new(RichText::new(text).color(ui.visuals().hyperlink_color))
                                .min_size(egui::vec2(128.0, 34.0))
                                .fill(ui.visuals().widgets.active.weak_bg_fill),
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
                self.recording = Some(slot);
                self.held.clear();
                ui.ctx().request_repaint();
            }
            if clear {
                slot.set(&mut self.settings.hotkeys, String::new());
                self.recording = None;
                self.refresh_hotkey_errors();
                self.mark_dirty();
            }
            if let Some(error) = error {
                error_label(ui, &error);
            }
        }
    }

    fn recording_section(&mut self, ui: &mut Ui, filter: &Filter<'_>) {
        let mut recording = self.settings.recording;

        if filter.row(
            "settings.recording.enabled_label",
            "settings.recording.enabled_hint",
        ) {
            let mut value = recording.enabled;
            let response = labeled_row(
                ui,
                "recording-enabled",
                "settings.recording.enabled_label",
                "settings.recording.enabled_hint",
                |ui, label| ui.add(design::toggle(&mut value)).labelled_by(label),
            );
            if response.changed() {
                recording.enabled = value;
            }
            ui.add_space(4.0);
        }

        let enabled = recording.enabled;
        if filter.row_with(&[
            "settings.recording.format_label",
            "settings.recording.format_hint",
            "settings.recording.format.gif",
            "settings.recording.format.webp",
            "settings.recording.format.mp4",
        ]) {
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
            ui.add_space(4.0);
        }

        if filter.row(
            "settings.recording.fps_label",
            "settings.recording.fps_hint",
        ) {
            let mut fps = crate::record::resolve_recording_fps(recording.format, recording.fps);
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

        if !enabled {
            ui.add_space(4.0);
            ui.label(RichText::new(i18n::t("settings.recording.unavailable")).weak());
        }

        if recording != self.settings.recording {
            self.settings.recording = recording.sanitized();
            self.mark_dirty();
        }
    }

    fn history_section(&mut self, ui: &mut Ui, filter: &Filter<'_>) {
        let mut history = self.settings.history;

        if filter.row(
            "settings.history.enabled_label",
            "settings.history.enabled_hint",
        ) {
            let mut value = history.enabled;
            let response = labeled_row(
                ui,
                "history-enabled",
                "settings.history.enabled_label",
                "settings.history.enabled_hint",
                |ui, label| ui.add(design::toggle(&mut value)).labelled_by(label),
            );
            if response.changed() {
                history.enabled = value;
            }
            ui.add_space(4.0);
        }

        if filter.row(
            "settings.history.limit_label",
            "settings.history.limit_hint",
        ) {
            let response = labeled_row(
                ui,
                "history-limit",
                "settings.history.limit_label",
                "settings.history.limit_hint",
                |ui, label| {
                    ui.horizontal(|ui| {
                        let response = ui
                            .add(TextEdit::singleline(&mut self.history_draft).desired_width(64.0))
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
            ui.add_space(4.0);
        }

        if filter.row("settings.history.open_label", "settings.history.open_hint") {
            labeled_row(
                ui,
                "history-open",
                "settings.history.open_label",
                "settings.history.open_hint",
                |ui, _label| {
                    if design::action(ui, "history", &i18n::t("settings.history.open_button"), false).clicked() {
                        self.commands
                            .push(SettingsCommand::Open(WindowKey::History));
                    }
                    ui.allocate_response(egui::Vec2::ZERO, egui::Sense::hover())
                },
            );
        }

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
        let mut export = self.settings.export.clone();

        ui.label(
            RichText::new(i18n::t("settings.export.beautify_title"))
                .strong()
                .variation("wght", 625.0),
        );
        ui.label(RichText::new(i18n::t("settings.export.beautify_hint")).weak());
        ui.add_space(4.0);

        if filter.row(
            "settings.export.apply_label",
            "settings.export.beautify_hint",
        ) {
            let mut value = export.apply_beautify;
            let response = labeled_row(
                ui,
                "export-apply-beautify",
                "settings.export.apply_label",
                "",
                |ui, label| ui.add(design::toggle(&mut value)).labelled_by(label),
            );
            if response.changed() {
                export.apply_beautify = value;
            }
            ui.add_space(4.0);
        }

        let beautify_on = export.apply_beautify;
        if filter.row_with(&[
            "settings.export.preset_label",
            "settings.export.beautify_hint",
            "settings.export.preset.paper",
            "settings.export.preset.slate",
            "settings.export.preset.ink",
            "settings.export.preset.dawn",
            "settings.export.preset.ocean",
            "settings.export.preset.dusk",
        ]) {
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
                                .map(|(_, _, [r, g, b], _)| egui::Color32::from_rgb(*r, *g, *b));
                            design::choice(ui, label, selected, color)
                        },
                    );
                    ui.allocate_response(egui::Vec2::ZERO, egui::Sense::hover())
                },
            );
            if preset != export.beautify.preset {
                export.beautify.preset = preset;
            }
            ui.add_space(4.0);
        }

        if filter.row(
            "settings.export.padding_label",
            "settings.export.padding_hint",
        ) {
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
            ui.add_space(4.0);
        }

        if filter.row(
            "settings.export.radius_label",
            "settings.export.radius_hint",
        ) {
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
            ui.add_space(4.0);
        }

        if filter.row(
            "settings.export.shadow_label",
            "settings.export.shadow_hint",
        ) {
            let mut value = export.beautify.shadow;
            let response = labeled_row(
                ui,
                "export-shadow",
                "settings.export.shadow_label",
                "settings.export.shadow_hint",
                |ui, label| {
                    ui.add_enabled(beautify_on, design::toggle(&mut value))
                        .labelled_by(label)
                },
            );
            if response.changed() {
                export.beautify.shadow = value;
            }
        }
        if !beautify_on {
            ui.label(RichText::new(i18n::t("settings.export.beautify_disabled")).weak());
        }

        ui.add_space(12.0);
        ui.separator();
        ui.label(
            RichText::new(i18n::t("settings.section.naming"))
                .strong()
                .variation("wght", 625.0),
        );
        ui.add_space(4.0);

        if filter.row(
            "settings.export.apply_template_label",
            "settings.export.apply_template_hint",
        ) {
            let mut value = export.use_filename_template;
            let response = labeled_row(
                ui,
                "export-use-template",
                "settings.export.apply_template_label",
                "settings.export.apply_template_hint",
                |ui, label| ui.add(design::toggle(&mut value)).labelled_by(label),
            );
            if response.changed() {
                export.use_filename_template = value;
            }
            ui.add_space(4.0);
        }

        let template_on = export.use_filename_template;
        if filter.row(
            "settings.export.template_label",
            "settings.export.template_hint",
        ) {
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
                let sanitized = crate::filename_template::sanitize_template(&self.template_draft);
                self.template_draft = sanitized.clone();
                if export.filename_template != sanitized {
                    export.filename_template = sanitized;
                }
            }

            if template_on {
                ui.horizontal_wrapped(|ui| {
                    for token in TEMPLATE_TOKENS {
                        if ui
                            .add(Button::new(token).small())
                            .on_hover_text(i18n::tp(
                                "settings.export.template_insert_title",
                                &[("token", token)],
                            ))
                            .clicked()
                        {
                            insert_template_token(
                                ui.ctx(),
                                template_id,
                                &mut self.template_draft,
                                token,
                            );
                            self.dirty = true;
                        }
                    }
                });
            }
            if template_on {
                let example = crate::filename_template::suggest_with(
                    None,
                    true,
                    &self.template_draft,
                    &NameParts::now("region"),
                    "png",
                );
                ui.label(
                    RichText::new(i18n::tp(
                        "settings.export.template_preview",
                        &[("example", &example)],
                    ))
                    .weak(),
                );
            }
            if let Some(notice) = template_notice(&self.template_draft) {
                if !template_on {
                    ui.label(RichText::new(i18n::t("settings.export.template_disabled")).weak());
                } else {
                    error_label(ui, &notice);
                }
            }
        }

        if export != self.settings.export {
            self.settings.export = export.sanitized();
            self.mark_dirty();
        }
    }

    fn general_section(&mut self, ui: &mut Ui, filter: &Filter<'_>) {
        if filter.row_with(&[
            "settings.appearance.label",
            "settings.appearance.hint",
            "settings.appearance.system",
            "settings.appearance.light",
            "settings.appearance.dark",
        ]) {
            let mut mode = ThemeMode::from_setting(&self.settings.theme);
            let options = [
                (ThemeMode::System, i18n::t("settings.appearance.system")),
                (ThemeMode::Light, i18n::t("settings.appearance.light")),
                (ThemeMode::Dark, i18n::t("settings.appearance.dark")),
            ];
            let changed = labeled_row(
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
            let _ = changed;
            if mode.setting() != self.settings.theme {
                self.settings.theme = mode.setting().to_string();
                self.mark_dirty();
            }
            ui.add_space(4.0);
        }

        if filter.row_with(&[
            "settings.appearance.accent_label",
            "settings.appearance.accent_hint",
            "settings.appearance.accent.cobalt",
            "settings.appearance.accent.iris",
            "settings.appearance.accent.amber",
            "settings.appearance.accent.jade",
            "settings.appearance.accent.graphite",
        ]) {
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
                                crate::ui::theme::Palette::new(*accent, dark).accent,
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
            ui.add_space(4.0);
        }

        if filter.row_with(&[
            "settings.language.label",
            "settings.language.hint",
            "language.system",
            "language.zh_cn",
            "language.en",
        ]) {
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
            ui.add_space(10.0);
        }

        ui.separator();
        ui.label(
            RichText::new(i18n::t("settings.autostart.title"))
                .strong()
                .variation("wght", 625.0),
        );
        ui.add_space(4.0);

        if filter.row("settings.autostart.label", "settings.autostart.title") {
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
                |ui, label| ui.add(design::toggle(&mut value)).labelled_by(label),
            );
            ui.label(RichText::new(help).weak());
            if response.changed() {
                self.autostart.enabled = value;
                self.commands.push(SettingsCommand::Autostart(value));
                self.dirty = true;
            }
            ui.add_space(4.0);
        }

        if filter.row(
            "settings.update.startup_label",
            "settings.update.startup_hint",
        ) {
            let mut update = self.settings.update;
            let mut value = update.check_on_startup;
            let response = labeled_row(
                ui,
                "general-update-startup",
                "settings.update.startup_label",
                "settings.update.startup_hint",
                |ui, label| ui.add(design::toggle(&mut value)).labelled_by(label),
            );
            if response.changed() {
                update.check_on_startup = value;
                self.settings.update = update;
                self.mark_dirty();
            }
            ui.add_space(4.0);
        }

        if filter.row("settings.pin.restore_label", "settings.pin.restore_hint") {
            let mut pin: PinSettings = self.settings.pin;
            let mut value = pin.restore;
            let response = labeled_row(
                ui,
                "general-pin-restore",
                "settings.pin.restore_label",
                "settings.pin.restore_hint",
                |ui, label| ui.add(design::toggle(&mut value)).labelled_by(label),
            );
            if response.changed() {
                pin.restore = value;
                self.settings.pin = pin;
                self.mark_dirty();
            }
            ui.add_space(10.0);
        }

        ui.separator();
        ui.label(
            RichText::new(i18n::t("settings.help.title"))
                .strong()
                .variation("wght", 625.0),
        );
        ui.add_space(4.0);

        if filter.row("settings.help.label", "settings.help.hint") {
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
            ui.add_space(4.0);
        }

        if filter.row("settings.logs.label", "settings.logs.hint") {
            let response = labeled_row(
                ui,
                "general-logs",
                "settings.logs.label",
                "settings.logs.hint",
                |ui, _label| {
                    if ui.button(i18n::t("settings.logs.button")).clicked() {
                        if let Err(error) = super::logs::open_log_directory() {
                            self.error =
                                Some(format!("{}: {error}", i18n::t("settings.logs.open_failed")));
                            self.dirty = true;
                        }
                    }
                    ui.allocate_response(egui::Vec2::ZERO, egui::Sense::hover())
                },
            );
            let _ = response;
            let path =
                super::logs::log_display().unwrap_or_else(|| i18n::t("settings.logs.unavailable"));
            ui.label(RichText::new(path).weak());
        }
    }

    fn about_section(&mut self, ui: &mut Ui, filter: &Filter<'_>) {
        design::brand(ui);
        ui.label(RichText::new(i18n::t("settings.about.hint")).weak());
        ui.add_space(10.0);

        if filter.row(
            "settings.about.version_label",
            "settings.about.version_label",
        ) {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(i18n::t("settings.about.version_label"))
                        .strong()
                        .variation("wght", 625.0),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(format!("v{}", crate::updates::current_version()));
                });
            });
            ui.add_space(6.0);
        }

        if filter.row("settings.update.check_label", "settings.update.check_hint") {
            ui.label(
                RichText::new(i18n::t("settings.update.check_label"))
                    .strong()
                    .variation("wght", 625.0),
            );
            ui.label(RichText::new(i18n::t("settings.update.check_hint")).weak());
            ui.add_space(4.0);
            let install_version = match &self.update.result {
                Some(Ok(crate::updates::UpdateStatus::Available { latest, .. })) => {
                    Some(latest.clone())
                }
                _ => None,
            };
            ui.horizontal_wrapped(|ui| {
                let checking = self.update.checking;
                if ui
                    .add_enabled(
                        !checking,
                        design::primary(ui, i18n::t("settings.update.button")),
                    )
                    .clicked()
                {
                    self.start_update_check();
                    ui.ctx().request_repaint();
                }
                if let Some(version) = install_version {
                    if ui.button(i18n::t("settings.update.open_button")).clicked() {
                        self.commands
                            .push(SettingsCommand::InstallUpdate { version });
                    }
                }
            });
            if self.update.checking {
                ui.label(i18n::t("settings.update.checking"));
            } else if let Some(result) = &self.update.result {
                match result {
                    Ok(crate::updates::UpdateStatus::Available { latest, .. }) => {
                        ui.label(i18n::tp("updates.available", &[("version", latest)]));
                    }
                    Ok(crate::updates::UpdateStatus::UpToDate { current }) => {
                        ui.label(i18n::tp("updates.uptodate", &[("version", current)]));
                    }
                    Err(error) => {
                        ui.colored_label(
                            ui.visuals().error_fg_color,
                            i18n::tp("updates.check_failed", &[("error", error)]),
                        );
                    }
                }
            }
            ui.add_space(10.0);
        }

        if filter.row("settings.about.quit_label", "settings.about.quit_hint") {
            ui.label(
                RichText::new(i18n::t("settings.about.quit_label"))
                    .strong()
                    .variation("wght", 625.0),
            );
            ui.label(RichText::new(i18n::t("settings.about.quit_hint")).weak());
            let armed = self.quit_armed_at.is_some();
            let text = if armed {
                i18n::t("settings.about.quit_confirm")
            } else {
                i18n::t("settings.about.quit_button")
            };
            if ui
                .add(Button::new(
                    RichText::new(text).color(ui.visuals().error_fg_color),
                ))
                .clicked()
            {
                if armed {
                    self.quit_armed_at = None;
                    self.commands.push(SettingsCommand::Quit);
                } else {
                    self.quit_armed_at = Some(std::time::Instant::now());
                    self.dirty = true;
                }
            }
        }
    }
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
        _ => {}
    }
}

fn region_tools_at_defaults(tools: &RegionTools) -> bool {
    let defaults = RegionTools::default();
    REGION_TOOL_FIELDS
        .iter()
        .all(|(field, _)| region_tool_get(tools, field) == region_tool_get(&defaults, field))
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
