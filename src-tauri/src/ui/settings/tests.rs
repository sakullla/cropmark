//! `egui_kittest` 覆盖：分类导航、跨分类搜索、热键录入/冲突、非法输入与主题切换。

use egui::Key;
use egui_kittest::{kittest::Queryable, Harness};

use crate::autostart::AutostartState;
use crate::i18n;
use crate::settings::StoredSettings;

use super::{
    display_accelerator, settings_content_ui, settings_ui, HotkeySlot, Section, SettingsCommand,
    SettingsOutcome, SettingsView,
};

struct TestState {
    view: SettingsView,
    outcomes: Vec<SettingsOutcome>,
}

fn autostart() -> AutostartState {
    AutostartState {
        enabled: false,
        message: None,
        rejection: None,
    }
}

fn test_fonts() -> egui::FontDefinitions {
    static FONTS: std::sync::OnceLock<egui::FontDefinitions> = std::sync::OnceLock::new();
    FONTS
        .get_or_init(|| crate::ui::fonts::font_definitions().0)
        .clone()
}

fn harness() -> Harness<'static, TestState> {
    Harness::builder()
        .with_context_setup(|context| context.set_fonts(test_fonts()))
        .build_ui_state(
            |ui, state: &mut TestState| {
                let outcome = settings_ui(ui, &mut state.view);
                if !outcome.is_empty() {
                    state.outcomes.push(outcome);
                }
            },
            TestState {
                view: SettingsView::new(StoredSettings::default(), autostart()),
                outcomes: Vec::new(),
            },
        )
}

fn last_save(state: &TestState) -> Option<StoredSettings> {
    state
        .outcomes
        .iter()
        .rev()
        .find_map(|outcome| match outcome {
            SettingsOutcome::Commands(commands) => commands.iter().rev().find_map(|command| {
                if let SettingsCommand::Save(settings) = command {
                    Some(settings.clone())
                } else {
                    None
                }
            }),
            _ => None,
        })
}

#[test]
fn loaded_settings_are_sanitized_before_the_view_uses_them() {
    let mut settings = StoredSettings::default();
    settings.capture.delay_seconds = 999;
    settings.history.limit = 999;
    settings.language = "klingon".into();
    settings.theme = "neon".into();
    settings.accent = "magenta".into();
    let sanitized = settings.sanitized();
    assert_eq!(sanitized.capture.delay_seconds, 60);
    assert_eq!(sanitized.history.limit, 200);
    assert_eq!(sanitized.language, "system");
    assert_eq!(sanitized.theme, "system");
    assert_eq!(sanitized.accent, "cobalt");
}

#[test]
fn every_section_exposes_accessible_names() {
    let mut harness = harness();
    for section in Section::ALL {
        harness.state_mut().view.section = section;
        harness.run();
        harness.check_accessibility();
    }
}

#[test]
fn navigation_clicks_and_keyboard_move_between_sections() {
    let mut harness = harness();
    harness.run();
    harness
        .get_by_label(&i18n::t("settings.group.export"))
        .click();
    harness.run();
    assert_eq!(harness.state().view.section, Section::Export);

    // 导航按钮保持焦点，方向键循环到下一个分类。
    harness.key_press(Key::ArrowDown);
    harness.run();
    assert_eq!(harness.state().view.section, Section::General);

    harness.key_press(Key::End);
    harness.run();
    assert_eq!(harness.state().view.section, Section::About);
}

#[test]
fn search_locates_a_row_from_another_section() {
    let mut harness = harness();
    harness.state_mut().view.section = Section::About;
    harness.run();

    let query = i18n::t("settings.capture.delay_label");
    let search = i18n::t("settings.search.placeholder");
    let input = harness.get_by_label(&search);
    input.click();
    input.type_text(&query);
    harness.run();

    assert_eq!(harness.state().view.search, query);
    assert!(
        harness.query_by_label(&query).is_some(),
        "delay row should be visible while searching from About"
    );
}

#[test]
fn search_without_hits_shows_empty_state() {
    let mut harness = harness();
    harness.run();
    let search = i18n::t("settings.search.placeholder");
    let input = harness.get_by_label(&search);
    input.click();
    input.type_text("zzzz-no-such-setting");
    harness.run();
    assert!(harness
        .query_by_label(&i18n::t("settings.search.empty"))
        .is_some());
}

#[test]
fn clear_search_restores_current_section_and_keeps_typing_focus() {
    let mut harness = harness();
    harness.state_mut().view.section = Section::Shortcuts;
    harness.state_mut().view.search = "no-such-setting".into();
    harness.run();
    harness
        .get_by_label(&i18n::t("history.search.clear"))
        .click();
    harness.run();
    assert!(harness.state().view.search.is_empty());
    assert_eq!(harness.state().view.section, Section::Shortcuts);
    assert!(harness.ctx.text_edit_focused());
    assert!(harness
        .query_by_label(&i18n::t("history.search.clear"))
        .is_none());
}

#[test]
fn hotkey_capture_records_combination_and_reports_conflict() {
    let mut harness = harness();
    harness.state_mut().view.section = Section::Shortcuts;
    harness.run();

    let window_accelerator = harness.state().view.settings.hotkeys.window.clone();
    harness
        .get_by_label(&display_accelerator(&window_accelerator))
        .click();
    harness.run();

    harness.key_press_modifiers(egui::Modifiers::ALT | egui::Modifiers::SHIFT, Key::A);
    harness.run();

    assert_eq!(harness.state().view.settings.hotkeys.window, "Alt+Shift+A");
    let error = harness
        .state()
        .view
        .hotkey_errors
        .window
        .clone()
        .expect("duplicate capture hotkey should conflict");
    assert!(harness
        .query_by_label_contains(&i18n::tp(
            "settings.hotkey.error_prefix",
            &[("detail", &error)],
        ))
        .is_some());
}

#[test]
fn invalid_history_limit_is_rejected_with_readable_error() {
    let mut harness = harness();
    harness.state_mut().view.section = Section::History;
    harness.run();
    let previous = harness.state().view.settings.history.limit;

    let limit_label = i18n::t("settings.history.limit_label");
    let input = harness.get_by_label(&limit_label);
    input.click();
    input.type_text("999");
    harness.run();
    harness.key_press(Key::Enter);
    harness.run();

    assert_eq!(harness.state().view.settings.history.limit, previous);
    assert_eq!(
        harness.state().view.history_error.as_deref(),
        Some(i18n::t("settings.history.limit_error").as_str())
    );
    assert!(harness
        .query_by_label(&i18n::t("settings.history.limit_error"))
        .is_some());
}

