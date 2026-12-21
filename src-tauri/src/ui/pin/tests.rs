//! `egui_kittest` 覆盖：悬停渐显胶囊工具条、窄贴图收拢、临时浮标、右键菜单、禁用状态、滚轮缩放与点击穿透。

use egui::{Modifiers, Pos2, Vec2};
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

fn harness_with_size(
    pin: PinState,
    options: PinOptions,
    size: Vec2,
) -> Harness<'static, TestState> {
    let view = PinView::new(pin, options);
    Harness::builder()
        .with_size(size)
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

fn harness(pin: PinState, options: PinOptions) -> Harness<'static, TestState> {
    harness_with_size(pin, options, Vec2::new(320.0, 220.0))
}

fn commands(harness: &Harness<'static, TestState>) -> Vec<PinCommand> {
    harness.state().1.clone()
}

fn hover_pin(harness: &mut Harness<'static, TestState>, pos: Pos2) {
    harness.hover_at(pos);
    // 推进若干帧让 0.14s 渐显动画收敛到可见。
    harness.run_steps(6);
}

#[test]
fn idle_pin_hides_toolbar_and_hover_reveals_capsule_buttons() {
    let mut harness = harness(state(), options());
    harness.run();
    assert!(
        !harness.state().0.toolbar_visible(),
        "idle pin should stay unobstructed without a permanent toolbar"
    );
    assert!(harness.query_by_label(&i18n::t("pin.toolbar.copy")).is_none());

    hover_pin(&mut harness, Pos2::new(160.0, 110.0));
    harness.check_accessibility();
    assert!(harness.state().0.toolbar_visible());

    for key in [
        "pin.toolbar.copy",
        "pin.toolbar.save",
        "pin.toolbar.annotate",
        "pin.toolbar.click_through",
        "pin.toolbar.more",
        "pin.toolbar.close",
    ] {
        assert!(
            harness.query_by_label(&i18n::t(key)).is_some(),
            "hovered toolbar should expose {key}"
        );
    }

    harness.get_by_label(&i18n::t("pin.toolbar.copy")).click();
    harness.run();
    assert_eq!(commands(&harness).last(), Some(&PinCommand::Copy));

    harness.get_by_label(&i18n::t("pin.toolbar.close")).click();
    harness.run();
    assert_eq!(commands(&harness).last(), Some(&PinCommand::Close));

    // 指针移出后工具条平滑隐去。
    harness.remove_cursor();
    harness.run_steps(8);
    assert!(
        !harness.state().0.toolbar_visible(),
        "leaving the pin must fade out the hover toolbar"
    );
}

#[test]
fn narrow_pin_collapses_toolbar_without_breaking_menu_access() {
    let mut pin = state();
    pin.logical_width = 110.0;
    pin.logical_height = 70.0;
    pin.window_width = 110.0;
    pin.window_height = 70.0;
    let mut harness = harness_with_size(pin, options(), Vec2::new(110.0, 70.0));
    hover_pin(&mut harness, Pos2::new(55.0, 35.0));
    assert!(harness.state().0.toolbar_visible());
    assert!(
        harness.query_by_label(&i18n::t("pin.toolbar.save")).is_none(),
        "narrow pin should collapse secondary toolbar buttons"
    );
    assert!(harness.query_by_label(&i18n::t("pin.toolbar.more")).is_some());
    assert!(harness.query_by_label(&i18n::t("pin.toolbar.close")).is_some());

    harness.get_by_label(&i18n::t("pin.toolbar.more")).click();
    harness.run();
    assert!(harness.state().0.menu_open);
}

#[test]
fn opacity_toolbar_button_cycles_to_the_next_step_and_shows_badge() {
    let mut pin = state();
    pin.opacity = 0.75;
    let mut harness = harness(pin, options());
    hover_pin(&mut harness, Pos2::new(160.0, 110.0));
    harness.get_by_label("75%").click();
    harness.run();
    assert_eq!(
        commands(&harness).last(),
        Some(&PinCommand::SetOpacity(0.5))
    );
    assert_eq!(
        harness.state().0.badge_text(),
        Some(i18n::tp("pin.badge.opacity", &[("percent", "50")]).as_str())
    );
}

