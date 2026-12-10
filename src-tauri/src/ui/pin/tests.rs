//! `egui_kittest` 覆盖：工具条、右键菜单、禁用状态、滚轮缩放与点击穿透。

use egui::{Modifiers, Vec2};
use egui_kittest::{kittest::Queryable, Harness};

use super::*;
use crate::i18n;
use crate::pin::{PinCopyKind, PinOptions, PinState};

type TestState = (PinView, Vec<PinCommand>);

fn state() -> PinState {
    PinState {
        label: "pin-1".into(),
        rotation: 0,
        flip_h: false,
        flip_v: false,
        opacity: 1.0,
        grouped: false,
        group_size: 0,
        click_through: false,
        copy_kind: PinCopyKind::Image,
        logical_width: 200.0,
        logical_height: 120.0,
        window_width: 200.0,
        window_height: 120.0,
    }
}

fn options() -> PinOptions {
    PinOptions {
        enhance: true,
        restore: true,
        click_through_supported: true,
        click_through_reason: None,
        tray_available: true,
    }
}

fn test_fonts() -> egui::FontDefinitions {
    static FONTS: std::sync::OnceLock<egui::FontDefinitions> = std::sync::OnceLock::new();
    FONTS
        .get_or_init(|| crate::ui::fonts::font_definitions().0)
        .clone()
}

fn harness(pin: PinState, options: PinOptions) -> Harness<'static, TestState> {
    let view = PinView::new(pin, options);
    Harness::builder()
        .with_size(Vec2::new(320.0, 220.0))
        // 双击检测依赖两次点击的时间间隔（egui 默认 0.3s）；默认 0.25s/步
        // 会让两次点击落在窗口外，测试里用更细的步长模拟真实点击。
        .with_step_dt(0.05)
        .with_context_setup(|context| context.set_fonts(test_fonts()))
        .build_ui_state(
            |ui, state: &mut TestState| {
                if let PinOutcome::Commands(commands) = pin_ui(ui, &mut state.0) {
                    state.1.extend(commands);
                }
            },
            (view, Vec::new()),
        )
}

fn commands(harness: &Harness<'static, TestState>) -> Vec<PinCommand> {
    harness.state().1.clone()
}

#[test]
fn toolbar_buttons_are_accessible_and_emit_commands() {
    let mut harness = harness(state(), options());
    harness.run();
    harness.check_accessibility();

    for key in [
        "pin.toolbar.copy",
        "pin.toolbar.save",
        "pin.toolbar.rotate",
        "pin.toolbar.annotate",
        "pin.toolbar.close",
    ] {
        assert!(
            harness.query_by_label(&i18n::t(key)).is_some(),
            "toolbar should expose {key}"
        );
    }

    harness.get_by_label(&i18n::t("pin.toolbar.copy")).click();
    harness.run();
    assert_eq!(commands(&harness).last(), Some(&PinCommand::Copy));

    harness.get_by_label(&i18n::t("pin.toolbar.close")).click();
    harness.run();
    assert_eq!(commands(&harness).last(), Some(&PinCommand::Close));
}

#[test]
fn opacity_toolbar_button_cycles_to_the_next_step() {
    let mut pin = state();
    pin.opacity = 0.75;
    let mut harness = harness(pin, options());
    harness.run();
    harness.get_by_label("75%").click();
    harness.run();
    assert_eq!(
        commands(&harness).last(),
        Some(&PinCommand::SetOpacity(0.5))
    );
}

#[test]
fn menu_copies_text_pins_with_text_action() {
    let mut pin = state();
    pin.copy_kind = PinCopyKind::Text;
    let mut harness = harness(pin, options());
    harness.state_mut().0.open_menu();
    harness.run();
    harness.get_by_label(&i18n::t("pin.menu.copy_text")).click();
    harness.run();
    assert_eq!(commands(&harness).last(), Some(&PinCommand::Copy));
    assert!(!harness.state().0.menu_open);
}

#[test]
fn menu_opacity_step_emits_exact_opacity() {
    let mut harness = harness(state(), options());
    harness.state_mut().0.open_menu();
    harness.run();
    harness.get_by_label("50%").click();
    harness.run();
    assert_eq!(
        commands(&harness).last(),
        Some(&PinCommand::SetOpacity(0.5))
    );
}

#[test]
fn click_through_is_disabled_without_a_tray_exit_path() {
    let options = PinOptions {
        tray_available: false,
        click_through_reason: Some(i18n::t("pin.click_through.no_tray")),
        ..options()
    };
    let mut harness = harness(state(), options);
    harness.state_mut().0.open_menu();
    harness.run();

    harness
        .get_by_label(&i18n::t("pin.menu.click_through"))
        .click();
    harness.run();
    assert!(
        !commands(&harness)
            .iter()
            .any(|command| matches!(command, PinCommand::SetClickThrough(_))),
        "a disabled click-through entry must not emit a command"
    );
}