#[test]
fn theme_and_language_changes_are_saved_through_one_snapshot() {
    let mut harness = harness();
    harness.state_mut().view.section = Section::General;
    harness.run();

    harness
        .get_by_label(&i18n::t("settings.appearance.dark"))
        .click();
    harness.run();
    assert_eq!(harness.state().view.settings.theme, "dark");

    harness.get_by_label(&i18n::t("language.en")).click();
    harness.run();
    assert_eq!(harness.state().view.settings.language, "en");

    let saved = last_save(harness.state()).expect("changes should request a save");
    assert_eq!(saved.theme, "dark");
    assert_eq!(saved.language, "en");
}

#[test]
fn theme_radio_group_roams_with_arrow_keys() {
    let mut harness = harness();
    harness.state_mut().view.section = Section::General;
    harness.run();
    harness
        .get_by_label(&i18n::t("settings.appearance.dark"))
        .click();
    harness.run();
    assert_eq!(harness.state().view.settings.theme, "dark");

    harness.key_press(Key::ArrowRight);
    harness.run();
    assert_eq!(harness.state().view.settings.theme, "system");
}

#[test]
fn clipboard_hotkey_row_can_be_cleared() {
    let mut harness = harness();
    harness.state_mut().view.section = Section::Shortcuts;
    harness.state_mut().view.settings.hotkeys.pin_clipboard = "Ctrl+Alt+P".into();
    harness.run();

    harness
        .get_by_label(&i18n::t("settings.hotkeys.clear"))
        .click();
    harness.run();
    assert!(harness
        .state()
        .view
        .settings
        .hotkeys
        .pin_clipboard
        .is_empty());
    assert_eq!(
        HotkeySlot::ClipboardPin.get(&harness.state().view.settings.hotkeys),
        ""
    );
}

#[test]
fn quit_requires_a_second_click() {
    let mut harness = harness();
    harness.state_mut().view.section = Section::About;
    harness.run();

    harness
        .get_by_label(&i18n::t("settings.about.quit_button"))
        .click();
    harness.run();
    assert!(!harness.state().outcomes.iter().any(|outcome| {
        matches!(
            outcome,
            SettingsOutcome::Commands(commands)
                if commands.iter().any(|command| matches!(command, SettingsCommand::Quit))
        )
    }));

    harness
        .get_by_label(&i18n::t("settings.about.quit_confirm"))
        .click();
    harness.run();
    assert!(harness.state().outcomes.iter().any(|outcome| {
        matches!(
            outcome,
            SettingsOutcome::Commands(commands)
                if commands.iter().any(|command| matches!(command, SettingsCommand::Quit))
        )
    }));
}

#[test]
fn tab_order_reaches_search_before_navigation() {
    let mut harness = harness();
    harness.run();
    harness.key_press(Key::Tab);
    harness.run();
    assert!(
        harness.state().view.focus_search
            || harness
                .get_by_label(&i18n::t("settings.search.placeholder"))
                .is_focused(),
        "search field should be reachable from the start"
    );
}

#[test]
fn registration_errors_from_the_os_reach_the_shortcuts_section() {
    let mut harness = harness();
    harness.state_mut().view.section = Section::Shortcuts;
    let applied = harness.state().view.settings.hotkeys.clone();
    let errors = crate::hotkeys::HotkeyErrors {
        window: Some("error.hotkey.register".into()),
        ..crate::hotkeys::HotkeyErrors::default()
    };
    harness.state_mut().view.set_hotkey_errors(applied, errors);
    harness.run();

    let detail = i18n::t("error.hotkey.register");
    assert_eq!(
        harness.state().view.hotkey_errors.window.as_deref(),
        Some(detail.as_str())
    );
    assert!(harness
        .query_by_label_contains(&i18n::tp(
            "settings.hotkey.error_prefix",
            &[("detail", &detail)]
        ))
        .is_some());
}

#[test]
fn registration_errors_do_not_stick_after_editing_the_shortcut() {
    let mut harness = harness();
    harness.state_mut().view.section = Section::Shortcuts;
    let applied = harness.state().view.settings.hotkeys.clone();
    let errors = crate::hotkeys::HotkeyErrors {
        region: Some("error.hotkey.register".into()),
        ..crate::hotkeys::HotkeyErrors::default()
    };
    harness.state_mut().view.set_hotkey_errors(applied, errors);
    harness.run();
    assert!(harness.state().view.hotkey_errors.region.is_some());

    // 草稿换成还没注册过的组合：只按计划校验，旧注册错误不再显示。
    harness.state_mut().view.settings.hotkeys.region = "Ctrl+Alt+Q".into();
    harness.run();
    assert!(harness.state().view.hotkey_errors.region.is_none());
    assert!(harness
        .query_by_label_contains(&i18n::t("error.hotkey.register"))
        .is_none());
}

#[test]
fn plan_errors_take_precedence_over_registration_errors() {
    let mut view = SettingsView::new(StoredSettings::default(), autostart());
    view.settings.hotkeys.window = "Alt+Shift+A".into();
    let applied = view.settings.hotkeys.clone();
    let errors = crate::hotkeys::HotkeyErrors {
        window: Some("error.hotkey.register".into()),
        ..crate::hotkeys::HotkeyErrors::default()
    };
    view.set_hotkey_errors(applied, errors);

    assert!(view
        .hotkey_errors
        .window
        .as_deref()
        .is_some_and(|detail| detail.contains("冲突")));
    assert_eq!(
        view.registration.as_ref().unwrap().errors.window.as_deref(),
        Some("error.hotkey.register")
    );
}

#[test]
fn tray_unavailable_is_visible_in_settings_with_the_exit_path() {
    let mut harness = harness();
    harness.state_mut().view.set_tray_available(false);
    harness.run();
    assert!(!harness.state().view.tray_available());
    assert!(harness
        .query_by_label_contains(&i18n::t("tray.unavailable"))
        .is_some());

    harness.state_mut().view.section = Section::About;
    harness.run();
    assert!(harness
        .query_by_label(&i18n::t("settings.about.quit_button"))
        .is_some());
}

#[test]
fn update_snapshot_drives_about_card_without_polling() {
    use crate::updater::InstallForm;
    use crate::updates::{ReleaseInfo, UpdatePhase, UpdateSnapshot};

    let mut view = SettingsView::new(StoredSettings::default(), autostart());
    let release = ReleaseInfo {
        current: "0.4.2".into(),
        latest: "9.9.9".into(),
        url: "https://github.com/sakullla/cropmark/releases/tag/v9.9.9".into(),
        pub_date: Some("2026-12-20T00:00:00Z".into()),
        notes: Some("Release summary".into()),
        install_form: InstallForm::WindowsNsis,
    };
    let available = UpdateSnapshot {
        generation: 1,
        phase: UpdatePhase::Available(release.clone()),
        relaunch_notice: None,
    };
    assert!(view.set_update_snapshot(available.clone()));
    assert!(!view.set_update_snapshot(available));
    view.arm_update_install_confirm();
    assert!(view.confirming_update_install);

    // 切离 Available 状态时自动收起内联确认栏。
    assert!(view.set_update_snapshot(UpdateSnapshot {
        generation: 2,
        phase: UpdatePhase::UpToDate {
            current: "9.9.9".into(),
        },
        relaunch_notice: None,
    }));
    assert!(!view.confirming_update_install);
}