#[test]
fn toolbar_click_through_respects_platform_and_tray_guards() {
    let blocked = PinOptions {
        tray_available: false,
        click_through_reason: Some(i18n::t("pin.click_through.no_tray")),
        ..options()
    };
    let mut harness = harness(state(), blocked);
    hover_pin(&mut harness, Pos2::new(160.0, 110.0));
    harness
        .get_by_label(&i18n::t("pin.toolbar.click_through"))
        .click();
    harness.run();
    assert!(!commands(&harness)
        .iter()
        .any(|command| matches!(command, PinCommand::SetClickThrough(_))));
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
    assert_eq!(
        harness.state().0.badge_text(),
        Some(i18n::tp("pin.badge.opacity", &[("percent", "50")]).as_str())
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
fn click_through_pin_exposes_status_badge_without_hover() {
    let mut pin = state();
    pin.click_through = true;
    let mut harness = harness(pin, options());
    harness.run();
    assert!(
        harness
            .query_by_label(&i18n::t("pin.badge.click_through"))
            .is_some(),
        "click-through pins must stay identifiable even without hover"
    );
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
fn grouped_pins_offer_ungroup_group_close_and_grouped_badge() {
    let mut pin = state();
    pin.grouped = true;
    pin.group_size = 2;
    let mut harness = harness(pin, options());
    harness.state_mut().0.open_menu();
    harness.run();
    assert!(harness
        .query_by_label(&i18n::t("pin.badge.grouped"))
        .is_some());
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
fn reset_zoom_is_disabled_at_one_hundred_percent_and_enabled_when_scaled() {
    let mut harness = harness(state(), options());
    harness.state_mut().0.open_menu();
    harness.run();
    harness.get_by_label(&i18n::t("pin.menu.reset")).click();
    harness.run();
    assert!(!commands(&harness).contains(&PinCommand::ResetZoom));

    let mut small = state();
    small.logical_width = 48.0;
    small.logical_height = 36.0;
    small.window_width = 72.0;
    small.window_height = 54.0;
    let mut small_harness = harness_with_size(small, options(), Vec2::new(220.0, 220.0));
    small_harness.state_mut().0.open_menu();
    small_harness.run();
    small_harness
        .get_by_label(&i18n::t("pin.menu.reset"))
        .click();
    small_harness.run();
    assert_eq!(
        commands(&small_harness).last(),
        Some(&PinCommand::ResetZoom)
    );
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
fn wheel_over_the_image_emits_zoom_steps_and_shows_zoom_badge() {
    let mut harness = harness(state(), options());
    harness.run();
    harness.hover_at(Pos2::new(160.0, 110.0));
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
    assert!(
        harness
            .state()
            .0
            .badge_text()
            .is_some_and(|text| text.ends_with('%')),
        "wheel zoom should display a temporary zoom percentage badge"
    );
}

#[test]
fn double_click_on_the_image_closes_the_pin() {
    let mut harness = harness(state(), options());
    harness.run();
    let pos = Pos2::new(160.0, 110.0);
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
    hover_pin(&mut harness, Pos2::new(160.0, 110.0));
    // 工具条复制按钮的提示随复制目标切换（图像 → 原文）。
    assert!(harness
        .query_by_label(&i18n::t("pin.toolbar.copy"))
        .is_some());
}

#[test]
fn pin_menu_at_640x360_exposes_close_pin_without_scrolling() {
    let mut pin = state();
    pin.logical_width = 640.0;
    pin.logical_height = 360.0;
    pin.window_width = 640.0;
    pin.window_height = 360.0;
    let mut harness = harness_with_size(pin, options(), Vec2::new(640.0, 360.0));
    harness.state_mut().0.open_menu();
    harness.run_steps(2);

    let close_label = i18n::t("pin.menu.close");
    let close_node = harness.get_by_label(&close_label);
    let close_rect = close_node.rect();
    assert!(
        close_rect.max.y <= 360.0 && close_rect.max.x <= 640.0,
        "Close pin item {close_rect:?} should stay visible without scrolling at 640x360"
    );
    close_node.click();
    harness.run();
    assert_eq!(commands(&harness).last(), Some(&PinCommand::Close));
}

#[test]
fn pin_power_shortcuts_flip_cycle_opacity_and_zoom() {
    let mut harness = harness(state(), options());
    harness.run();
    harness.key_press(Key::H);
    harness.run();
    harness.key_press(Key::V);
    harness.run();
    harness.key_press(Key::O);
    harness.run();
    harness.key_press(Key::Plus);
    harness.run();
    harness.key_press(Key::Minus);
    harness.run();

    let cmds = commands(&harness);
    assert!(cmds.contains(&PinCommand::FlipHorizontal));
    assert!(cmds.contains(&PinCommand::FlipVertical));
    assert!(cmds.contains(&PinCommand::SetOpacity(0.75)));
    assert!(cmds
        .iter()
        .any(|cmd| matches!(cmd, PinCommand::Zoom { zoom_in: true, .. })));
    assert!(cmds
        .iter()
        .any(|cmd| matches!(cmd, PinCommand::Zoom { zoom_in: false, .. })));
}
