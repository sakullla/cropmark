//! Preview 原生窗口核心 `egui_kittest` 烟测：像素上传、动作按钮与可访问性。

use egui::Vec2;
use egui_kittest::{kittest::Queryable, Harness};

use super::*;
use crate::capture::buffer::{accept_buffer, Frame, RawBuffer};
use crate::i18n;
use crate::settings::StoredSettings;

fn sample_frame(width: u32, height: u32) -> Frame {
    let mut rgba = Vec::with_capacity((width * height * 4) as usize);
    for y in 0..height {
        for x in 0..width {
            let value = ((x + y) % 2 == 0) as u8 * 120 + 60;
            rgba.extend_from_slice(&[value, value, value, 255]);
        }
    }
    accept_buffer(RawBuffer::ready(width, height, rgba)).unwrap()
}

fn test_fonts() -> egui::FontDefinitions {
    static FONTS: std::sync::OnceLock<egui::FontDefinitions> = std::sync::OnceLock::new();
    FONTS
        .get_or_init(|| crate::ui::fonts::font_definitions().0)
        .clone()
}

#[test]
fn preview_window_smoke_upload_actions_tools_and_accessibility() {
    let settings = StoredSettings::default();
    let mut view = PreviewView::with_frame(&settings, sample_frame(200, 120), Vec::new());
    view.upload_pending(&egui::Context::default());
    assert_eq!(view.texture.as_ref().unwrap().resolution(), [200, 120]);
    assert!(!view.upload_pending);

    let mut harness = Harness::builder()
        .with_size(Vec2::new(1000.0, 640.0))
        .with_step_dt(0.05)
        .with_context_setup(|ctx| ctx.set_fonts(test_fonts()))
        .build_ui_state(
            |ui, state: &mut (PreviewView, Vec<PreviewCommand>)| {
                if let PreviewOutcome::Commands(cmds) = preview_ui(ui, &mut state.0) {
                    state.1.extend(cmds);
                }
            },
            (view, Vec::new()),
        );
    harness.run();
    harness.check_accessibility();

    for key in [
        "preview.action.copy",
        "preview.action.save",
        "preview.action.pin",
        "preview.action.crop",
        "preview.tool.arrow",
        "preview.tool.rect",
    ] {
        assert!(harness.query_by_label(&i18n::t(key)).is_some(), "missing {key}");
    }

    harness.get_by_label(&i18n::t("preview.action.copy")).click();
    harness.run();
    assert!(harness.state().1.contains(&PreviewCommand::Copy));

    harness.get_by_label(&i18n::t("preview.action.save")).click();
    harness.run();
    assert!(harness.state().1.contains(&PreviewCommand::Save));

    harness.get_by_label(&i18n::t("preview.action.rotate_right")).click();
    harness.run();
    assert!(harness.state().1.contains(&PreviewCommand::RotateRight));
}