fn all_commands(state: &TestState) -> Vec<SettingsCommand> {
    state
        .outcomes
        .iter()
        .flat_map(|outcome| match outcome {
            SettingsOutcome::Commands(commands) => commands.clone(),
            _ => Vec::new(),
        })
        .collect()
}

fn sample_release_info(form: crate::updater::InstallForm) -> crate::updates::ReleaseInfo {
    crate::updates::ReleaseInfo {
        current: "0.4.2".into(),
        latest: "99.0.0".into(),
        url: "https://github.com/sakullla/cropmark/releases/tag/v99.0.0".into(),
        pub_date: Some("2026-12-20T08:00:00Z".into()),
        notes: Some("- Non-blocking update workflow\n- Streaming progress & cancel".into()),
        install_form: form,
    }
}

#[test]
fn about_update_card_idle_emits_check_updates_command() {
    let mut harness = harness();
    harness.state_mut().view.section = Section::About;
    harness
        .state_mut()
        .view
        .set_update_snapshot(crate::updates::UpdateSnapshot::default());
    harness.run();

    harness
        .get_by_role_and_label(
            egui::accesskit::Role::Button,
            &i18n::t("settings.update.button"),
        )
        .click();
    harness.run();
    assert!(all_commands(harness.state()).contains(&SettingsCommand::CheckUpdates));
    harness.check_accessibility();
}

#[test]
fn about_update_card_available_uses_inline_confirmation_without_blocking() {
    use crate::updater::InstallForm;
    use crate::updates::{UpdatePhase, UpdateSnapshot};

    let mut harness = harness();
    harness.state_mut().view.section = Section::About;
    harness.state_mut().view.set_update_snapshot(UpdateSnapshot {
        generation: 1,
        phase: UpdatePhase::Available(sample_release_info(InstallForm::WindowsNsis)),
        relaunch_notice: None,
    });
    harness.run();

    assert!(harness.query_by_label_contains("v99.0.0").is_some());
    assert!(harness.query_by_label_contains("2026-12-20").is_some());
    assert!(harness
        .query_by_label_contains("Non-blocking update workflow")
        .is_some());
    harness.check_accessibility();

    // 首次点击「下载并安装」只展开内联确认栏，不立即触发安装。
    harness
        .get_by_label(&i18n::t("settings.update.open_button"))
        .click();
    harness.run();
    assert!(harness.state().view.confirming_update_install);
    assert!(all_commands(harness.state()).is_empty());
    assert!(harness
        .query_by_label(&i18n::t("settings.update.confirm_button"))
        .is_some());
    harness.check_accessibility();

    // 点击「取消」收起内联确认栏。
    harness
        .get_by_label(&i18n::t("settings.update.cancel"))
        .click();
    harness.run();
    assert!(!harness.state().view.confirming_update_install);
    assert!(all_commands(harness.state()).is_empty());

    // 再次展开并确认后才发出 InstallUpdate 命令。
    harness
        .get_by_label(&i18n::t("settings.update.open_button"))
        .click();
    harness.run();
    harness
        .get_by_label(&i18n::t("settings.update.confirm_button"))
        .click();
    harness.run();
    assert!(all_commands(harness.state()).contains(&SettingsCommand::InstallUpdate {
        version: "99.0.0".into(),
    }));
}

#[test]
fn about_update_card_unrecognized_form_opens_release_page() {
    use crate::updater::InstallForm;
    use crate::updates::{UpdatePhase, UpdateSnapshot};

    let mut harness = harness();
    harness.state_mut().view.section = Section::About;
    let release = sample_release_info(InstallForm::Unrecognized);
    let url = release.url.clone();
    harness.state_mut().view.set_update_snapshot(UpdateSnapshot {
        generation: 1,
        phase: UpdatePhase::Available(release),
        relaunch_notice: None,
    });
    harness.run();

    assert!(harness
        .query_by_label(&i18n::t("settings.update.open_button"))
        .is_none());
    harness
        .get_by_label(&i18n::t("settings.update.open_release"))
        .click();
    harness.run();
    assert!(all_commands(harness.state()).contains(&SettingsCommand::OpenReleasePage { url }));
    harness.check_accessibility();
}

#[test]
fn about_update_card_downloading_shows_progress_and_emits_cancel() {
    use crate::updater::InstallForm;
    use crate::updates::{UpdatePhase, UpdateSnapshot};

    let mut harness = harness();
    harness.state_mut().view.section = Section::About;
    harness.state_mut().view.set_update_snapshot(UpdateSnapshot {
        generation: 2,
        phase: UpdatePhase::Downloading {
            release: sample_release_info(InstallForm::WindowsNsis),
            downloaded: 12 * 1024 * 1024,
            total: Some(24 * 1024 * 1024),
        },
        relaunch_notice: None,
    });
    harness.run();

    assert!(harness.query_by_label_contains("50%").is_some());
    assert!(harness.query_by_label_contains("12.0 MB").is_some());
    harness
        .get_by_label(&i18n::t("settings.update.cancel"))
        .click();
    harness.run();
    assert!(all_commands(harness.state()).contains(&SettingsCommand::CancelUpdate));
    harness.check_accessibility();
}

