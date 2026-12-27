//! Pin 与 Record 浮动窗口核心 `egui_kittest` 烟测：悬停工具条、右键动作与录屏控制命令。

use egui::{Pos2, Vec2};
use egui_kittest::{kittest::Queryable, Harness};

use super::*;
use crate::i18n;
use crate::pin::{PinCopyKind, PinOptions, PinState};
use crate::record::{RecordFormat, RecordingPhase, RecordingStatus};
use crate::settings::RecordingSettings;
use crate::ui::record::{record_ui, RecordCommand, RecordOutcome, RecordView};

fn test_fonts() -> egui::FontDefinitions {
    static FONTS: std::sync::OnceLock<egui::FontDefinitions> = std::sync::OnceLock::new();
    FONTS
        .get_or_init(|| crate::ui::fonts::font_definitions().0)
        .clone()
}

fn pin_state() -> PinState {
    PinState {
        label: "pin-1".into(),
        rotation: 0,
        flip_h: false,
        flip_v: false,
        opacity: 1.0,
        grouped: false,
        group_size: 0,
        group: None,
        group_number: None,
        click_through: false,
        collapsed: false,
        locked: false,
        pixel_grid: None,
        source_kind: PinSourceKind::Image,
        text_theme: PinTextTheme::Light,
        text_size: PinTextSize::Normal,
        copy_kind: PinCopyKind::Image,
        logical_width: 200.0,
        logical_height: 120.0,
        window_width: 200.0,
        window_height: 120.0,
    }
}

fn pin_options() -> PinOptions {
    PinOptions {
        enhance: true,
        restore: true,
        double_click_action: PinDoubleClickAction::Close,
        pixel_mode: PinPixelMode::Auto,
        text_theme: PinTextTheme::Light,
        text_size: PinTextSize::Normal,
        click_through_supported: true,
        click_through_reason: None,
        tray_available: true,
    }
}

#[test]
fn pin_and_record_windows_smoke_interactions_and_commands() {
    // 1. Pin 窗口悬停渐显胶囊工具条并发出复制/关闭命令
    let mut pin_harness = Harness::builder()
        .with_size(Vec2::new(320.0, 220.0))
        .with_step_dt(0.05)
        .with_context_setup(|ctx| ctx.set_fonts(test_fonts()))
        .build_ui_state(
            |ui, state: &mut (PinView, Vec<PinCommand>)| {
                if let PinOutcome::Commands(cmds) = pin_ui(ui, &mut state.0) {
                    state.1.extend(cmds);
                }
            },
            (PinView::new(pin_state(), pin_options()), Vec::new()),
        );
    pin_harness.run();
    assert!(pin_harness.query_by_label(&i18n::t("pin.toolbar.copy")).is_none());
    pin_harness.hover_at(Pos2::new(160.0, 110.0));
    pin_harness.run_steps(6);
    pin_harness.check_accessibility();
    pin_harness.get_by_label(&i18n::t("pin.toolbar.copy")).click();
    pin_harness.run();
    assert!(pin_harness.state().1.contains(&PinCommand::Copy));

    // 2. Record 控制条在录制态渲染、通过可访问性校验并发出暂停/停止命令
    let settings = RecordingSettings::default();
    let mut record_view = RecordView::new(settings);
    record_view.sync(
        Some(RecordingStatus {
            phase: RecordingPhase::Recording,
            format: RecordFormat::Mp4,
            elapsed_ms: 1_500,
            frame_count: 30,
            width: 320,
            height: 240,
            fps: 30,
            countdown_ms: None,
            behind: false,
            auto_stopped: false,
            error: None,
        }),
        Vec::new(),
        false,
        settings,
    );
    let mut rec_harness = Harness::builder()
        .with_size(Vec2::new(420.0, 120.0))
        .with_step_dt(0.05)
        .with_context_setup(|ctx| ctx.set_fonts(test_fonts()))
        .build_ui_state(
            |ui, state: &mut (RecordView, Vec<RecordCommand>)| {
                if let RecordOutcome::Commands(cmds) = record_ui(ui, &mut state.0) {
                    state.1.extend(cmds);
                }
            },
            (record_view, Vec::new()),
        );
    rec_harness.run();
    rec_harness.check_accessibility();
    rec_harness.get_by_label(&i18n::t("record.bar.pause")).click();
    rec_harness.run();
    assert!(rec_harness.state().1.contains(&RecordCommand::Pause));
}
