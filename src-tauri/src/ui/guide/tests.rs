//! `egui_kittest` 覆盖：三步上手、功能说明、当前热键与关闭语义。

use egui::Key;
use egui_kittest::{kittest::Queryable, Harness};

use crate::i18n;
use crate::settings::StoredSettings;

use super::{guide_ui, GuideOutcome, GuideView};

struct TestState {
    view: GuideView,
    outcomes: Vec<GuideOutcome>,
}

fn test_fonts() -> egui::FontDefinitions {
    static FONTS: std::sync::OnceLock<egui::FontDefinitions> = std::sync::OnceLock::new();
    FONTS
        .get_or_init(|| crate::ui::fonts::font_definitions().0)
        .clone()
}

fn build_harness() -> Harness<'static, TestState> {
    Harness::builder()
        .with_context_setup(|context| context.set_fonts(test_fonts()))
        .build_ui_state(
            |ui, state: &mut TestState| {
                let outcome = guide_ui(ui, &mut state.view);
                if outcome != GuideOutcome::None {
                    state.outcomes.push(outcome);
                }
            },
            TestState {
                view: GuideView::new(StoredSettings::default()),
                outcomes: Vec::new(),
            },
        )
}

#[test]
fn guide_exposes_quickstart_features_and_accessibility() {
    let mut harness = build_harness();
    harness.run();
    harness.check_accessibility();
    for key in [
        "guide.quickstart.title",
        "guide.quickstart.step1.title",
        "guide.quickstart.step2.title",
        "guide.quickstart.step3.title",
        "guide.feature.title",
        "guide.tray.title",
        "guide.ocr.title",
        "guide.history.title",
        "guide.done",
    ] {
        assert!(
            harness.query_by_label(&i18n::t(key)).is_some(),
            "missing guide element {key}"
        );
    }
}

#[test]
fn guide_shows_current_hotkeys() {
    let mut harness = build_harness();
    harness.run();
    let default = StoredSettings::default();
    for key in ["region", "window", "fullscreen"] {
        let accelerator = crate::ui::settings::display_accelerator(match key {
            "region" => &default.hotkeys.region,
            "window" => &default.hotkeys.window,
            _ => &default.hotkeys.fullscreen,
        });
        assert!(
            harness.query_by_label(&accelerator).is_some(),
            "missing hotkey {key}: {accelerator}"
        );
    }
}

#[test]
fn close_button_and_escape_only_close_the_guide() {
    let mut harness = build_harness();
    harness.run();
    harness.get_by_label(&i18n::t("guide.done")).click();
    harness.run();
    assert_eq!(harness.state().outcomes, vec![GuideOutcome::Close]);

    let mut harness = build_harness();
    harness.run();
    harness.key_press(Key::Escape);
    harness.run();
    assert_eq!(harness.state().outcomes, vec![GuideOutcome::Close]);
}