#[test]
fn about_update_card_verifying_installing_failed_and_relaunch_notice_render_accessibly() {
    use crate::updater::InstallForm;
    use crate::updates::{FailureKind, UpdatePhase, UpdateSnapshot};

    let release = sample_release_info(InstallForm::WindowsNsis);
    let mut harness = harness();
    harness.state_mut().view.section = Section::About;

    // 1. Verifying (spinner keeps repainting, so step explicitly)
    harness.state_mut().view.set_update_snapshot(UpdateSnapshot {
        generation: 3,
        phase: UpdatePhase::Verifying {
            release: release.clone(),
        },
        relaunch_notice: None,
    });
    harness.run_steps(2);
    assert!(harness
        .query_by_label(&i18n::t("settings.update.verifying"))
        .is_some());
    harness.check_accessibility();

    // 2. Installing (spinner keeps repainting, so step explicitly)
    harness.state_mut().view.set_update_snapshot(UpdateSnapshot {
        generation: 4,
        phase: UpdatePhase::Installing {
            release: release.clone(),
        },
        relaunch_notice: None,
    });
    harness.run_steps(2);
    assert!(harness
        .query_by_label(&i18n::t("settings.update.installing"))
        .is_some());
    harness.check_accessibility();

    // 3. Failed (download) + relaunch notice banner
    harness.state_mut().view.set_update_snapshot(UpdateSnapshot {
        generation: 5,
        phase: UpdatePhase::Failed {
            kind: FailureKind::Download,
            message: "download stalled".into(),
            release: Some(release.clone()),
        },
        relaunch_notice: Some(i18n::t("updates.relaunch_failed")),
    });
    harness.run();
    assert!(harness.query_by_label_contains("download stalled").is_some());
    harness
        .get_by_label(&i18n::t("settings.update.dismiss"))
        .click();
    harness.run();
    harness
        .get_by_label(&i18n::t("settings.update.retry"))
        .click();
    harness.run();
    harness
        .get_by_label(&i18n::t("settings.update.open_release"))
        .click();
    harness.run();

    let cmds = all_commands(harness.state());
    assert!(cmds.contains(&SettingsCommand::DismissRelaunchNotice));
    assert!(cmds.contains(&SettingsCommand::InstallUpdate {
        version: release.latest,
    }));
    assert!(cmds.contains(&SettingsCommand::OpenReleasePage { url: release.url }));
    harness.check_accessibility();
}

#[test]
fn export_section_renders_live_beautify_preview_and_template_example() {
    let mut harness = Harness::builder()
        .with_size(egui::vec2(960.0, 1500.0))
        .with_context_setup(|context| context.set_fonts(test_fonts()))
        .build_ui_state(
            |ui, state: &mut TestState| {
                let outcome = settings_ui(ui, &mut state.view);
                if !outcome.is_empty() {
                    state.outcomes.push(outcome);
                }
            },
            TestState {
                view: SettingsView::new(StoredSettings::default(), autostart()),
                outcomes: Vec::new(),
            },
        );
    harness.state_mut().view.section = Section::Export;
    harness.state_mut().view.settings.export.apply_beautify = true;
    harness.state_mut().view.settings.export.use_filename_template = true;
    harness.run();

    assert!(
        harness
            .query_by_label(&i18n::t("settings.export.beautify_preview"))
            .is_some(),
        "export section must display the live beautify thumbnail preview"
    );
    assert!(
        harness
            .query_by_label_contains(".png")
            .is_some(),
        "filename template live example should be visible"
    );

    // 切换美化预设后更新设置快照。
    harness
        .get_by_label(&i18n::t("settings.export.preset.ocean"))
        .click();
    harness.run();
    assert_eq!(harness.state().view.settings.export.beautify.preset, "ocean");
    harness.check_accessibility();
}

#[test]
fn general_section_renders_live_appearance_preview_and_all_accents() {
    let mut harness = harness();
    harness.state_mut().view.section = Section::General;
    harness.run();

    let system = crate::ui::theme::ThemeMode::System.label();
    for accent in crate::ui::theme::Accent::ALL {
        harness.get_by_label(&accent.label()).click();
        harness.run();
        assert_eq!(harness.state().view.settings.accent, accent.setting());
        let expected_preview = format!("{system} · {}", accent.label());
        assert!(
            harness.query_by_label(&expected_preview).is_some(),
            "appearance preview should reflect active accent {:?}",
            accent
        );
    }
    harness.check_accessibility();
}

#[test]
fn shortcuts_section_resets_modified_hotkeys_to_defaults() {
    let mut harness = harness();
    harness.state_mut().view.section = Section::Shortcuts;
    harness.state_mut().view.settings.hotkeys.region = "Ctrl+Alt+Z".into();
    harness.run();

    harness
        .get_by_label(&i18n::t("settings.hotkeys.reset"))
        .click();
    harness.run();

    assert_eq!(
        harness.state().view.settings.hotkeys,
        crate::hotkeys::Hotkeys::default()
    );
    let saved = last_save(harness.state()).expect("reset should request save");
    assert_eq!(saved.hotkeys, crate::hotkeys::Hotkeys::default());
}

#[test]
fn embedded_settings_hides_standalone_close_and_navigates_sections_via_pills() {
    let mut harness = Harness::builder()
        .with_size(egui::vec2(860.0, 620.0))
        .with_context_setup(|context| context.set_fonts(test_fonts()))
        .build_ui_state(
            |ui, state: &mut TestState| {
                egui::CentralPanel::default().show(ui, |ui| {
                    let outcome = settings_content_ui(ui, &mut state.view, true);
                    if !outcome.is_empty() {
                        state.outcomes.push(outcome);
                    }
                });
            },
            TestState {
                view: SettingsView::new(StoredSettings::default(), autostart()),
                outcomes: Vec::new(),
            },
        );
    harness.run();

    assert!(
        harness.query_by_label(&i18n::t("settings.close")).is_none(),
        "embedded settings must not render standalone close button"
    );
    harness
        .get_by_label(&i18n::t("settings.group.export"))
        .click();
    harness.run();
    assert_eq!(harness.state().view.section, Section::Export);

    harness.key_press(Key::Escape);
    harness.run();
    assert!(
        !harness.state().outcomes.contains(&SettingsOutcome::Close),
        "Escape in embedded settings must not close host window"
    );
    harness.check_accessibility();
}

#[test]
fn export_beautify_removes_disabled_badge_and_stays_clean_across_sizes() {
    for size in [egui::vec2(960.0, 640.0), egui::vec2(720.0, 520.0)] {
        let mut harness = Harness::builder()
            .with_size(size)
            .with_context_setup(|context| context.set_fonts(test_fonts()))
            .build_ui_state(
                |ui, state: &mut TestState| {
                    let outcome = settings_ui(ui, &mut state.view);
                    if !outcome.is_empty() {
                        state.outcomes.push(outcome);
                    }
                },
                TestState {
                    view: SettingsView::new(StoredSettings::default(), autostart()),
                    outcomes: Vec::new(),
                },
            );
        harness.state_mut().view.section = Section::Export;
        harness.state_mut().view.settings.export.apply_beautify = false;
        harness.run();

        assert!(
            harness
                .query_by_label(&i18n::t("settings.export.beautify_disabled"))
                .is_none(),
            "beautify_disabled badge should be removed at {size:?}"
        );
        assert!(
            harness
                .query_by_label(&i18n::t("settings.export.beautify_hint"))
                .is_none(),
            "beautify_hint should be moved to tooltip instead of permanent paragraph at {size:?}"
        );

        let title_rect = harness
            .get_by_label(&i18n::t("settings.export.beautify_title"))
            .rect();
        let apply_rect = harness
            .get_by_label(&i18n::t("settings.export.apply_label"))
            .rect();
        assert!(
            !title_rect.intersects(apply_rect),
            "beautify title {title_rect:?} must not overlap apply row {apply_rect:?} at {size:?}"
        );
        harness.check_accessibility();
    }
}

