use egui_kittest::{kittest::Queryable, Harness};

use super::*;

type TestState = (ScrollView, Vec<ScrollCommand>);

fn fonts() -> egui::FontDefinitions {
    static FONTS: std::sync::OnceLock<egui::FontDefinitions> = std::sync::OnceLock::new();
    FONTS
        .get_or_init(|| crate::ui::fonts::font_definitions().0)
        .clone()
}

fn harness(view: ScrollView) -> Harness<'static, TestState> {
    Harness::builder()
        .with_size(egui::vec2(320.0, 232.0))
        .with_context_setup(|context| context.set_fonts(fonts()))
        .build_ui_state(
            |ui, state: &mut TestState| {
                if let ScrollOutcome::Commands(commands) = scroll_ui(ui, &mut state.0) {
                    state.1.extend(commands);
                }
            },
            (view, Vec::new()),
        )
}

fn status(
    state: &str,
    axis: CaptureAxis,
    width: u32,
    height: u32,
    appended: u32,
    can_undo: bool,
) -> ScrollStatus {
    ScrollStatus {
        state: state.into(),
        axis,
        width,
        height,
        appended,
        can_undo,
        segment_count: if can_undo { 2 } else { 1 },
    }
}

#[test]
fn ready_window_starts_and_switches_axis() {
    let mut view = ScrollView::new();
    view.apply_status(Some(status(
        "ready",
        CaptureAxis::Vertical,
        800,
        600,
        0,
        false,
    )));
    let mut harness = harness(view);
    harness.run();

    harness
        .get_by_label(&i18n::t("scroll.axis.horizontal"))
        .click();
    harness.run();
    assert_eq!(
        harness.state().1.last(),
        Some(&ScrollCommand::SetAxis(CaptureAxis::Horizontal))
    );

    harness.get_by_label(&i18n::t("scroll.start")).click();
    harness.run();
    assert_eq!(harness.state().1.last(), Some(&ScrollCommand::Start));
}

#[test]
fn running_window_locks_axis_and_offers_finish_undo_cancel() {
    let mut view = ScrollView::new();
    view.apply_status(Some(status(
        "running",
        CaptureAxis::Vertical,
        800,
        1400,
        800,
        true,
    )));
    let mut harness = harness(view);
    harness.run();
    assert!(harness.query_by_label(&i18n::t("scroll.start")).is_none());

    // 已开始后方向单选禁用，点击不产生命令。
    harness
        .get_by_label(&i18n::t("scroll.axis.horizontal"))
        .click();
    harness.run();
    assert!(harness.state().1.is_empty());

    harness.get_by_label(&i18n::t("scroll.undo")).click();
    harness.get_by_label(&i18n::t("scroll.finish")).click();
    harness.get_by_label(&i18n::t("scroll.cancel")).click();
    harness.run();
    assert_eq!(
        harness.state().1,
        vec![
            ScrollCommand::Undo,
            ScrollCommand::Finish,
            ScrollCommand::Cancel
        ]
    );
}

#[test]
fn finishing_disables_actions_and_shows_segment_progress() {
    let mut view = ScrollView::new();
    view.apply_status(Some(status(
        "finishing",
        CaptureAxis::Vertical,
        800,
        2400,
        1800,
        true,
    )));
    let mut harness = harness(view);
    harness.run();
    assert!(harness
        .query_by_label(&i18n::t("scroll.status.finishing_segments"))
        .is_none());
    // 文案带段数参数，按完整句子匹配。
    let finished_text = i18n::tp("scroll.status.finishing_segments", &[("count", "2")]);
    assert!(harness.query_by_label(&finished_text).is_some());

    harness.get_by_label(&i18n::t("scroll.finish")).click();
    harness.get_by_label(&i18n::t("scroll.cancel")).click();
    harness.run();
    assert!(harness.state().1.is_empty());
}

