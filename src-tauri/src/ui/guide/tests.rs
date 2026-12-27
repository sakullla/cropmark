//! `egui_kittest` 覆盖：轻渐变头区、实时热键、无框 3 步指引、去冗余功能卡、日志与关闭语义、嵌入模式。

use egui::Key;
use egui_kittest::{kittest::Queryable, Harness};

use crate::i18n;
use crate::settings::StoredSettings;

use super::{guide_content_ui, guide_ui, GuideOutcome, GuideView};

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
        .with_size(egui::vec2(820.0, 640.0))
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
fn guide_exposes_minimal_quickstart_without_redundant_feature_cards_and_passes_accessibility() {
    for dark in [false, true] {
        let mut theme_applied = false;
        let mut harness = Harness::builder()
            .with_size(egui::vec2(820.0, 640.0))
            .with_context_setup(|context| context.set_fonts(test_fonts()))
            .build_ui_state(
                move |ui, state: &mut TestState| {
                    if !theme_applied {
                        crate::ui::theme::Theme::with(
                            if dark {
                                crate::ui::theme::ThemeMode::Dark
                            } else {
                                crate::ui::theme::ThemeMode::Light
                            },
                            crate::ui::theme::Accent::Cobalt,
                        )
                        .apply(ui.ctx(), dark);
                        theme_applied = true;
                    }
                    let outcome = guide_ui(ui, &mut state.view);
                    if outcome != GuideOutcome::None {
                        state.outcomes.push(outcome);
                    }
                },
                TestState {
                    view: GuideView::new(StoredSettings::default()),
                    outcomes: Vec::new(),
                },
            );
        harness.run();
        harness.check_accessibility();

        for key in [
            "guide.offline_badge",
            "guide.headline",
            "guide.lead",
            "guide.start_capture",
            "guide.extract",
            "guide.quickstart.title",
            "guide.quickstart.step1.title",
            "guide.quickstart.step2.title",
            "guide.quickstart.step3.title",
            "guide.logs.button",
            "guide.done",
        ] {
            assert!(
                harness.query_by_label(&i18n::t(key)).is_some(),
                "missing guide element {key} (dark={dark})"
            );
        }

        // 冗余功能介绍卡已移除，首屏直达核心操作与三步指引。
        for removed in [
            "guide.feature.title",
            "guide.tray.title",
            "guide.ocr.title",
            "guide.history.title",
        ] {
            assert!(
                harness.query_by_label(&i18n::t(removed)).is_none(),
                "redundant feature card {removed} should be removed"
            );
        }

        // 首屏即可完整扫读：第 3 步指引位于底栏之上且无重叠。
        let step3 = harness
            .get_by_label(&i18n::t("guide.quickstart.step3.title"))
            .rect();
        let done = harness.get_by_label(&i18n::t("guide.done")).rect();
        assert!(
            step3.bottom() < done.top(),
            "step 3 ({step3:?}) should sit cleanly above footer ({done:?}) on first screen"
        );
    }
}