#[test]
fn about_quit_and_region_tools_hint_do_not_overlap_right_buttons_when_narrow() {
    // 1. About quit row in narrow embedded width with armed confirm button.
    let mut about_harness = Harness::builder()
        .with_size(egui::vec2(540.0, 520.0))
        .with_context_setup(|context| context.set_fonts(test_fonts()))
        .build_ui_state(
            |ui, state: &mut TestState| {
                egui::CentralPanel::default().show(ui, |ui| {
                    let outcome = settings_content_ui(ui, &mut state.view, true);
                    if !outcome.is_empty() {
                        state.outcomes.push(outcome);
                    }
                });
            },
            TestState {
                view: SettingsView::new(StoredSettings::default(), autostart()),
                outcomes: Vec::new(),
            },
        );
    about_harness.state_mut().view.section = Section::About;
    about_harness.run();
    about_harness
        .get_by_label(&i18n::t("settings.about.quit_button"))
        .click();
    about_harness.run();

    let quit_hint_rect = about_harness
        .get_by_label(&i18n::t("settings.about.quit_hint"))
        .rect();
    let quit_confirm_rect = about_harness
        .get_by_label(&i18n::t("settings.about.quit_confirm"))
        .rect();
    assert!(
        !quit_hint_rect.intersects(quit_confirm_rect),
        "quit hint {quit_hint_rect:?} must not overlap confirm button {quit_confirm_rect:?}"
    );

    // 2. Capture region_tools footer in narrow width with reset button visible.
    let mut capture_harness = Harness::builder()
        .with_size(egui::vec2(540.0, 620.0))
        .with_context_setup(|context| context.set_fonts(test_fonts()))
        .build_ui_state(
            |ui, state: &mut TestState| {
                egui::CentralPanel::default().show(ui, |ui| {
                    let outcome = settings_content_ui(ui, &mut state.view, true);
                    if !outcome.is_empty() {
                        state.outcomes.push(outcome);
                    }
                });
            },
            TestState {
                view: SettingsView::new(StoredSettings::default(), autostart()),
                outcomes: Vec::new(),
            },
        );
    capture_harness.state_mut().view.section = Section::Capture;
    capture_harness.state_mut().view.settings.region_tools.arrow = false;
    capture_harness.run();

    let tools_hint_rect = capture_harness
        .get_by_label(&i18n::t("settings.region_tools.hint"))
        .rect();
    let reset_rect = capture_harness
        .get_by_label(&i18n::t("settings.region_tools.reset"))
        .rect();
    assert!(
        !tools_hint_rect.intersects(reset_rect),
        "region tools hint {tools_hint_rect:?} must not overlap reset button {reset_rect:?}"
    );
}

#[test]
fn clicking_filename_template_token_chip_persists_template_immediately() {
    let mut harness = Harness::builder()
        .with_size(egui::vec2(960.0, 1600.0))
        .with_context_setup(|context| context.set_fonts(test_fonts()))
        .build_ui_state(
            |ui, state: &mut TestState| {
                let outcome = settings_ui(ui, &mut state.view);
                if !outcome.is_empty() {
                    state.outcomes.push(outcome);
                }
            },
            TestState {
                view: SettingsView::new(StoredSettings::default(), autostart()),
                outcomes: Vec::new(),
            },
        );
    harness.state_mut().view.section = Section::Export;
    harness.state_mut().view.settings.export.use_filename_template = true;
    harness.run();

    let before = harness
        .state()
        .view
        .settings
        .export
        .filename_template
        .clone();
    harness.get_by_label("{mode}").click();
    harness.run();

    let after = harness
        .state()
        .view
        .settings
        .export
        .filename_template
        .clone();
    assert_ne!(before, after, "clicking token chip should update template");
    assert!(after.contains("{mode}"));
    let saved = last_save(harness.state()).expect("token chip click must emit SettingsCommand::Save");
    assert_eq!(saved.export.filename_template, after);
}

#[test]
fn about_card_visibility_requires_empty_search_query() {
    let mut view = SettingsView::new(StoredSettings::default(), autostart());
    assert!(!view.is_about_card_visible());

    view.section = Section::About;
    assert!(view.is_about_card_visible());

    view.search = "   ".into();
    assert!(view.is_about_card_visible());

    view.search = "hotkey".into();
    assert!(
        !view.is_about_card_visible(),
        "active search query can filter out About update card"
    );

    view.search.clear();
    assert!(view.is_about_card_visible());
}

#[test]
fn window_shadow_toggle_is_visible_searchable_and_persists() {
    let mut harness = harness();
    harness.state_mut().view.section = Section::Capture;
    harness.run();
    assert!(harness.state().view.settings.capture.window_shadow);

    let label = i18n::t("settings.capture.window_shadow_label");
    harness.get_by_label(&label).click();
    harness.run();

    assert!(!harness.state().view.settings.capture.window_shadow);
    let saved = last_save(harness.state()).expect("toggling window shadow must save");
    assert!(!saved.capture.window_shadow);

    // 切到其他分组也可通过搜索定位到窗口阴影开关。
    harness.state_mut().view.section = Section::About;
    harness.run();
    let search = i18n::t("settings.search.placeholder");
    let input = harness.get_by_label(&search);
    input.click();
    input.type_text(&label);
    harness.run();
    assert!(harness.query_by_label(&label).is_some());
}

#[test]
fn sync_refreshes_draft_inputs_and_clears_stale_errors() {
    let mut view = SettingsView::new(StoredSettings::default(), autostart());
    view.delay_draft = "999".into();
    view.delay_error = Some("invalid".into());
    view.history_draft = "1".into();
    view.history_error = Some("invalid".into());
    view.template_draft = "old_{date}".into();

    let mut updated = StoredSettings::default();
    updated.capture.delay_seconds = 5;
    updated.history.limit = 80;
    updated.export.filename_template = "shot_{mode}".into();
    view.sync(&updated);

    assert_eq!(view.delay_draft, "5");
    assert!(view.delay_error.is_none());
    assert_eq!(view.history_draft, "80");
    assert!(view.history_error.is_none());
    assert_eq!(view.template_draft, "shot_{mode}");
}