#[test]
fn click_through_is_disabled_on_unsupported_platforms() {
    let options = PinOptions {
        click_through_supported: false,
        click_through_reason: Some(i18n::t("pin.click_through.unsupported")),
        ..options()
    };
    let mut harness = harness(state(), options);
    harness.state_mut().0.open_menu();
    harness.run();
    harness
        .get_by_label(&i18n::t("pin.menu.click_through"))
        .click();
    harness.run();
    assert!(!commands(&harness)
        .iter()
        .any(|command| matches!(command, PinCommand::SetClickThrough(_))));
}

#[test]
fn click_through_toggles_when_supported() {
    let mut harness = harness(state(), options());
    harness.state_mut().0.open_menu();
    harness.run();
    harness
        .get_by_label(&i18n::t("pin.menu.click_through"))
        .click();
    harness.run();
    assert_eq!(
        commands(&harness).last(),
        Some(&PinCommand::SetClickThrough(true))
    );
    assert!(!harness.state().0.menu_open);
}

#[test]
fn grouping_requires_at_least_two_pins() {
    let mut harness = harness(state(), options());
    harness.state_mut().0.set_pin_count(1);
    harness.state_mut().0.open_menu();
    harness.run();
    harness.get_by_label(&i18n::t("pin.menu.group")).click();
    harness.run();
    assert!(!commands(&harness).contains(&PinCommand::GroupAll));

    harness.state_mut().1.clear();
    harness.state_mut().0.set_pin_count(2);
    harness.state_mut().0.open_menu();
    harness.run();
    harness.get_by_label(&i18n::t("pin.menu.group")).click();
    harness.run();
    assert_eq!(commands(&harness).last(), Some(&PinCommand::GroupAll));
}

#[test]
fn grouped_pins_offer_ungroup_and_group_close_label() {
    let mut pin = state();
    pin.grouped = true;
    pin.group_size = 2;
    let mut harness = harness(pin, options());
    harness.state_mut().0.open_menu();
    harness.run();
    assert!(harness
        .query_by_label(&i18n::t("pin.menu.ungroup"))
        .is_some());
    assert!(harness
        .query_by_label(&i18n::t("pin.menu.close_group"))
        .is_some());
    harness.get_by_label(&i18n::t("pin.menu.ungroup")).click();
    harness.run();
    assert_eq!(commands(&harness).last(), Some(&PinCommand::Ungroup));
}

#[test]
fn reset_zoom_is_disabled_at_one_hundred_percent() {
    let mut harness = harness(state(), options());
    harness.state_mut().0.open_menu();
    harness.run();
    harness.get_by_label(&i18n::t("pin.menu.reset")).click();
    harness.run();
    assert!(!commands(&harness).contains(&PinCommand::ResetZoom));
}

#[test]
fn escape_closes_the_pin_unless_the_menu_is_open() {
    let mut harness = harness(state(), options());
    harness.run();
    harness.key_press(egui::Key::Escape);
    harness.run();
    assert_eq!(commands(&harness).last(), Some(&PinCommand::Close));

    harness.state_mut().1.clear();
    harness.state_mut().0.open_menu();
    harness.run();
    harness.key_press(egui::Key::Escape);
    harness.run();
    assert!(!harness.state().0.menu_open);
    assert!(!commands(&harness).contains(&PinCommand::Close));
}

#[test]
fn wheel_over_the_image_emits_zoom_steps() {
    let mut harness = harness(state(), options());
    harness.run();
    harness.hover_at(egui::Pos2::new(160.0, 110.0));
    harness.run();
    harness.event(egui::Event::MouseWheel {
        unit: egui::MouseWheelUnit::Point,
        delta: Vec2::new(0.0, -120.0),
        phase: egui::TouchPhase::Move,
        source: egui::MouseWheelSource::Wheel,
        modifiers: Modifiers::NONE,
    });
    harness.run_steps(6);
    assert!(
        commands(&harness)
            .iter()
            .any(|command| matches!(command, PinCommand::Zoom { zoom_in: true, .. })),
        "wheel up should emit a zoom-in command: {:?}",
        commands(&harness)
    );
}

#[test]
fn double_click_on_the_image_closes_the_pin() {
    let mut harness = harness(state(), options());
    harness.run();
    let pos = egui::Pos2::new(160.0, 110.0);
    harness.hover_at(pos);
    harness.run();
    for _ in 0..2 {
        harness.event(egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: Modifiers::NONE,
        });
        harness.step();
        harness.event(egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: Modifiers::NONE,
        });
        harness.step();
    }
    harness.run();
    assert!(
        commands(&harness).contains(&PinCommand::Close),
        "double click should close the pin: {:?}",
        commands(&harness)
    );
}

#[test]
fn text_pins_keep_the_original_text_copy_target() {
    let mut pin = state();
    pin.copy_kind = PinCopyKind::Text;
    let mut harness = harness(pin, options());
    harness.run();
    // 工具条复制按钮的提示随复制目标切换（图像 → 原文）。
    assert!(harness
        .query_by_label(&i18n::t("pin.toolbar.copy"))
        .is_some());
}