#[test]
fn guide_shows_current_hotkeys_and_updates_after_sync() {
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

    let mut updated = StoredSettings::default();
    updated.hotkeys.region = "Ctrl+Shift+X".into();
    harness.state_mut().view.sync(&updated);
    harness.run();
    let next = crate::ui::settings::display_accelerator("Ctrl+Shift+X");
    assert!(
        harness.query_by_label(&next).is_some(),
        "updated hotkey should reflect live in guide: {next}"
    );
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

#[test]
fn embedded_guide_hides_standalone_close_and_keeps_done_entry() {
    let mut harness = Harness::builder()
        .with_size(egui::vec2(820.0, 640.0))
        .with_context_setup(|context| context.set_fonts(test_fonts()))
        .build_ui_state(
            |ui, state: &mut TestState| {
                egui::CentralPanel::default().show(ui, |ui| {
                    let outcome = guide_content_ui(ui, &mut state.view, true);
                    if outcome != GuideOutcome::None {
                        state.outcomes.push(outcome);
                    }
                });
            },
            TestState {
                view: GuideView::new(StoredSettings::default()),
                outcomes: Vec::new(),
            },
        );
    harness.run();
    assert!(
        harness.query_by_label(&i18n::t("guide.close")).is_none(),
        "embedded guide must not render standalone close button"
    );
    harness.key_press(Key::Escape);
    harness.run();
    assert!(
        harness.state().outcomes.is_empty(),
        "Escape in embedded guide must not close host window"
    );

    harness.get_by_label(&i18n::t("guide.done")).click();
    harness.run();
    assert_eq!(harness.state().outcomes, vec![GuideOutcome::Close]);
    harness.check_accessibility();
}

#[test]
fn embedded_guide_wash_stays_within_allocated_region_below_parent_header() {
    let ctx = egui::Context::default();
    ctx.set_fonts(test_fonts());
    let mut view = GuideView::new(StoredSettings::default());
    let mut header_bottom = 0.0_f32;
    let mut embedded_top = 0.0_f32;

    let raw = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(820.0, 640.0),
        )),
        ..Default::default()
    };
    let mut output = ctx.run_ui(raw, |ui| {
        egui::CentralPanel::default().show(ui, |ui| {
            let (header_rect, _) =
                ui.allocate_exact_size(egui::vec2(ui.available_width(), 64.0), egui::Sense::hover());
            header_bottom = header_rect.bottom();
            ui.add_space(8.0);
            embedded_top = ui.cursor().top();
            guide_content_ui(ui, &mut view, true);
        });
    });

    assert!(embedded_top >= header_bottom);
    let mut mesh_count = 0usize;
    for clipped in &output.shapes {
        if let egui::epaint::Shape::Mesh(mesh) = &clipped.shape {
            mesh_count += 1;
            for vertex in &mesh.vertices {
                assert!(
                    vertex.pos.y >= embedded_top - 0.5,
                    "embedded guide wash vertex y={} painted above embedded_top={} (header_bottom={})",
                    vertex.pos.y,
                    embedded_top,
                    header_bottom
                );
            }
        }
    }
    output.textures_delta.clear();
    assert!(mesh_count > 0, "expected guide wash mesh to be painted");
}

#[test]
fn guide_launches_the_selected_mode_and_direct_ocr() {
    use crate::hotkeys::CaptureMode;
    let mut harness = build_harness();
    harness.run();
    for (key, expected) in [
        (
            "guide.start_capture",
            GuideOutcome::Capture(CaptureMode::Region),
        ),
        ("guide.extract", GuideOutcome::DirectOcr),
        (
            "settings.mode.window",
            GuideOutcome::Capture(CaptureMode::Window),
        ),
        (
            "settings.mode.fullscreen",
            GuideOutcome::Capture(CaptureMode::Fullscreen),
        ),
    ] {
        harness
            .get_by_role_and_label(egui::accesskit::Role::Button, &i18n::t(key))
            .click();
        harness.run();
        assert_eq!(harness.state_mut().outcomes.pop(), Some(expected), "{key}");
    }
}

#[test]
fn shortcut_cards_stay_below_the_welcome_panel() {
    let mut harness = build_harness();
    for width in [520.0, 720.0, 920.0] {
        harness.set_size(egui::vec2(width, 640.0));
        harness.run();
        let start = harness.get_by_label(&i18n::t("guide.start_capture")).rect();
        let card = harness
            .get_by_role_and_label(
                egui::accesskit::Role::Button,
                &i18n::t("settings.mode.region"),
            )
            .rect();
        assert!(
            card.top() > start.bottom() + 18.0,
            "{width}: {card:?} {start:?}"
        );
    }
}

#[test]
fn embedded_guide_keeps_footer_and_cards_inside_a_narrow_column() {
    let mut harness = Harness::builder()
        .with_context_setup(|context| context.set_fonts(test_fonts()))
        .build_ui_state(
            |ui, view: &mut GuideView| {
                guide_content_ui(ui, view, true);
            },
            GuideView::new(StoredSettings::default()),
        );
    for width in [540.0, 556.0, 564.0, 632.0] {
        harness.set_size(egui::vec2(width, 484.0));
        harness.run();
        let done = harness.get_by_label(&i18n::t("guide.done")).rect();
        let last_card = harness
            .get_by_role_and_label(
                egui::accesskit::Role::Button,
                &i18n::t("settings.mode.fullscreen"),
            )
            .rect();
        assert!(last_card.right() <= width + 1.0, "{width}: {last_card:?}");
        assert!(done.right() <= width, "{width}: {done:?}");
    }
}