#[test]
fn native_hotkey_passthrough_records_super_print_screen_insert_and_f13() {
    let mut view = SettingsView::new(StoredSettings::default(), autostart());

    view.recording = Some(HotkeySlot::RepeatLastRegion);
    assert!(view.is_recording_hotkey());
    assert!(view.handle_native_hotkey_input(super::NativeModifiers::default(), "PrintScreen"));
    assert_eq!(view.settings.hotkeys.repeat_last_region(), "PrintScreen");
    assert!(view.hotkey_errors.repeat_last_region.is_none());
    assert!(!view.is_recording_hotkey());

    view.recording = Some(HotkeySlot::DirectOcr);
    assert!(view.handle_native_hotkey_input(
        super::NativeModifiers {
            super_key: true,
            ..Default::default()
        },
        "PrintScreen",
    ));
    assert_eq!(view.settings.hotkeys.direct_ocr(), "Super+PrintScreen");
    assert!(view.hotkey_errors.direct_ocr.is_none());

    view.recording = Some(HotkeySlot::LongCapture);
    assert!(view.handle_native_hotkey_input(
        super::NativeModifiers {
            ctrl: true,
            ..Default::default()
        },
        "Insert",
    ));
    assert_eq!(view.settings.hotkeys.long_capture(), "Ctrl+Insert");
    assert!(view.hotkey_errors.long_capture.is_none());

    view.recording = Some(HotkeySlot::TogglePins);
    assert!(view.handle_native_hotkey_input(
        super::NativeModifiers {
            alt: true,
            ..Default::default()
        },
        "F13",
    ));
    assert_eq!(view.settings.hotkeys.toggle_pins(), "Alt+F13");
    assert!(view.hotkey_errors.toggle_pins.is_none());

    // Esc 取消录制不修改热键。
    view.recording = Some(HotkeySlot::Recording);
    assert!(view.handle_native_hotkey_input(super::NativeModifiers::default(), "Esc"));
    assert!(!view.is_recording_hotkey());
    assert!(view.settings.hotkeys.recording().is_empty());
}

#[test]
fn native_super_modifier_survives_settings_ui_render_frame() {
    let mut harness = harness();
    harness.state_mut().view.section = Section::Shortcuts;
    harness.run();

    // 进入录制态后，runtime.rs 通过 ModifiersChanged 注入原生 Super 修饰键。
    harness
        .state_mut()
        .view
        .start_recording(HotkeySlot::DirectOcr);
    harness
        .state_mut()
        .view
        .update_native_modifiers(super::NativeModifiers {
            super_key: true,
            ..Default::default()
        });
    harness.run();

    let super_hint = i18n::tp("settings.hotkey.recording_partial", &[("keys", "Super")]);
    assert_eq!(harness.state().view.held, vec!["Super".to_string()]);
    assert!(
        harness.query_by_label(&super_hint).is_some(),
        "Super modifier prompt must stay visible after settings_ui runs capture_hotkey"
    );

    // 叠加 Ctrl+Super 时同步更新实时提示。
    harness
        .state_mut()
        .view
        .update_native_modifiers(super::NativeModifiers {
            ctrl: true,
            super_key: true,
            ..Default::default()
        });
    harness.run();
    let ctrl_super_hint = i18n::tp(
        "settings.hotkey.recording_partial",
        &[("keys", "Ctrl+Super")],
    );
    assert!(harness.query_by_label(&ctrl_super_hint).is_some());

    // 松开所有修饰键后回到基础录制提示。
    harness
        .state_mut()
        .view
        .update_native_modifiers(super::NativeModifiers::default());
    harness.run();
    assert!(harness.state().view.held.is_empty());
    assert!(harness
        .query_by_label(&i18n::t("settings.hotkey.recording"))
        .is_some());

    // 完成录制后清空原生修饰键缓存，确保后续无原生注入路径仍可用。
    assert!(harness.state_mut().view.handle_native_hotkey_input(
        super::NativeModifiers {
            super_key: true,
            ..Default::default()
        },
        "PrintScreen",
    ));
    assert!(harness.state().view.native_modifiers.is_none());
    assert_eq!(
        harness.state().view.settings.hotkeys.direct_ocr(),
        "Super+PrintScreen"
    );
}

#[test]
fn export_defaults_directory_format_and_quality_controls_work() {
    let mut harness = Harness::builder()
        .with_size(egui::vec2(960.0, 1400.0))
        .with_context_setup(|context| context.set_fonts(test_fonts()))
        .build_ui_state(
            |ui, state: &mut TestState| {
                let outcome = settings_ui(ui, &mut state.view);
                if !outcome.is_empty() {
                    state.outcomes.push(outcome);
                }
            },
            TestState {
                view: SettingsView::new(StoredSettings::default(), autostart()),
                outcomes: Vec::new(),
            },
        );
    harness.state_mut().view.section = Section::Export;
    harness.state_mut().view.settings.export.save_dir = Some("C:/Captures".into());
    harness.state_mut().view.settings.export.last_dir = Some("C:/LastSaved".into());
    harness.run();

    harness
        .get_by_label(&i18n::t("settings.export.dir_choose"))
        .click();
    harness
        .get_by_label(&i18n::t("settings.export.dir_open"))
        .click();
    harness.run();
    assert!(all_commands(harness.state()).contains(&SettingsCommand::PickExportDirectory));
    assert!(all_commands(harness.state()).contains(&SettingsCommand::OpenExportDirectory));

    harness
        .get_by_label(&i18n::t("settings.export.dir_clear"))
        .click();
    harness.run();
    assert!(harness.state().view.settings.export.save_dir.is_none());
    assert!(harness.state().view.settings.export.last_dir.is_none());

    harness.get_by_label("WebP").click();
    harness
        .get_by_label(&i18n::t("settings.export.quality.low"))
        .click();
    harness.run();

    let saved = last_save(harness.state()).expect("export changes should save");
    assert_eq!(
        saved.export.last_format,
        crate::settings::ExportFormat::Webp
    );
    assert_eq!(saved.export.quality, crate::settings::ExportQuality::Low);
    harness.check_accessibility();
}

#[test]
fn capture_annotation_defaults_and_tray_left_click_persist() {
    let mut harness = Harness::builder()
        .with_size(egui::vec2(960.0, 1100.0))
        .with_context_setup(|context| context.set_fonts(test_fonts()))
        .build_ui_state(
            |ui, state: &mut TestState| {
                let outcome = settings_ui(ui, &mut state.view);
                if !outcome.is_empty() {
                    state.outcomes.push(outcome);
                }
            },
            TestState {
                view: SettingsView::new(StoredSettings::default(), autostart()),
                outcomes: Vec::new(),
            },
        );
    harness.state_mut().view.section = Section::Capture;
    harness.run();

    harness.get_by_label("#2563eb").click();
    harness.get_by_label("5 px").click();
    harness.get_by_label("32 px").click();
    harness.run();

    let saved = last_save(harness.state()).expect("annotation defaults should save");
    assert_eq!(saved.annotation_defaults.color, "#2563eb");
    assert_eq!(saved.annotation_defaults.width, Some(5.0));
    assert_eq!(saved.annotation_defaults.text_size, Some(32.0));
    harness.check_accessibility();

    #[cfg(not(target_os = "linux"))]
    {
        harness.state_mut().view.section = Section::General;
        harness.run();
        harness
            .get_by_label(&i18n::t("settings.tray_left_click.region"))
            .click();
        harness.run();
        let saved = last_save(harness.state()).expect("tray left click should save");
        assert_eq!(
            saved.tray_left_click,
            crate::settings::TrayLeftClickAction::Region
        );
    }
}