#[test]
fn status_and_error_notice_are_readable() {
    let mut view = ScrollView::new();
    view.apply_status(Some(status(
        "no_match",
        CaptureAxis::Horizontal,
        4200,
        900,
        600,
        true,
    )));
    view.note(i18n::t("scroll.action.finish_failed"), true);
    let mut harness = harness(view);
    harness.run();
    assert!(harness
        .query_by_label(&i18n::t("scroll.status.no_match"))
        .is_some());
    assert!(harness
        .query_by_label(&i18n::t("scroll.action.finish_failed"))
        .is_some());
}

#[test]
fn ready_signal_is_emitted_once_per_status_window() {
    let mut view = ScrollView::new();
    assert!(!view.take_ready_signal());
    view.apply_status(Some(status("ready", CaptureAxis::Vertical, 1, 1, 0, false)));
    assert!(view.take_ready_signal());
    assert!(!view.take_ready_signal());
    view.apply_status(None);
    assert!(!view.take_ready_signal());
}

#[test]
fn placement_is_shared_with_the_native_host() {
    let expected = ScrollPlacement {
        physical_x: -1920.0,
        physical_y: 34.0,
        width: 440.0,
        height: 132.0,
    };
    set_placement(expected);
    assert_eq!(placement(), Some(expected));
}

#[test]
fn progress_uses_the_same_stitch_cap_as_the_core() {
    let width = 1000;
    let cap = crate::capture::scroll::stitch_cap_height(width);
    let mut view = ScrollView::new();
    view.apply_status(Some(status(
        "running",
        CaptureAxis::Vertical,
        width,
        cap / 2,
        cap / 2,
        true,
    )));
    assert!((view.progress().expect("progress") - 0.5).abs() < 0.01);
    view.apply_status(Some(status(
        "running",
        CaptureAxis::Vertical,
        width,
        cap,
        cap,
        true,
    )));
    assert_eq!(view.progress(), Some(1.0));
}

#[test]
fn scroll_window_never_steals_keyboard_focus_and_passes_accessibility() {
    let mut view = ScrollView::new();
    view.apply_status(Some(status(
        "running",
        CaptureAxis::Vertical,
        800,
        1600,
        800,
        true,
    )));
    let mut harness = harness(view);
    harness.run();
    harness.check_accessibility();
    assert_eq!(
        harness.state().0.focused,
        None,
        "scroll control window must never steal focus from the target scroll area"
    );
    // 标题去除静态锁定角标，选项收拢至 scroll.options 菜单入口。
    assert!(harness
        .query_by_label(&i18n::t("scroll.axis.locked"))
        .is_none());
    assert!(harness
        .query_by_label(&i18n::t("scroll.options"))
        .is_some());
}

