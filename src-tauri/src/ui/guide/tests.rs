//! `egui_kittest` 覆盖：3 步现代上手卡片、实时热键键帽、能力说明、日志与关闭语义、嵌入模式。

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
        "guide.logs.button",
        "guide.done",
    ] {
        assert!(
            harness.query_by_label(&i18n::t(key)).is_some(),
            "missing guide element {key}"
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