#[test]
fn direct_ocr_mode_and_number_start_persist_from_capture_section() {
    let mut harness = Harness::builder()
        .with_size(egui::vec2(960.0, 1280.0))
        .with_context_setup(|context| context.set_fonts(test_fonts()))
        .build_ui_state(
            |ui, state: &mut TestState| {
                let outcome = settings_ui(ui, &mut state.view);
                if !outcome.is_empty() {
                    state.outcomes.push(outcome);
                }
            },
            TestState {
                view: SettingsView::new(StoredSettings::default(), autostart()),
                outcomes: Vec::new(),
            },
        );
    harness.state_mut().view.section = Section::Capture;
    harness.run();

    harness
        .get_by_label(&i18n::t("settings.capture.direct_ocr_mode.silent_copy"))
        .click();
    harness.run();
    assert_eq!(
        harness.state().view.settings.capture.direct_ocr_mode,
        crate::settings::DirectOcrMode::SilentCopy
    );

    let number_label = i18n::t("settings.annotation_defaults.number_start_label");
    let input = harness.get_by_label(&number_label);
    input.click();
    input.type_text("5");
    harness.run();
    harness.key_press(Key::Enter);
    harness.run();
    let saved = last_save(harness.state()).expect("capture changes should save");
    assert_eq!(
        saved.capture.direct_ocr_mode,
        crate::settings::DirectOcrMode::SilentCopy
    );
    assert!(saved.annotation_defaults.number_start >= 1);
    harness.check_accessibility();
}

#[test]
fn history_storage_governance_and_config_backup_reset_emit_commands() {
    let mut harness = Harness::builder()
        .with_size(egui::vec2(960.0, 1280.0))
        .with_context_setup(|context| context.set_fonts(test_fonts()))
        .build_ui_state(
            |ui, state: &mut TestState| {
                let outcome = settings_ui(ui, &mut state.view);
                if !outcome.is_empty() {
                    state.outcomes.push(outcome);
                }
            },
            TestState {
                view: SettingsView::new(StoredSettings::default(), autostart()),
                outcomes: Vec::new(),
            },
        );
    harness.state_mut().view.section = Section::History;
    harness.state_mut().view.set_history_disk_stats(crate::history::HistoryDiskStats {
        total_bytes: 2_097_152,
        entry_count: 10,
        indexed_count: 6,
        orphan_files: 2,
        orphan_bytes: 1024,
    });
    harness.run();

    harness
        .get_by_label(&i18n::t("settings.history.cleanup_orphans"))
        .click();
    harness
        .get_by_label(&i18n::t("settings.history.rebuild_ocr"))
        .click();
    harness
        .get_by_label(&i18n::t("settings.history.clear_ocr"))
        .click();
    harness.run();
    let cmds = all_commands(harness.state());
    assert!(cmds.contains(&SettingsCommand::CleanupHistoryOrphans));
    assert!(cmds.contains(&SettingsCommand::RebuildHistoryOcrIndex));
    assert!(cmds.contains(&SettingsCommand::ClearHistoryOcrIndex));

    harness.state_mut().outcomes.clear();
    harness.state_mut().view.section = Section::General;
    harness.state_mut().view.search = i18n::t("settings.config.title");
    harness.run();
    harness
        .get_by_label(&i18n::t("settings.config.export_button"))
        .click();
    harness
        .get_by_label(&i18n::t("settings.config.import_button"))
        .click();
    // 恢复默认需二次确认，首次点击仅展开确认栏不立即重置。
    harness
        .get_by_label(&i18n::t("settings.config.reset_button"))
        .click();
    harness.run();
    assert!(harness.state().view.confirming_reset_defaults);
    assert!(!all_commands(harness.state()).contains(&SettingsCommand::ResetDefaults));

    harness
        .get_by_label(&i18n::t("settings.config.reset_confirm"))
        .click();
    harness.run();
    let cmds = all_commands(harness.state());
    assert!(cmds.contains(&SettingsCommand::ExportSettings));
    assert!(cmds.contains(&SettingsCommand::ImportSettings));
    assert!(cmds.contains(&SettingsCommand::ResetDefaults));
}

#[test]
fn region_tools_can_toggle_quick_save_and_configure_save_location() {
    let mut harness = Harness::builder()
        .with_size(egui::vec2(960.0, 1600.0))
        .with_context_setup(|context| context.set_fonts(test_fonts()))
        .build_ui_state(
            |ui, state: &mut TestState| {
                let outcome = settings_ui(ui, &mut state.view);
                if !outcome.is_empty() {
                    state.outcomes.push(outcome);
                }
            },
            TestState {
                view: SettingsView::new(StoredSettings::default(), autostart()),
                outcomes: Vec::new(),
            },
        );
    harness.state_mut().view.section = Section::Capture;
    harness.run();

    assert!(harness.state().view.settings.region_tools.quick_save);
    harness
        .get_by_label(&i18n::t("settings.region_tools.quick_save_dir_choose"))
        .click();
    harness
        .get_by_label(&i18n::t("settings.export.dir_open"))
        .click();
    harness.run();
    let cmds = all_commands(harness.state());
    assert!(cmds.contains(&SettingsCommand::PickExportDirectory));
    assert!(cmds.contains(&SettingsCommand::OpenExportDirectory));

    // 在选区工具中关闭「快速保存」并持久化。
    harness
        .get_by_label(&i18n::t("selection.action.quick_save"))
        .click();
    harness.run();
    let saved = last_save(harness.state()).expect("toggling quick_save should save");
    assert!(!saved.region_tools.quick_save);
    assert!(harness
        .query_by_label(&i18n::t("settings.region_tools.quick_save_dir_choose"))
        .is_none());
    harness.check_accessibility();
}

#[test]
fn search_result_can_open_its_section_without_saving() {
    let mut harness = harness();
    harness.state_mut().view.section = Section::About;
    harness.state_mut().view.search = i18n::t("settings.capture.delay_label");
    harness.run();
    let open = i18n::tp(
        "settings.search.open_section",
        &[("section", &Section::Capture.label())],
    );
    harness.get_by_label(&open).click();
    harness.run();
    assert_eq!(harness.state().view.section, Section::Capture);
    assert!(harness.state().view.search.is_empty());
    assert!(last_save(harness.state()).is_none());
}