#[test]
fn english_scroll_hud_fits_within_320x232_without_horizontal_overflow() {
    use crate::i18n::Language;

    let bounds = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(320.0, 232.0));
    for (state_name, axis, appended) in [
        ("ready", CaptureAxis::Vertical, 0),
        ("running", CaptureAxis::Vertical, 1280),
        ("running", CaptureAxis::Horizontal, 1280),
        ("unchanged", CaptureAxis::Vertical, 640),
        ("no_match", CaptureAxis::Vertical, 640),
    ] {
        let mut view = ScrollView::new();
        view.set_test_language(Language::En);
        view.set_auto_scroll_support_for_test(true, None);
        view.apply_status(Some(status(
            state_name,
            axis,
            880,
            2160,
            appended,
            appended > 0,
        )));
        let mut harness = harness(view);
        harness.run();

        let finish_rect = harness
            .get_by_label(&i18n::tr(Language::En, "scroll.finish"))
            .rect();
        let cancel_rect = harness
            .get_by_label(&i18n::tr(Language::En, "scroll.cancel"))
            .rect();
        assert!(
            bounds.contains_rect(finish_rect),
            "English {state_name} ({axis:?}): Finish button {finish_rect:?} overflowed {bounds:?}"
        );
        assert!(
            bounds.contains_rect(cancel_rect),
            "English {state_name} ({axis:?}): Cancel button {cancel_rect:?} overflowed {bounds:?}"
        );

        let status_key = match (state_name, axis) {
            ("ready", _) => "scroll.status.ready",
            ("running", CaptureAxis::Horizontal) => "scroll.status.running.horizontal",
            ("running", CaptureAxis::Vertical) => "scroll.status.running",
            ("unchanged", CaptureAxis::Horizontal) => "scroll.status.unchanged.horizontal",
            ("unchanged", CaptureAxis::Vertical) => "scroll.status.unchanged",
            ("no_match", _) => "scroll.status.no_match",
            _ => unreachable!(),
        };
        let status_rect = harness
            .get_by_label(&i18n::tr(Language::En, status_key))
            .rect();
        assert!(
            status_rect.max.x <= bounds.max.x + 0.5,
            "English {state_name} ({axis:?}): status label {status_rect:?} overflowed width 320"
        );

        if appended > 0 {
            let pct = format!(
                "{}%",
                (harness.state().0.progress().expect("progress") * 100.0).round() as u32
            );
            let pct_rect = harness.get_by_label(&pct).rect();
            assert!(
                pct_rect.max.x <= bounds.max.x + 0.5,
                "English {state_name}: progress percentage {pct} ({pct_rect:?}) clipped horizontally"
            );
        }

        let options_rect = harness
            .get_by_label(&i18n::tr(Language::En, "scroll.options"))
            .rect();
        assert!(
            bounds.contains_rect(options_rect),
            "English {state_name} ({axis:?}): Options button {options_rect:?} overflowed {bounds:?}"
        );

        if state_name == "running" && axis == CaptureAxis::Vertical {
            // 常驻冗长 scroll.hint 移至 tooltip，不再占用主面板正文空间。
            assert!(
                harness
                    .query_by_label(&i18n::tr(Language::En, "scroll.hint"))
                    .is_none(),
                "scroll.hint should live in tooltip instead of permanent body text"
            );
        }
    }
}

#[test]
fn scroll_static_and_active_states_do_not_poll_hundred_ms() {
    let mut view = ScrollView::new();
    assert_eq!(repaint_interval(&view), None);
    for state_name in [
        "ready",
        "running",
        "unchanged",
        "fast",
        "no_match",
        "limit",
        "finishing",
        "failed",
    ] {
        view.apply_status(Some(status(
            state_name,
            CaptureAxis::Vertical,
            800,
            1200,
            400,
            true,
        )));
        assert_eq!(
            repaint_interval(&view),
            None,
            "{state_name} must rely on event-driven wakeups instead of 100ms polling"
        );
    }
}

#[test]
fn scroll_preview_thumbnail_renders_cleanly_and_clears_on_reset() {
    let mut view = ScrollView::new();
    view.apply_status(Some(status(
        "running",
        CaptureAxis::Vertical,
        400,
        900,
        500,
        true,
    )));
    let thumb = crate::capture::scroll::ScrollPreviewThumbnail {
        revision: 3,
        width: 80,
        height: 180,
        rgba: vec![120u8; 80 * 180 * 4],
    };
    view.apply_preview(Some(thumb.clone()));
    assert_eq!(view.preview_revision(), 3);
    assert_eq!(view.preview(), Some(&thumb));
    let mut harness = harness(view);
    harness.run();
    assert_eq!(
        harness.state().0.focused,
        None,
        "preview thumbnail must not steal focus"
    );
    harness.state_mut().0.apply_status(None);
    assert_eq!(harness.state().0.preview_revision(), 0);
    assert!(harness.state().0.preview().is_none());
}

