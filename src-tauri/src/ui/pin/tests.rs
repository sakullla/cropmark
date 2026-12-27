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

fn options() -> PinOptions {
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

    // 悬停胶囊工具条精简为复制 / 保存 / 标注 / 更多 / 关闭 5 项，低频项收拢至右键与更多菜单。
    for key in [
        "pin.toolbar.copy",
        "pin.toolbar.save",
        "pin.toolbar.annotate",
        "pin.toolbar.more",
        "pin.toolbar.close",
    ] {
        assert!(
            harness.query_by_label(&i18n::t(key)).is_some(),
            "hovered toolbar should expose {key}"
        );
    }
    for collapsed_key in [
        "pin.toolbar.ocr",
        "pin.toolbar.color_picker",
        "pin.toolbar.click_through",
    ] {
        assert!(
            harness.query_by_label(&i18n::t(collapsed_key)).is_none(),
            "hovered toolbar should keep {collapsed_key} inside the More/context menu"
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
    assert!(
        commands(&harness)
            .iter()
            .any(|cmd| matches!(cmd, PinCommand::OpenExternalMenu { .. })),
        "small pin should request external menu popup instead of clipping inline: {:?}",
        commands(&harness)
    );
}

#[test]
fn opacity_shortcut_cycles_to_the_next_step_and_shows_badge() {
    let mut pin = state();
    pin.opacity = 0.75;
    let mut harness = harness(pin, options());
    harness.run();
    harness.key_press(Key::O);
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
fn more_menu_from_toolbar_respects_click_through_tray_guards() {
    let blocked = PinOptions {
        tray_available: false,
        click_through_reason: Some(i18n::t("pin.click_through.no_tray")),
        ..options()
    };
    let mut harness = harness_with_size(state(), blocked, Vec2::new(400.0, 420.0));
    hover_pin(&mut harness, Pos2::new(160.0, 110.0));
    harness.get_by_label(&i18n::t("pin.toolbar.more")).click();
    harness.run_steps(2);
    harness
        .get_by_label(&i18n::t("pin.menu.click_through"))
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
    let mut small_harness = harness_with_size(small, options(), Vec2::new(360.0, 360.0));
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
    // 向上滚动（正 delta.y）→ 放大。
    harness.event(egui::Event::MouseWheel {
        unit: egui::MouseWheelUnit::Point,
        delta: Vec2::new(0.0, 120.0),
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

    // 向下滚动（负 delta.y）→ 缩小。
    harness.state_mut().1.clear();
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
            .any(|command| matches!(command, PinCommand::Zoom { zoom_in: false, .. })),
        "wheel down should emit a zoom-out command: {:?}",
        commands(&harness)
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

#[test]
fn tiny_40x40_pin_right_click_requests_external_menu_and_popup_exposes_all_actions() {
    let mut pin = state();
    pin.logical_width = 40.0;
    pin.logical_height = 40.0;
    pin.window_width = 40.0;
    pin.window_height = 40.0;
    let mut harness = harness_with_size(pin.clone(), options(), Vec2::new(40.0, 40.0));
    harness.run();
    let pos = Pos2::new(20.0, 20.0);
    harness.hover_at(pos);
    harness.run();
    harness.event(egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Secondary,
        pressed: true,
        modifiers: Modifiers::NONE,
    });
    harness.step();
    harness.event(egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Secondary,
        pressed: false,
        modifiers: Modifiers::NONE,
    });
    harness.run();
    assert!(
        commands(&harness)
            .iter()
            .any(|cmd| matches!(cmd, PinCommand::OpenExternalMenu { .. })),
        "40x40 pin right-click must open external PinMenu popup: {:?}",
        commands(&harness)
    );

    // 验证独立浮层 PinMenuView 完整呈现全部菜单项且可点击/可 Esc 关闭。
    type MenuTestState = (PinMenuView, Vec<PinMenuOutcome>);
    let mut menu_view = PinMenuView::empty(options());
    menu_view.load("pin-1".into(), pin, options(), 2, false, true);
    let mut popup = Harness::builder()
        .with_size(Vec2::new(EXTERNAL_MENU_WIDTH, 520.0))
        .with_context_setup(|context| context.set_fonts(test_fonts()))
        .build_ui_state(
            |ui, state: &mut MenuTestState| {
                let outcome = pin_menu_ui(ui, &mut state.0);
                if outcome != PinMenuOutcome::None {
                    state.1.push(outcome);
                }
            },
            (menu_view, Vec::new()),
        );
    popup.run();
    popup.check_accessibility();
    for key in [
        "pin.menu.copy",
        "pin.menu.save",
        "pin.menu.ocr",
        "pin.menu.color_picker",
        "pin.menu.annotate",
        "pin.menu.rotate",
        "pin.menu.flip_h",
        "pin.menu.flip_v",
        "pin.menu.collapse",
        "pin.menu.reset",
        "pin.menu.click_through",
        "pin.menu.group",
        "pin.menu.restore_closed",
        "pin.menu.close",
    ] {
        assert!(
            popup.query_by_label(&i18n::t(key)).is_some(),
            "external PinMenu must expose {key}"
        );
    }
    popup.get_by_label(&i18n::t("pin.menu.ocr")).click();
    popup.run();
    assert_eq!(
        popup.state().1.last(),
        Some(&PinMenuOutcome::Command {
            target_label: "pin-1".into(),
            command: PinCommand::Ocr,
        })
    );

    popup.state_mut().1.clear();
    popup.key_press(Key::Escape);
    popup.run();
    assert_eq!(popup.state().1.last(), Some(&PinMenuOutcome::Close));
}

#[test]
fn more_menu_ocr_action_emits_ocr_command_without_closing_pin() {
    let mut harness = harness_with_size(state(), options(), Vec2::new(400.0, 420.0));
    hover_pin(&mut harness, Pos2::new(160.0, 110.0));
    harness.get_by_label(&i18n::t("pin.toolbar.more")).click();
    harness.run_steps(2);
    harness.get_by_label(&i18n::t("pin.menu.ocr")).click();
    harness.run();
    assert_eq!(commands(&harness).last(), Some(&PinCommand::Ocr));
    assert!(!commands(&harness).contains(&PinCommand::Close));
}

#[test]
fn shift_double_click_toggles_thumbnail_instead_of_closing() {
    let mut harness = harness(state(), options());
    harness.run();
    let pos = Pos2::new(160.0, 110.0);
    harness.hover_at(pos);
    harness.run();
    harness.event(egui::Event::ModifiersChanged(Modifiers::SHIFT));
    for _ in 0..2 {
        harness.event(egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: Modifiers::SHIFT,
        });
        harness.step();
        harness.event(egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: Modifiers::SHIFT,
        });
        harness.step();
    }
    harness.event(egui::Event::ModifiersChanged(Modifiers::NONE));
    harness.run();
    assert!(
        commands(&harness).contains(&PinCommand::ToggleThumbnail),
        "Shift+double-click should toggle thumbnail: {:?}",
        commands(&harness)
    );
    assert!(
        !commands(&harness).contains(&PinCommand::Close),
        "Shift+double-click must not close the pin"
    );
}

#[test]
fn pin_color_picker_toggles_cycles_formats_copies_and_exits_on_escape() {
    let mut harness = harness(state(), options());
    harness.state_mut().0.set_frame(CaptureFrame {
        width: 4,
        height: 4,
        rgba: [255u8, 0, 0, 255].repeat(16),
        scale: 1.0,
    });
    harness.run();

    // 按 C 开启取色，再按 Esc 仅退出取色不关贴图。
    harness.key_press(Key::C);
    harness.run();
    assert!(harness.state().0.color_picker_active);
    harness.key_press(Key::Escape);
    harness.run();
    assert!(!harness.state().0.color_picker_active);
    assert!(!commands(&harness).contains(&PinCommand::Close));

    // 再次按 C 开启取色，按 F 切到 RGB 格式，左键点击复制色值并退出取色态。
    harness.key_press(Key::C);
    harness.run();
    assert_eq!(harness.state().0.color_format, ColorFormat::Hex);
    harness.key_press(Key::F);
    harness.run();
    assert_eq!(harness.state().0.color_format, ColorFormat::Rgb);

    let pos = Pos2::new(160.0, 110.0);
    harness.hover_at(pos);
    harness.run();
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
    harness.run();
    assert!(!harness.state().0.color_picker_active);
    assert!(
        commands(&harness).contains(&PinCommand::CopyColor("rgb(255, 0, 0)".into())),
        "clicking in color picker mode should emit CopyColor: {:?}",
        commands(&harness)
    );
}

#[test]
fn ctrl_shift_t_emits_restore_last_closed_command() {
    let mut harness = harness(state(), options());
    harness.run();
    harness.key_press_modifiers(Modifiers::COMMAND | Modifiers::SHIFT, Key::T);
    harness.run();
    assert!(commands(&harness).contains(&PinCommand::RestoreLastClosed));
}

#[test]
fn dragging_resize_handle_locks_original_aspect_ratio() {
    // 200x120 => 宽高比 5:3。非等比拖拽右下角手柄后发出的 Resize 必须保持 5:3。
    let mut harness = harness_with_size(state(), options(), Vec2::new(200.0, 120.0));
    harness.run();
    // build_ui_state 带 8px 默认边距，200x120 画布内 rect 为 8..192 × 8..112，手柄位于右下角 14×14。
    let start = Pos2::new(186.0, 106.0);
    let end = Pos2::new(246.0, 114.0);
    harness.hover_at(start);
    harness.step();
    harness.event(egui::Event::PointerButton {
        pos: start,
        button: egui::PointerButton::Primary,
        pressed: true,
        modifiers: Modifiers::NONE,
    });
    harness.step();
    harness.hover_at(end);
    harness.step();
    harness.event(egui::Event::PointerButton {
        pos: end,
        button: egui::PointerButton::Primary,
        pressed: false,
        modifiers: Modifiers::NONE,
    });
    harness.run();
    let resized = commands(&harness)
        .into_iter()
        .rev()
        .find_map(|cmd| match cmd {
            PinCommand::Resize { size } => Some(size),
            _ => None,
        })
        .expect("dragging corner handle should emit PinCommand::Resize");
    let expected_aspect = 200.0f32 / 120.0f32;
    let actual_aspect = resized.x / resized.y;
    assert!(
        (actual_aspect - expected_aspect).abs() < 0.01,
        "resized {resized:?} must lock aspect ratio {expected_aspect}, got {actual_aspect}"
    );
}

#[test]
fn dragging_resize_handle_continues_across_viewport_enlarge_and_shrink() {
    // 200×120 (5:3)：每步拖动后真实更新 harness 视口尺寸与 PinState，验证连续放大（超出 14px 手柄）
    // 与连续向内缩小（起点越出缩小后的窗口外）期间不会中途断拖，且每步严格锁比。
    let expected_aspect = 200.0f32 / 120.0f32;
    let mut harness = harness_with_size(state(), options(), Vec2::new(200.0, 120.0));
    harness.run();

    fn apply_last_resize(harness: &mut Harness<'static, TestState>, expected_aspect: f32) -> Vec2 {
        let size = commands(harness)
            .into_iter()
            .rev()
            .find_map(|cmd| match cmd {
                PinCommand::Resize { size } => Some(size),
                _ => None,
            })
            .expect("drag step must continue emitting PinCommand::Resize");
        let actual_aspect = size.x / size.y;
        assert!(
            (actual_aspect - expected_aspect).abs() < 0.01,
            "step size {size:?} must keep aspect {expected_aspect}, got {actual_aspect}"
        );
        let mut next = harness.state().0.state.clone();
        next.window_width = f64::from(size.x);
        next.window_height = f64::from(size.y);
        harness.state_mut().0.set_state(next);
        harness.state_mut().1.clear();
        harness.set_size(size);
        size
    }

    // 起点位于右下角 14×14 手柄内（build_ui_state 默认 8px 外边距，200×120 内 rect 为 8..192 × 8..112）。
    let start = Pos2::new(186.0, 106.0);
    harness.hover_at(start);
    harness.step();
    harness.event(egui::Event::PointerButton {
        pos: start,
        button: egui::PointerButton::Primary,
        pressed: true,
        modifiers: Modifiers::NONE,
    });
    harness.step();

    // 第 1 步放大（+50px，远超 14px 手柄宽）
    let p1 = Pos2::new(236.0, 130.0);
    harness.hover_at(p1);
    harness.step();
    let s1 = apply_last_resize(&mut harness, expected_aspect);
    assert!(s1.x > 240.0, "step 1 should enlarge beyond 240px, got {s1:?}");

    // 第 2 步继续放大（press_origin 已远在移动后的手柄外）
    let p2 = Pos2::new(286.0, 154.0);
    harness.hover_at(p2);
    harness.step();
    let s2 = apply_last_resize(&mut harness, expected_aspect);
    assert!(s2.x > s1.x + 30.0, "step 2 should continue enlarging: {s1:?} -> {s2:?}");

    // 第 3 步向内缩小到原尺寸以内（press_origin 落在新窗口外部）
    let p3 = Pos2::new(166.0, 96.0);
    harness.hover_at(p3);
    harness.step();
    let s3 = apply_last_resize(&mut harness, expected_aspect);
    assert!(s3.x < 190.0, "step 3 should shrink below 190px, got {s3:?}");

    // 第 4 步继续向内缩小（起点已远离缩小后窗口的右下角）
    let p4 = Pos2::new(126.0, 76.0);
    harness.hover_at(p4);
    harness.step();
    let s4 = apply_last_resize(&mut harness, expected_aspect);
    assert!(s4.x < s3.x - 20.0, "step 4 should continue shrinking: {s3:?} -> {s4:?}");

    // 松开鼠标后不再产生 Resize 命令
    harness.event(egui::Event::PointerButton {
        pos: p4,
        button: egui::PointerButton::Primary,
        pressed: false,
        modifiers: Modifiers::NONE,
    });
    harness.step();
    harness.state_mut().1.clear();
    harness.hover_at(Pos2::new(100.0, 60.0));
    harness.run();
    assert!(
        !commands(&harness)
            .iter()
            .any(|cmd| matches!(cmd, PinCommand::Resize { .. })),
        "moving pointer after release must not emit PinCommand::Resize: {:?}",
        commands(&harness)
    );
}

#[test]
fn collapsed_thumbnail_hides_toolbar_and_ignores_wheel_zoom() {
    let mut pin = state();
    pin.collapsed = true;
    pin.window_width = 64.0;
    pin.window_height = 64.0;
    let mut harness = harness_with_size(pin, options(), Vec2::new(64.0, 64.0));
    harness.state_mut().0.set_frame(CaptureFrame {
        width: 20,
        height: 10,
        rgba: vec![120u8; 20 * 10 * 4],
        scale: 1.0,
    });
    hover_pin(&mut harness, Pos2::new(32.0, 32.0));
    assert!(!harness.state().0.toolbar_visible());
    harness.event(egui::Event::MouseWheel {
        unit: egui::MouseWheelUnit::Point,
        delta: Vec2::new(0.0, 120.0),
        phase: egui::TouchPhase::Move,
        source: egui::MouseWheelSource::Wheel,
        modifiers: Modifiers::NONE,
    });
    harness.run_steps(4);
    assert!(
        !commands(&harness)
            .iter()
            .any(|cmd| matches!(cmd, PinCommand::Zoom { .. })),
        "collapsed thumbnail should not emit zoom on wheel"
    );
}

#[test]
fn locked_pin_blocks_double_click_wheel_zoom_and_arrow_nudge_but_allows_unlock() {
    let mut pin = state();
    pin.locked = true;
    let mut harness = harness(pin, options());
    harness.run();

    let pos = Pos2::new(160.0, 110.0);
    harness.hover_at(pos);
    harness.run_steps(6);
    assert!(harness.query_by_label(&i18n::t("pin.badge.locked")).is_some());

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
    harness.event(egui::Event::MouseWheel {
        unit: egui::MouseWheelUnit::Point,
        delta: Vec2::new(0.0, 120.0),
        phase: egui::TouchPhase::Move,
        source: egui::MouseWheelSource::Wheel,
        modifiers: Modifiers::NONE,
    });
    harness.key_press(egui::Key::ArrowRight);
    harness.run_steps(4);
    assert!(
        !commands(&harness).contains(&PinCommand::Close),
        "locked pin must not close on double click"
    );
    assert!(
        !commands(&harness)
            .iter()
            .any(|c| matches!(c, PinCommand::Zoom { .. } | PinCommand::Nudge { .. })),
        "locked pin must not zoom or nudge: {:?}",
        commands(&harness)
    );

    // 快捷键 L 仍可解锁。
    harness.key_press(egui::Key::L);
    harness.run();
    assert!(commands(&harness).contains(&PinCommand::ToggleLock));
}

#[test]
fn arrow_keys_nudge_1px_and_shift_arrow_nudges_10px_and_shift_r_rotates_ccw() {
    let mut harness = harness(state(), options());
    harness.run();

    harness.key_press(egui::Key::ArrowRight);
    harness.run();
    assert_eq!(
        commands(&harness).last(),
        Some(&PinCommand::Nudge { dx: 1.0, dy: 0.0 })
    );

    harness.key_press_modifiers(Modifiers::SHIFT, egui::Key::ArrowUp);
    harness.run();
    assert_eq!(
        commands(&harness).last(),
        Some(&PinCommand::Nudge { dx: 0.0, dy: -10.0 })
    );

    harness.key_press_modifiers(Modifiers::SHIFT, egui::Key::R);
    harness.run();
    assert_eq!(commands(&harness).last(), Some(&PinCommand::RotateCcw));
}

#[test]
fn custom_double_click_action_emits_configured_command() {
    let mut opts = options();
    opts.double_click_action = PinDoubleClickAction::Copy;
    let mut harness = harness(state(), opts);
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
        commands(&harness).contains(&PinCommand::Copy),
        "double click should emit Copy when configured: {:?}",
        commands(&harness)
    );
    assert!(!commands(&harness).contains(&PinCommand::Close));
}

#[test]
fn auto_pixel_mode_switches_to_nearest_at_or_above_200_percent() {
    let mut pin = state();
    pin.logical_width = 100.0;
    pin.logical_height = 60.0;
    pin.window_width = 100.0;
    pin.window_height = 60.0;
    let view = PinView::new(pin.clone(), options());
    assert!(!view.effective_nearest());

    pin.window_width = 200.0;
    pin.window_height = 120.0;
    let zoomed = PinView::new(pin.clone(), options());
    assert!(zoomed.effective_nearest());

    // 手动覆盖为 false 强制平滑。
    pin.pixel_grid = Some(false);
    let manual = PinView::new(pin, options());
    assert!(!manual.effective_nearest());
}

#[test]
fn locked_pin_blocks_plus_minus_zero_shortcuts_without_showing_zoom_badge() {
    let mut pin = state();
    pin.locked = true;
    pin.window_width = 300.0;
    pin.window_height = 180.0;
    let mut harness = harness(pin, options());
    harness.run();

    harness.key_press(egui::Key::Plus);
    harness.key_press(egui::Key::Equals);
    harness.key_press(egui::Key::Minus);
    harness.key_press(egui::Key::Num0);
    harness.run();

    assert!(
        !commands(&harness)
            .iter()
            .any(|c| matches!(c, PinCommand::Zoom { .. } | PinCommand::ResetZoom)),
        "locked pin must ignore +/-/0 zoom shortcuts: {:?}",
        commands(&harness)
    );
    assert!(
        harness.state().0.badge_text().is_none(),
        "locked pin must not show fake zoom badge"
    );
}

#[test]
fn pin_menu_at_360x480_switches_to_two_columns_and_exposes_window_actions_without_clipping() {
    let mut pin = state();
    pin.logical_width = 360.0;
    pin.logical_height = 480.0;
    pin.window_width = 360.0;
    pin.window_height = 480.0;
    let mut harness = harness_with_size(pin, options(), Vec2::new(360.0, 480.0));
    harness.state_mut().0.set_pin_count(2);
    harness.state_mut().0.open_menu();
    harness.run_steps(2);

    for key in [
        "pin.menu.lock",
        "pin.menu.click_through",
        "pin.menu.group",
        "pin.menu.close",
    ] {
        let label = i18n::t(key);
        let node = harness.get_by_label(&label);
        let rect = node.rect();
        assert!(
            rect.max.y <= 480.0 && rect.max.x <= 360.0 && rect.min.y >= 0.0,
            "menu item {key} at {rect:?} must stay visible within 360x480 without clipping"
        );
    }

    // 宽度不足以双列且高度不足以容纳单列全部分组时，应自动切独立 PinMenu 浮层。
    assert!(needs_external_menu(Rect::from_min_size(
        Pos2::ZERO,
        Vec2::new(280.0, 480.0),
    )));
    assert!(!needs_external_menu(Rect::from_min_size(
        Pos2::ZERO,
        Vec2::new(360.0, 480.0),
    )));
}

#[test]
fn inline_menu_drag_out_emits_while_primary_held_and_ignores_plain_click() {
    let mut pin = state();
    pin.logical_width = 400.0;
    pin.logical_height = 420.0;
    pin.window_width = 400.0;
    pin.window_height = 420.0;
    let mut harness = harness_with_size(pin, options(), Vec2::new(400.0, 420.0));
    harness.state_mut().0.open_menu();
    harness.run_steps(2);
    harness.check_accessibility();

    let drag_label = i18n::t("pin.toolbar.drag_out");
    let item_rect = harness.get_by_label(&drag_label).rect();
    let origin = item_rect.center();

    // 单纯点击（按下后直接松手）不得触发松手后失效的 DragOut。
    harness.hover_at(origin);
    harness.step();
    harness.event(egui::Event::PointerButton {
        pos: origin,
        button: egui::PointerButton::Primary,
        pressed: true,
        modifiers: Modifiers::NONE,
    });
    harness.step();
    harness.event(egui::Event::PointerButton {
        pos: origin,
        button: egui::PointerButton::Primary,
        pressed: false,
        modifiers: Modifiers::NONE,
    });
    harness.run();
    assert!(
        !commands(&harness).contains(&PinCommand::DragOut),
        "plain click on DragOut menu item must not emit post-release DragOut: {:?}",
        commands(&harness)
    );
    assert!(
        harness.state().0.menu_open,
        "plain click on DragOut menu item should keep menu open"
    );

    // 拖动不足 6px 也不得提前误触。
    let short_pos = origin + Vec2::new(3.0, 0.0);
    harness.hover_at(origin);
    harness.step();
    harness.event(egui::Event::PointerButton {
        pos: origin,
        button: egui::PointerButton::Primary,
        pressed: true,
        modifiers: Modifiers::NONE,
    });
    harness.step();
    harness.hover_at(short_pos);
    harness.step();
    assert!(
        !commands(&harness).contains(&PinCommand::DragOut),
        "drag shorter than 6px must not emit DragOut yet: {:?}",
        commands(&harness)
    );

    // 主鼠标键仍按住且拖动距离 >= 6px 时必须立即发射 DragOut 并收起菜单（不可等到松手）。
    let drag_target = origin + Vec2::new(16.0, 4.0);
    harness.hover_at(drag_target);
    harness.step();
    assert_eq!(
        commands(&harness),
        vec![PinCommand::DragOut],
        "dragging >= 6px while primary button is held must immediately emit PinCommand::DragOut"
    );
    assert!(
        !harness.state().0.menu_open,
        "inline menu must close as soon as DragOut triggers"
    );

    // 后续松开鼠标键不得重复触发 DragOut。
    harness.event(egui::Event::PointerButton {
        pos: drag_target,
        button: egui::PointerButton::Primary,
        pressed: false,
        modifiers: Modifiers::NONE,
    });
    harness.run();
    assert_eq!(
        commands(&harness),
        vec![PinCommand::DragOut],
        "releasing primary button after drag-out must not duplicate PinCommand::DragOut"
    );
}

#[test]
fn external_pin_menu_drag_out_emits_while_primary_held_and_ignores_plain_click() {
    type MenuTestState = (PinMenuView, Vec<PinMenuOutcome>);
    let mut menu_view = PinMenuView::empty(options());
    menu_view.load("pin-1".into(), state(), options(), 2, false, true);
    let mut popup = Harness::builder()
        .with_size(Vec2::new(EXTERNAL_MENU_WIDTH, 560.0))
        .with_step_dt(0.05)
        .with_context_setup(|context| context.set_fonts(test_fonts()))
        .build_ui_state(
            |ui, state: &mut MenuTestState| {
                let outcome = pin_menu_ui(ui, &mut state.0);
                if outcome != PinMenuOutcome::None {
                    state.1.push(outcome);
                }
            },
            (menu_view, Vec::new()),
        );
    popup.run();
    popup.check_accessibility();

    let drag_label = i18n::t("pin.toolbar.drag_out");
    let item_rect = popup.get_by_label(&drag_label).rect();
    let origin = item_rect.center();

    // 单纯点击不得触发松手后失效的 DragOut。
    popup.hover_at(origin);
    popup.step();
    popup.event(egui::Event::PointerButton {
        pos: origin,
        button: egui::PointerButton::Primary,
        pressed: true,
        modifiers: Modifiers::NONE,
    });
    popup.step();
    popup.event(egui::Event::PointerButton {
        pos: origin,
        button: egui::PointerButton::Primary,
        pressed: false,
        modifiers: Modifiers::NONE,
    });
    popup.run();
    assert!(
        popup.state().1.is_empty(),
        "plain click on detached PinMenu DragOut must not emit DragOut: {:?}",
        popup.state().1
    );

    // 主鼠标键按住拖动 >= 6px 时立即触发 PinMenuOutcome::Command(DragOut)（尚未松手）。
    let drag_target = origin + Vec2::new(14.0, 6.0);
    popup.hover_at(origin);
    popup.step();
    popup.event(egui::Event::PointerButton {
        pos: origin,
        button: egui::PointerButton::Primary,
        pressed: true,
        modifiers: Modifiers::NONE,
    });
    popup.step();
    popup.hover_at(drag_target);
    popup.step();
    assert_eq!(
        popup.state().1,
        vec![PinMenuOutcome::Command {
            target_label: "pin-1".into(),
            command: PinCommand::DragOut,
        }],
        "dragging >= 6px on detached PinMenu DragOut while held must immediately emit DragOut"
    );

    // 松开主鼠标键后不得重复发射。
    popup.event(egui::Event::PointerButton {
        pos: drag_target,
        button: egui::PointerButton::Primary,
        pressed: false,
        modifiers: Modifiers::NONE,
    });
    popup.run();
    assert_eq!(popup.state().1.len(), 1);
}