#[test]
fn settings_simplification_removes_sidebar_footer_leads_and_decorative_badges() {
    let mut harness = Harness::builder()
        .with_size(egui::vec2(960.0, 900.0))
        .with_context_setup(|context| context.set_fonts(test_fonts()))
        .build_ui_state(
            |ui, state: &mut TestState| {
                let outcome = settings_ui(ui, &mut state.view);
                if !outcome.is_empty() {
                    state.outcomes.push(outcome);
                }
            },
            TestState {
                view: SettingsView::new(StoredSettings::default(), autostart()),
                outcomes: Vec::new(),
            },
        );

    let version_text = format!("v{}", crate::updates::current_version());

    // 1. Capture: 独立侧栏无底部状态与版本号，主区无页首导语，无选区工具计数角标。
    harness.state_mut().view.section = Section::Capture;
    harness.run();
    assert!(
        harness
            .query_by_label(&i18n::t("settings.nav.footer_status"))
            .is_none(),
        "sidebar footer status must be removed"
    );
    assert!(
        harness.query_by_label(&version_text).is_none(),
        "sidebar footer version must be removed"
    );
    assert!(
        harness
            .query_by_label(&i18n::t(Section::Capture.lead_key()))
            .is_none(),
        "non-search section lead copy must be removed"
    );
    assert!(
        harness
            .query_by_label_contains(&i18n::tp(
                "settings.region_tools.count",
                &[("enabled", "15"), ("total", "15")],
            ))
            .is_none(),
        "region_tools count badge must be removed"
    );

    // 2. General / Export: 页首导语移除。
    for section in [Section::Export, Section::General, Section::Recording] {
        harness.state_mut().view.section = section;
        harness.run();
        assert!(
            harness
                .query_by_label(&i18n::t(section.lead_key()))
                .is_none(),
            "{section:?} lead copy must be removed"
        );
    }

    // 3. About: 版本号仅呈现一次，不重复展示带框角标。
    harness.state_mut().view.section = Section::About;
    harness.run();
    let version_matches: Vec<_> = harness.query_all_by_label(&version_text).collect();
    assert_eq!(
        version_matches.len(),
        1,
        "About section must show version once without duplicate badge"
    );
    harness.check_accessibility();
}

#[test]
fn cross_section_search_recalls_tooltip_hints_and_recording_overlay_keys() {
    // 1. Recording row_keys 补全 cursor / clicks / keystrokes 三个键。
    let recording_keys = super::row_keys(Section::Recording);
    for expected in [
        (
            "settings.recording.cursor_label",
            "settings.recording.cursor_hint",
        ),
        (
            "settings.recording.clicks_label",
            "settings.recording.clicks_hint",
        ),
        (
            "settings.recording.keystrokes_label",
            "settings.recording.keystrokes_hint",
        ),
    ] {
        assert!(
            recording_keys.contains(&expected),
            "Section::Recording row_keys missing {expected:?}"
        );
        // 核实双语词条均存在。
        for key in [expected.0, expected.1] {
            assert!(!i18n::tr(i18n::Language::ZhCn, key).is_empty(), "{key}");
            assert!(!i18n::tr(i18n::Language::En, key).is_empty(), "{key}");
        }
    }

    // 2. 从 About 跨分类搜 Recording 新增的 3 项，以及已转入 tooltip 的 hint 关键词，均可完整召回。
    let mut harness = harness();
    harness.state_mut().view.section = Section::About;

    for (query, expected_label) in [
        (
            i18n::t("settings.recording.cursor_label"),
            i18n::t("settings.recording.cursor_label"),
        ),
        (
            i18n::t("settings.recording.clicks_label"),
            i18n::t("settings.recording.clicks_label"),
        ),
        (
            i18n::t("settings.recording.keystrokes_hint"),
            i18n::t("settings.recording.keystrokes_label"),
        ),
        (
            i18n::t("settings.capture.window_shadow_hint"),
            i18n::t("settings.capture.window_shadow_label"),
        ),
    ] {
        harness.state_mut().view.search = query;
        harness.run();
        assert!(
            harness.query_by_label(&expected_label).is_some(),
            "cross-section search should recall '{expected_label}'"
        );
    }
}

#[test]
fn text_inputs_remain_visible_on_borderless_bg_and_all_sections_pass_narrow_accessibility() {
    use crate::ui::theme::{Accent, Palette, Theme, ThemeMode};

    fn collect_rect_shapes(
        shapes: &[egui::epaint::ClippedShape],
        out: &mut Vec<egui::epaint::RectShape>,
    ) {
        for clipped in shapes {
            match &clipped.shape {
                egui::Shape::Rect(rect) => out.push(rect.clone()),
                egui::Shape::Vec(nested) => {
                    for shape in nested {
                        if let egui::Shape::Rect(rect) = shape {
                            out.push(rect.clone());
                        }
                    }
                }
                _ => {}
            }
        }
    }

    for dark in [false, true] {
        let palette = Palette::new(Accent::Cobalt, dark);
        let mut theme_applied = false;
        let mut harness = Harness::builder()
            .with_size(egui::vec2(540.0, 620.0))
            .with_context_setup(|context| context.set_fonts(test_fonts()))
            .build_ui_state(
                move |ui, state: &mut TestState| {
                    if !theme_applied {
                        Theme::with(
                            if dark {
                                ThemeMode::Dark
                            } else {
                                ThemeMode::Light
                            },
                            Accent::Cobalt,
                        )
                        .apply(ui.ctx(), dark);
                        theme_applied = true;
                    }
                    let outcome = settings_ui(ui, &mut state.view);
                    if !outcome.is_empty() {
                        state.outcomes.push(outcome);
                    }
                },
                TestState {
                    view: SettingsView::new(StoredSettings::default(), autostart()),
                    outcomes: Vec::new(),
                },
            );

        // 1. 所有 7 分类在窄窗与明暗主题下无障碍通过。
        for section in Section::ALL {
            harness.state_mut().view.section = section;
            harness.run();
            harness.check_accessibility();
        }

        // 2. 静止态 TextEdit 在去框化的 palette.bg 上仍具独立 card 底色与柔和边界，避免隐形。
        harness.state_mut().view.section = Section::History;
        harness.run();
        let limit_rect = harness
            .get_by_role_and_label(
                egui::accesskit::Role::TextInput,
                &i18n::t("settings.history.limit_label"),
            )
            .rect();
        let mut rects = Vec::new();
        collect_rect_shapes(&harness.output().shapes, &mut rects);
        assert!(
            rects.iter().any(|shape| {
                shape.rect.intersects(limit_rect)
                    && (shape.rect.width() - limit_rect.width()).abs() <= 4.0
                    && (shape.rect.height() - limit_rect.height()).abs() <= 4.0
                    && shape.fill == palette.card
                    && shape.stroke.width > 0.0
            }),
            "unfocused TextEdit on palette.bg (dark={dark}) must paint distinct card surface and subtle border"
        );
    }
}