#[test]
fn scroll_horizontal_preview_thumbnail_hugs_height_and_keeps_hint_visible() {
    use crate::i18n::Language;

    let mut view = ScrollView::new();
    view.set_test_language(Language::En);
    view.set_auto_scroll_support_for_test(true, None);
    view.apply_status(Some(status(
        "running",
        CaptureAxis::Vertical,
        1600,
        240,
        800,
        true,
    )));
    // 矮宽横向缩略图（约 21px 高）：预览容器必须紧贴 draw_h，不得用 centered_and_justified 撑满
    // ScrollArea 而把底部提示挤出可视区域。
    view.apply_preview(Some(crate::capture::scroll::ScrollPreviewThumbnail {
        revision: 4,
        width: 320,
        height: 24,
        rgba: vec![160u8; 320 * 24 * 4],
    }));
    let mut harness = harness(view);
    harness.run();

    let finish_rect = harness
        .get_by_label(&i18n::tr(Language::En, "scroll.finish"))
        .rect();
    let status_rect = harness
        .get_by_label(&i18n::tr(Language::En, "scroll.status.running"))
        .rect();
    assert!(
        status_rect.max.y < finish_rect.min.y,
        "horizontal preview must hug draw_h so status {status_rect:?} stays visible above footer {finish_rect:?}"
    );
}

#[test]
fn scroll_hud_supports_pause_resume_direct_copy_quick_save_and_toggles() {
    let mut view = ScrollView::new();
    view.set_auto_scroll_support_for_test(true, None);
    view.apply_status(Some(status(
        "running",
        CaptureAxis::Vertical,
        800,
        1400,
        600,
        true,
    )));
    let mut harness = harness(view);
    harness.run();

    // 自动滚动 / 自动完成收拢至「选项」菜单，默认不在主面板铺开多枚胶囊。
    assert!(harness
        .query_by_label(&i18n::t("scroll.auto_scroll"))
        .is_none());
    assert!(harness
        .query_by_label(&i18n::t("scroll.auto_finish"))
        .is_none());

    harness.get_by_label(&i18n::t("scroll.pause")).click();
    harness.get_by_label(&i18n::t("scroll.copy_direct")).click();
    harness
        .get_by_label(&i18n::t("scroll.quick_save_direct"))
        .click();
    harness.run();

    let bounds = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(320.0, 232.0));
    harness.get_by_label(&i18n::t("scroll.options")).click();
    harness.run_steps(2);
    let auto_scroll_label = i18n::t("scroll.auto_scroll");
    let auto_finish_label = i18n::t("scroll.auto_finish");
    let auto_scroll_node = harness.get_by_label(&auto_scroll_label);
    let auto_finish_node = harness.get_by_label(&auto_finish_label);
    assert!(
        bounds.contains_rect(auto_scroll_node.rect()),
        "auto_scroll option {:?} must fit inside {bounds:?}",
        auto_scroll_node.rect()
    );
    assert!(
        bounds.contains_rect(auto_finish_node.rect()),
        "auto_finish option {:?} must fit inside {bounds:?}",
        auto_finish_node.rect()
    );
    auto_scroll_node.click();
    harness.run_steps(2);
    harness.get_by_label(&auto_finish_label).click();
    harness.run_steps(2);
    assert!(harness.state().1.contains(&ScrollCommand::Pause));
    assert!(harness.state().1.contains(&ScrollCommand::FinishCopy));
    assert!(harness.state().1.contains(&ScrollCommand::FinishQuickSave));
    assert!(harness
        .state()
        .1
        .iter()
        .any(|c| matches!(c, ScrollCommand::SetAutoScroll(_))));
    assert!(harness
        .state()
        .1
        .iter()
        .any(|c| matches!(c, ScrollCommand::SetAutoFinish(_))));

    // 暂停态切换为「继续」并展示暂停提示；触底态展示温和提示。
    harness.state_mut().0.apply_status(Some(status(
        "paused",
        CaptureAxis::Vertical,
        800,
        1400,
        600,
        true,
    )));
    harness.run();
    assert!(harness
        .query_by_label(&i18n::t("scroll.status.paused"))
        .is_some());
    harness.get_by_label(&i18n::t("scroll.resume")).click();
    harness.run();
    assert_eq!(harness.state().1.last(), Some(&ScrollCommand::Resume));

    harness.state_mut().0.apply_status(Some(status(
        "bottom_reached",
        CaptureAxis::Vertical,
        800,
        1400,
        600,
        true,
    )));
    harness.run();
    assert!(harness
        .query_by_label(&i18n::t("scroll.status.bottom_reached"))
        .is_some());
}
