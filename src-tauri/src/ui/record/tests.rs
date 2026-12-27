use egui_kittest::{kittest::Queryable, Harness};

use super::border::{border_color, border_color_for, border_rects, border_ui, BorderView};
use super::*;
use crate::ui::theme::{Accent, Palette};

type TestState = (RecordView, Vec<RecordCommand>);

/// 录制区域上下文是进程级静态；涉及它的测试串行执行，避免并行污染。
static HUD_CONTEXT_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn lock_hud_context() -> std::sync::MutexGuard<'static, ()> {
    HUD_CONTEXT_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn fonts() -> egui::FontDefinitions {
    static FONTS: std::sync::OnceLock<egui::FontDefinitions> = std::sync::OnceLock::new();
    FONTS
        .get_or_init(|| crate::ui::fonts::font_definitions().0)
        .clone()
}

fn make_harness(view: RecordView) -> Harness<'static, TestState> {
    Harness::builder()
        .with_context_setup(|context| context.set_fonts(fonts()))
        .build_ui_state(
            |ui, state: &mut TestState| match record_ui(ui, &mut state.0) {
                RecordOutcome::Commands(commands) => state.1.extend(commands),
                RecordOutcome::Close => state.1.push(RecordCommand::Close),
                RecordOutcome::None => {}
            },
            (view, Vec::new()),
        )
}

type BorderState = (BorderView, Vec<RecordCommand>);

fn make_border_harness(view: BorderView) -> Harness<'static, BorderState> {
    Harness::builder()
        .with_context_setup(|context| context.set_fonts(fonts()))
        .build_ui_state(
            |ui, state: &mut BorderState| {
                if let Some(commands) = border_ui(ui, &mut state.0) {
                    state.1.extend(commands);
                }
            },
            (view, Vec::new()),
        )
}

fn status(phase: RecordingPhase) -> RecordingStatus {
    RecordingStatus {
        phase,
        format: RecordFormat::Mp4,
        frame_count: 10,
        elapsed_ms: 1200,
        width: 640,
        height: 480,
        fps: 30,
        behind: false,
        auto_stopped: false,
        error: None,
        countdown_ms: None,
    }
}

fn pending(path: &str) -> PendingRecordingInfo {
    PendingRecordingInfo {
        temp_path: path.into(),
        file_name: "cropmark-recording.mp4".into(),
        format: RecordFormat::Mp4,
        width: 640,
        height: 480,
        frame_count: 30,
        duration_ms: 3000,
        auto_stopped: false,
        interrupted: None,
    }
}

fn preview(path: &str) -> RecordingPreviewInfo {
    RecordingPreviewInfo {
        temp_path: path.into(),
        format: RecordFormat::Gif,
        width: 320,
        height: 240,
        duration_ms: 1500,
        fps: 15,
        auto_stopped: false,
    }
}

#[test]
fn control_resize_only_requests_changes() {
    let settings = RecordingSettings::default();
    let mut harness = make_harness(RecordView::new(settings));
    harness.run();
    let compact = harness.state_mut().0.take_size_request().unwrap();
    harness.run();
    assert_eq!(harness.state_mut().0.take_size_request(), None);
    harness
        .state_mut()
        .0
        .sync(None, vec![pending("one")], false, settings);
    let expanded = harness.state_mut().0.take_size_request().unwrap();
    assert!(expanded.y > compact.y);
    harness.run();
    assert_eq!(harness.state_mut().0.take_size_request(), None);
    let view = &mut harness.state_mut().0;
    view.set_expanded(false);
    view.sync(None, vec![pending("one")], false, settings);
    assert_eq!(view.take_size_request(), Some(compact));
}

#[test]
fn recording_phase_pauses_and_stops() {
    let settings = RecordingSettings::default();
    let mut view = RecordView::new(settings);
    view.sync(
        Some(status(RecordingPhase::Recording)),
        Vec::new(),
        false,
        settings,
    );
    let mut harness = make_harness(view);
    harness.run();
    harness.get_by_label(&i18n::t("record.bar.pause")).click();
    harness.get_by_label(&i18n::t("record.bar.stop")).click();
    harness.run();
    assert_eq!(
        harness.state().1,
        vec![RecordCommand::Pause, RecordCommand::Stop]
    );
}

#[test]
fn paused_phase_resumes_and_ready_phase_starts() {
    let settings = RecordingSettings::default();
    let mut view = RecordView::new(settings);
    view.sync(
        Some(status(RecordingPhase::Paused)),
        vec![],
        false,
        settings,
    );
    let mut harness = make_harness(view);
    harness.run();
    harness.get_by_label(&i18n::t("record.bar.resume")).click();
    harness.run();
    assert_eq!(harness.state().1, vec![RecordCommand::Resume]);

    let mut view = RecordView::new(settings);
    view.sync(Some(status(RecordingPhase::Ready)), vec![], false, settings);
    let mut harness = make_harness(view);
    harness.run();
    harness
        .get_by_label(&i18n::t("record.bar.start_ready"))
        .click();
    harness.get_by_label(&i18n::t("record.bar.cancel")).click();
    harness.run();
    assert_eq!(
        harness.state().1,
        vec![RecordCommand::Start, RecordCommand::Stop]
    );
}

#[test]
fn expanded_toggle_emits_once() {
    let settings = RecordingSettings::default();
    let mut view = RecordView::new(settings);
    view.sync(
        Some(status(RecordingPhase::Recording)),
        Vec::new(),
        false,
        settings,
    );
    let mut harness = make_harness(view);
    harness.run();
    // 展开按钮使用文案而非符号：Inter/CJK 子集没有 ▾/▴ 字形。
    harness.get_by_label(&expand_label(false)).click();
    harness.run();
    assert_eq!(harness.state().1, vec![RecordCommand::ToggleExpanded]);
}

#[test]
fn preview_save_and_discard_require_confirmation() {
    let settings = RecordingSettings::default();
    let path = std::env::temp_dir().join(format!(
        "cropmark-record-preview-missing-{}.gif",
        std::process::id()
    ));
    let mut view = RecordView::new(settings);
    view.set_preview(preview(path.to_string_lossy().as_ref()));
    assert!(view.preview().is_some());
    assert!(view.preview().unwrap().error.is_some());
    let (notice, is_error) = view.notice_line().expect("decode failure notice");
    assert!(notice.contains(&i18n::t("record.preview.failed")));
    assert!(is_error);
    let mut harness = make_harness(view);
    harness.run();

    harness.get_by_label(&i18n::t("record.bar.save")).click();
    harness.run();
    assert_eq!(harness.state().1, vec![RecordCommand::SavePreview]);

    harness
        .get_by_label(&i18n::t("record.pending.discard"))
        .click();
    harness.run();
    assert_eq!(
        harness.state().1.len(),
        1,
        "discard must wait for confirmation"
    );
    harness
        .get_by_label(&i18n::t("record.pending.discard_confirm"))
        .click();
    harness.run();
    assert_eq!(
        harness.state().1.last(),
        Some(&RecordCommand::DiscardPreview)
    );
}

#[test]
fn pending_recordings_offer_retry_and_confirmed_discard() {
    let settings = RecordingSettings::default();
    let mut view = RecordView::new(settings);
    view.sync(
        None,
        vec![pending("/tmp/cropmark-pending.mp4")],
        false,
        settings,
    );
    assert!(view.is_expanded());
    assert_eq!(view.pending().len(), 1);
    let mut harness = make_harness(view);
    harness.run();

    harness
        .get_by_label(&i18n::t("record.pending.retry"))
        .click();
    harness.run();
    assert_eq!(
        harness.state().1.last(),
        Some(&RecordCommand::RetrySave(
            "/tmp/cropmark-pending.mp4".into()
        ))
    );

    harness
        .get_by_label(&i18n::t("record.pending.discard"))
        .click();
    harness.run();
    harness
        .get_by_label(&i18n::t("record.pending.discard_confirm"))
        .click();
    harness.run();
    assert_eq!(
        harness.state().1.last(),
        Some(&RecordCommand::DiscardPending(
            "/tmp/cropmark-pending.mp4".into()
        ))
    );
}

#[test]
fn format_and_fps_follow_status_then_settings() {
    let settings = RecordingSettings {
        enabled: true,
        format: RecordFormat::Webp,
        fps: Some(10),
        ..RecordingSettings::default()
    };
    let mut view = RecordView::new(settings);
    assert_eq!(view.format_and_fps(), (RecordFormat::Webp, 10));
    view.sync(
        Some(status(RecordingPhase::Recording)),
        Vec::new(),
        false,
        settings,
    );
    assert_eq!(view.format_and_fps(), (RecordFormat::Mp4, 30));
}

#[test]
fn annotate_toggle_is_available_while_recording() {
    let settings = RecordingSettings::default();
    let mut view = RecordView::new(settings);
    view.sync(
        Some(status(RecordingPhase::Recording)),
        Vec::new(),
        false,
        settings,
    );
    let mut harness = make_harness(view);
    harness.run();
    harness.get_by_label(&i18n::t("record.bar.draw")).click();
    harness.run();
    assert_eq!(
        harness.state().1.last(),
        Some(&RecordCommand::Annotate(true))
    );
}

#[test]
fn control_and_overlay_bounds_follow_monitor_origin() {
    let _guard = lock_hud_context();
    let monitor =
        crate::capture::geometry::MonitorGeom::from_physical("m", 1000, 0, 1920, 1080, 2.0);
    let region = crate::record::RecordRegion::new(100, 100, 400, 300);
    set_hud_context(region, monitor.clone());
    let expected =
        crate::record::native_chrome::plan(region, &monitor).expect("native chrome plan");
    assert_eq!(
        hud_capture_region().expect("capture"),
        region,
        "R6: capture must preserve user region without silent cropping"
    );
    assert_eq!(
        hud_capture_region().expect("capture"),
        expected.capture,
        "HUD capture geometry must match the session planner"
    );
    // 2x DPI 下外扩 3px 逻辑边框（6px 物理像素），逻辑覆盖层矩形四边各外扩 3pt。
    let (x, y, width, height) = overlay_bounds().expect("overlay bounds");
    assert_eq!((x, y, width, height), (547.0, 47.0, 206.0, 156.0));
    assert_eq!(overlay_capture_insets(), (3.0, 3.0, 3.0, 3.0));
    let (x, y, width, height) = control_bounds().expect("control bounds");
    assert_eq!((width, height), (420.0, RECORDING_COMPACT_HEIGHT as f64));
    assert!(x >= 500.0, "control must stay on the monitor: {x}");
    assert!(y >= 0.0 && y + 248.0 <= 540.0);
    clear_hud_context();
    assert!(overlay_bounds().is_none());
    assert!(control_bounds().is_none());
}

#[test]
fn control_manual_drag_position_is_preserved_across_region_resize_and_expand() {
    let _guard = lock_hud_context();
    let monitor = crate::capture::geometry::MonitorGeom::from_physical("m", 0, 0, 1920, 1080, 1.0);
    let region = crate::record::RecordRegion::new(100, 100, 400, 300);
    set_hud_context(region, monitor);
    set_control_manual_position((820.0, 40.0));
    assert_eq!(
        control_bounds(),
        Some((820.0, 40.0, 420.0, RECORDING_COMPACT_HEIGHT as f64))
    );
    // 调整录制框后仍保留用户手动拖放的控制条偏移。
    let updated = update_hud_region(crate::record::RecordRegion::new(120, 140, 480, 320))
        .expect("updated plan");
    assert_eq!(updated.capture, crate::record::RecordRegion::new(120, 140, 480, 320));
    assert_eq!(
        control_bounds(),
        Some((820.0, 40.0, 420.0, RECORDING_COMPACT_HEIGHT as f64))
    );
    assert_eq!(
        control_bounds_for_height(260.0),
        Some((820.0, 40.0, 420.0, 260.0))
    );
    clear_hud_context();
}

#[test]
fn ready_state_switches_format_and_fps_and_preserves_compact_actions() {
    let settings = RecordingSettings::default();
    let mut view = RecordView::new(settings);
    view.sync(Some(status(RecordingPhase::Ready)), vec![], false, settings);
    let mut harness = make_harness(view);
    harness.run();

    // 默认紧凑态收拢格式/帧率选项，点击「选项」展开后可切换。
    assert!(harness.query_by_label("GIF").is_none());
    assert!(harness.query_by_label("15fps").is_none());

    harness.get_by_label(&i18n::t("record.bar.options")).click();
    harness.run();

    harness.get_by_label("GIF").click();
    harness.run();
    assert_eq!(
        harness.state().1.last(),
        Some(&RecordCommand::SetConfig {
            format: RecordFormat::Gif,
            fps: 30,
        })
    );

    harness.get_by_label("15fps").click();
    harness.run();
    assert_eq!(
        harness.state().1.last(),
        Some(&RecordCommand::SetConfig {
            format: RecordFormat::Mp4,
            fps: 15,
        })
    );
}

#[test]
fn long_pending_filename_truncates_without_pushing_actions_off_card() {
    let settings = RecordingSettings::default();
    let mut item = pending("/tmp/very-long-pending.mp4");
    item.file_name = "cropmark-recording-2026-12-22-extremely-long-export-filename-that-must-truncate-cleanly.mp4".into();
    let mut view = RecordView::new(settings);
    view.sync(None, vec![item], false, settings);
    let mut harness = Harness::builder()
        .with_size(egui::vec2(420.0, 260.0))
        .with_context_setup(|context| context.set_fonts(fonts()))
        .build_ui_state(
            |ui, state: &mut TestState| match record_ui(ui, &mut state.0) {
                RecordOutcome::Commands(commands) => state.1.extend(commands),
                RecordOutcome::Close => state.1.push(RecordCommand::Close),
                RecordOutcome::None => {}
            },
            (view, Vec::new()),
        );
    harness.run();
    let bounds = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(420.0, 260.0));
    let retry_rect = harness
        .get_by_label(&i18n::t("record.pending.retry"))
        .rect();
    let discard_rect = harness
        .get_by_label(&i18n::t("record.pending.discard"))
        .rect();
    assert!(
        bounds.contains_rect(retry_rect),
        "retry button {retry_rect:?} must stay inside 420px card"
    );
    assert!(
        bounds.contains_rect(discard_rect),
        "discard button {discard_rect:?} must stay inside 420px card"
    );
}

#[test]
fn cancel_discard_confirm_exits_confirmation_without_discarding() {
    let settings = RecordingSettings::default();
    let mut view = RecordView::new(settings);
    view.sync(
        None,
        vec![pending("/tmp/cropmark-pending-esc.mp4")],
        false,
        settings,
    );
    let mut harness = make_harness(view);
    harness.run();
    harness
        .get_by_label(&i18n::t("record.pending.discard"))
        .click();
    harness.run();
    assert!(harness.state().0.confirming_discard());
    assert!(harness.state_mut().0.cancel_discard_confirm());
    assert!(!harness.state().0.confirming_discard());
    harness.run();
    assert!(
        harness.state().1.is_empty(),
        "cancelling discard confirmation must never emit DiscardPending"
    );
}

#[test]
fn expanded_control_grows_upward_when_placed_above_the_region() {
    let _guard = lock_hud_context();
    let monitor = crate::capture::geometry::MonitorGeom::from_physical("m", 0, 0, 1920, 600, 1.0);
    // 区域下方不够放控制条，上方足够；控制条应向上展开。
    let region = crate::record::RecordRegion::new(200, 320, 600, 260);
    set_hud_context(region, monitor);
    let (x, y, width, height) = control_bounds().expect("control bounds");
    assert_eq!(height, RECORDING_COMPACT_HEIGHT as f64);
    assert!(y + height <= 320.0, "control must stay above the region");
    let (grow_x, grow_y, grow_width, grow_height) =
        control_bounds_for_height(220.0).expect("expanded bounds");
    assert_eq!((grow_x, grow_width), (x, width));
    assert_eq!(grow_height, 220.0);
    assert_eq!(grow_y, y + height - 220.0);
    assert!(grow_y + grow_height <= 320.0);
    clear_hud_context();
}

#[test]
fn border_rects_cover_all_four_edges_and_stay_inside() {
    let size = egui::vec2(200.0, 120.0);
    let rects = border_rects(size, 4.0);
    assert_eq!(rects[0].min.y, 0.0);
    assert_eq!(rects[1].max.x, size.x);
    assert_eq!(rects[2].max.y, size.y);
    assert_eq!(rects[3].min.x, 0.0);
    for rect in rects {
        assert!(rect.width() > 0.0 && rect.height() > 0.0);
        assert!(size.x >= rect.max.x && size.y >= rect.max.y);
    }
    // 区域太小时厚度被收敛，不画成整块。
    let tiny = border_rects(egui::vec2(4.0, 4.0), 4.0);
    assert!(tiny
        .iter()
        .all(|rect| rect.width() <= 4.0 && rect.height() <= 4.0));
}

#[test]
fn border_color_marks_phase_and_annotation_mode() {
    for dark in [false, true] {
        let palette = Palette::new(Accent::Cobalt, dark);
        assert_eq!(
            border_color_for(palette, Some(RecordingPhase::Paused), false),
            palette.warning
        );
        assert_eq!(
            border_color_for(palette, Some(RecordingPhase::Recording), false),
            palette.danger
        );
        assert_eq!(
            border_color_for(palette, Some(RecordingPhase::Recording), true),
            palette.accent
        );
        assert_eq!(
            border_color_for(palette, Some(RecordingPhase::Ready), false),
            palette.accent
        );
    }
    let dark_cobalt = Palette::new(Accent::Cobalt, true);
    assert_eq!(
        border_color(Some(RecordingPhase::Paused), false),
        dark_cobalt.warning
    );
    assert_eq!(
        border_color(Some(RecordingPhase::Recording), true),
        dark_cobalt.accent
    );
}

#[test]
fn paused_and_idle_states_stop_hundred_ms_polling() {
    let settings = RecordingSettings::default();
    let mut view = RecordView::new(settings);
    assert_eq!(repaint_interval(&view), None);

    view.sync(
        Some(status(RecordingPhase::Recording)),
        Vec::new(),
        false,
        settings,
    );
    assert_eq!(
        repaint_interval(&view),
        Some(Duration::from_millis(100)),
        "active recording needs periodic elapsed/pulse updates"
    );

    view.sync(
        Some(status(RecordingPhase::Countdown)),
        Vec::new(),
        false,
        settings,
    );
    assert_eq!(
        repaint_interval(&view),
        Some(Duration::from_millis(100)),
        "countdown needs periodic remaining updates"
    );

    for static_phase in [
        RecordingPhase::Paused,
        RecordingPhase::Ready,
        RecordingPhase::Finished,
        RecordingPhase::Failed,
    ] {
        view.sync(Some(status(static_phase)), Vec::new(), false, settings);
        assert_eq!(
            repaint_interval(&view),
            None,
            "{static_phase:?} must not poll every 100ms"
        );
    }
}

#[test]
fn border_view_stops_repaint_polling_when_paused() {
    let mut border = border_view();
    border.set_phase(Some(RecordingPhase::Recording));
    assert_eq!(
        border::repaint_interval(&border),
        Some(Duration::from_millis(250))
    );
    border.set_phase(Some(RecordingPhase::Countdown));
    assert_eq!(
        border::repaint_interval(&border),
        Some(Duration::from_millis(50))
    );
    border.set_phase(Some(RecordingPhase::Paused));
    assert_eq!(
        border::repaint_interval(&border),
        None,
        "paused border must stop 250ms periodic repaints"
    );
    border.set_interactive(true);
    assert_eq!(
        border::repaint_interval(&border),
        Some(Duration::from_millis(100))
    );
}

#[test]
fn recording_bar_toggles_click_highlight_and_keystrokes_mid_session() {
    let settings = RecordingSettings::default();
    let mut view = RecordView::new(settings);
    view.sync(
        Some(status(RecordingPhase::Recording)),
        Vec::new(),
        false,
        settings,
    );
    let mut harness = make_harness(view);
    harness.run();

    // 默认紧凑态收拢点击/按键叠加开关，点击「选项」按需展开。
    assert!(harness.query_by_label(&i18n::t("record.bar.clicks")).is_none());
    assert!(harness.query_by_label(&i18n::t("record.bar.keys")).is_none());

    harness.get_by_label(&i18n::t("record.bar.options")).click();
    harness.run();

    let clicks_supported = crate::record::input_overlay::clicks_supported();
    let keys_supported = crate::record::input_overlay::keystrokes_supported();
    harness.get_by_label(&i18n::t("record.bar.clicks")).click();
    harness.get_by_label(&i18n::t("record.bar.keys")).click();
    harness.run();
    assert_eq!(
        harness
            .state()
            .1
            .contains(&RecordCommand::SetHighlightClicks(true)),
        clicks_supported
    );
    assert_eq!(
        harness
            .state()
            .1
            .contains(&RecordCommand::SetShowKeystrokes(true)),
        keys_supported
    );
}

fn seeded_annotation() -> crate::annotate::Annotation {
    crate::annotate::Annotation::Rect {
        x: 12.0,
        y: 16.0,
        width: 40.0,
        height: 24.0,
        color: "#e5484d".into(),
        stroke_width: None,
        filled: false,
        dashed: false,
    }
}

fn border_view() -> BorderView {
    let mut view = BorderView::new();
    view.set_context(Some(crate::record::hud::HudRegion {
        x: 0,
        y: 0,
        width: 640,
        height: 480,
        scale: 2.0,
    }));
    view
}

#[test]
fn border_view_keeps_selection_annotations_when_leaving_annotation_mode() {
    let mut view = border_view();
    view.seed_annotations(vec![seeded_annotation()]);
    view.set_interactive(true);
    assert!(view.interactive());
    assert_eq!(view.annotations().len(), 1);
    view.set_interactive(false);
    assert_eq!(
        view.annotations().len(),
        1,
        "leaving annotation mode must not erase selection annotations"
    );
}

#[test]
fn border_view_only_seeds_annotations_outside_annotation_mode() {
    let mut view = border_view();
    view.set_interactive(true);
    view.seed_annotations(vec![seeded_annotation()]);
    assert!(
        view.annotations().is_empty(),
        "background sync must not overwrite in-progress edits"
    );
    view.set_interactive(false);
    view.seed_annotations(vec![seeded_annotation()]);
    assert_eq!(view.annotations().len(), 1);
}

#[test]
fn finish_annotating_emits_the_seeded_annotations() {
    let mut view = border_view();
    view.set_phase(Some(RecordingPhase::Recording));
    view.seed_annotations(vec![seeded_annotation()]);
    view.set_interactive(true);
    let mut harness = make_border_harness(view);
    harness.run();
    harness
        .get_by_label(&i18n::t("record.bar.draw_done"))
        .click();
    harness.run();
    assert!(harness.state().1.contains(&RecordCommand::Annotate(false)));
    let annotations = harness
        .state()
        .1
        .iter()
        .find_map(|command| match command {
            RecordCommand::SetAnnotations(annotations) => Some(annotations.clone()),
            _ => None,
        })
        .expect("finish must send annotations");
    assert_eq!(annotations.len(), 1);
}

#[test]
fn border_toolbar_uses_localized_labels() {
    let mut view = border_view();
    view.set_phase(Some(RecordingPhase::Recording));
    view.set_interactive(true);
    let mut harness = make_border_harness(view);
    harness.run();
    assert!(harness
        .query_by_label(&i18n::t("selection.tool.rect"))
        .is_some());
    assert!(harness
        .query_by_label(&i18n::t("selection.tool.arrow"))
        .is_some());
    assert!(harness
        .query_by_label(&i18n::t("selection.tool.undo"))
        .is_some());
}

#[test]
fn native_capabilities_match_platform_content_protection() {
    let capabilities = native_capabilities();
    assert_eq!(
        capabilities.capture_protection,
        crate::platform::window_effects::content_protection_supported()
    );
}

#[test]
fn border_ready_handles_and_drag_resize_stay_clamped_and_even() {
    use super::border::{apply_ready_drag, hit_ready_handle, ReadyHandle};
    use crate::record::RecordRegion;

    let capture = egui::Rect::from_min_size(egui::pos2(3.0, 3.0), egui::vec2(200.0, 120.0));
    assert_eq!(
        hit_ready_handle(capture, capture.left_top()),
        Some(ReadyHandle::NorthWest)
    );
    assert_eq!(
        hit_ready_handle(capture, capture.right_bottom()),
        Some(ReadyHandle::SouthEast)
    );
    assert_eq!(
        hit_ready_handle(capture, egui::pos2(103.0, capture.top())),
        Some(ReadyHandle::North)
    );
    assert_eq!(
        hit_ready_handle(capture, egui::pos2(capture.right(), 63.0)),
        Some(ReadyHandle::East)
    );
    assert_eq!(
        hit_ready_handle(capture, capture.center()),
        Some(ReadyHandle::Move)
    );

    let start = RecordRegion::new(100, 100, 400, 300);
    let moved = apply_ready_drag(start, ReadyHandle::Move, (25, -30), Some((1920, 1080)), 1.0);
    assert_eq!(moved, RecordRegion::new(125, 70, 400, 300));

    let resized = apply_ready_drag(
        start,
        ReadyHandle::SouthEast,
        (51, 33),
        Some((1920, 1080)),
        1.0,
    );
    assert_eq!(resized, RecordRegion::new(100, 100, 450, 332));
    assert_eq!(resized.width % 2, 0);
    assert_eq!(resized.height % 2, 0);

    // 拖到显示器左上外侧时自动钳制不越界。
    let clamped = apply_ready_drag(start, ReadyHandle::Move, (-500, -500), Some((1920, 1080)), 1.0);
    assert_eq!(clamped, RecordRegion::new(0, 0, 400, 300));
}

#[test]
fn border_toolbar_supports_pen_highlighter_clear_and_disables_empty_undo() {
    use super::border::BorderTool;

    let mut view = border_view();
    view.set_phase(Some(RecordingPhase::Recording));
    view.set_interactive(true);
    let mut harness = make_border_harness(view);
    harness.run();

    // 空栈时点击撤销与清空均被禁用，不产生 SetAnnotations。
    harness.get_by_label(&i18n::t("selection.tool.undo")).click();
    harness.get_by_label(&i18n::t("record.overlay.clear")).click();
    harness.run();
    assert!(harness.state().1.is_empty());

    // 切换画笔与荧光笔工具。
    harness.get_by_label(&i18n::t("selection.tool.pen")).click();
    harness.run();
    assert_eq!(harness.state().0.tool(), BorderTool::Pen);
    harness
        .get_by_label(&i18n::t("selection.tool.highlighter"))
        .click();
    harness.run();
    assert_eq!(harness.state().0.tool(), BorderTool::Highlighter);

    // 存在标注后清空生效并发射空标注列表。
    harness.state_mut().0.set_interactive(false);
    harness.state_mut().0.seed_annotations(vec![seeded_annotation()]);
    harness.state_mut().0.set_interactive(true);
    harness.run();
    harness.get_by_label(&i18n::t("record.overlay.clear")).click();
    harness.run();
    assert!(harness.state().0.annotations().is_empty());
    assert_eq!(
        harness.state().1.last(),
        Some(&RecordCommand::SetAnnotations(Vec::new()))
    );
}

#[test]
fn border_countdown_and_all_fifteen_annotation_variants_render_cleanly() {
    use crate::annotate::{Annotation, Point};

    let all_variants = vec![
        Annotation::Arrow {
            from: Point { x: 10.0, y: 10.0 },
            to: Point { x: 80.0, y: 40.0 },
            color: "#e5484d".into(),
            stroke_width: Some(3.0),
            bidirectional: false,
            curve_offset: None,
        },
        Annotation::Line {
            from: Point { x: 10.0, y: 50.0 },
            to: Point { x: 80.0, y: 50.0 },
            color: "#3b82f6".into(),
            stroke_width: Some(2.0),
            dashed: false,
        },
        Annotation::Rect {
            x: 20.0,
            y: 20.0,
            width: 50.0,
            height: 30.0,
            color: "#22c55e".into(),
            stroke_width: Some(2.0),
            filled: true,
            dashed: false,
        },
        Annotation::Ellipse {
            x: 90.0,
            y: 20.0,
            width: 50.0,
            height: 30.0,
            color: "#f59e0b".into(),
            stroke_width: Some(2.0),
            filled: false,
            dashed: false,
        },
        Annotation::Mosaic {
            x: 150.0,
            y: 20.0,
            width: 40.0,
            height: 30.0,
            block: 12,
        },
        Annotation::Blur {
            x: 200.0,
            y: 20.0,
            width: 40.0,
            height: 30.0,
            sigma: 8.0,
        },
        Annotation::Spotlight {
            x: 20.0,
            y: 70.0,
            width: 60.0,
            height: 40.0,
            dim: 0.5,
        },
        Annotation::Magnifier {
            x: 100.0,
            y: 70.0,
            width: 40.0,
            height: 40.0,
            zoom: 2.0,
            color: "#3b82f6".into(),
        },
        Annotation::Erase {
            x: 140.0,
            y: 70.0,
            width: 30.0,
            height: 20.0,
            color: None,
        },
        Annotation::Highlighter {
            points: vec![Point { x: 10.0, y: 120.0 }, Point { x: 90.0, y: 120.0 }],
            color: "#f59e0b".into(),
            stroke_width: Some(14.0),
        },
        Annotation::Pen {
            points: vec![Point { x: 10.0, y: 140.0 }, Point { x: 60.0, y: 160.0 }],
            color: "#a855f7".into(),
            stroke_width: Some(3.0),
        },
        Annotation::Text {
            x: 100.0,
            y: 120.0,
            text: "Hello".into(),
            color: "#ffffff".into(),
            size: 16.0,
            background: true,
        },
        Annotation::Number {
            x: 200.0,
            y: 120.0,
            value: 1,
            color: "#e5484d".into(),
            size: 18.0,
        },
        Annotation::Bubble {
            x: 240.0,
            y: 100.0,
            width: 72.0,
            height: 44.0,
            text: "Note".into(),
            color: "#18181b".into(),
            size: 14.0,
            tail: None,
        },
        Annotation::Sticker {
            x: 260.0,
            y: 40.0,
            width: 32.0,
            height: 32.0,
            sticker: "check".into(),
        },
    ];

    let mut view = border_view();
    view.set_layout(Some((1920, 1080)), (0.0, 0.0), (3.0, 3.0, 3.0, 3.0), true);
    view.set_phase(Some(RecordingPhase::Countdown));
    view.set_countdown_ms(Some(2400));
    view.seed_annotations(all_variants);

    let ctx = egui::Context::default();
    ctx.set_fonts(fonts());
    let mut output = ctx.run_ui(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(326.0, 246.0),
            )),
            ..Default::default()
        },
        |ui| {
            egui::CentralPanel::default()
                .frame(egui::Frame::NONE)
                .show(ui, |ui| {
                    let _ = border_ui(ui, &mut view);
                });
        },
    );
    output.textures_delta.clear();
    assert!(
        !output.shapes.is_empty(),
        "countdown + 15 annotation variants should produce visible shapes"
    );
}

#[test]
fn countdown_label_shows_remaining_seconds() {
    assert_eq!(countdown_seconds(3000), 3);
    assert_eq!(countdown_seconds(2999), 3);
    assert_eq!(countdown_seconds(1), 1);
    assert_eq!(countdown_seconds(0), 1);
    let mut status = status(RecordingPhase::Countdown);
    status.countdown_ms = Some(2400);
    let settings = RecordingSettings::default();
    let mut view = RecordView::new(settings);
    view.sync(Some(status), Vec::new(), false, settings);
    let label = view.phase_label().expect("countdown label");
    assert!(label.contains('3'), "countdown label was {label}");
}

fn finished_output(auto_stopped: bool, interrupted: Option<&str>) -> RecordingOutput {
    RecordingOutput {
        format: RecordFormat::Gif,
        temp_path: std::path::PathBuf::new(),
        width: 320,
        height: 240,
        frame_count: 10,
        duration_ms: 1500,
        fps: 15,
        auto_stopped,
        interrupted: interrupted.map(str::to_owned),
    }
}

#[test]
fn stop_notice_explains_auto_stop_and_interruption() {
    assert!(stop_notice(&finished_output(false, None)).is_none());
    let (auto, is_error) = stop_notice(&finished_output(true, None)).expect("auto stop");
    assert!(!is_error);
    assert_eq!(auto, i18n::t("toast.recording_auto_stopped"));
    let (interrupted, is_error) =
        stop_notice(&finished_output(false, Some("capture failed"))).expect("interrupted");
    assert!(is_error);
    assert!(interrupted.contains("capture failed"));
    assert!(interrupted.contains(&i18n::t("record.status.failed")));
}

#[test]
fn auto_stopped_preview_offers_discard_and_reports_reason() {
    let settings = RecordingSettings::default();
    let path = std::env::temp_dir().join(format!(
        "cropmark-record-autostop-missing-{}.gif",
        std::process::id()
    ));
    let mut info = preview(path.to_string_lossy().as_ref());
    info.auto_stopped = true;
    let mut view = RecordView::new(settings);
    view.set_preview(info);
    // 这里只验证“自动停止”提示与丢弃入口；缺失临时文件的解码错误优先于
    // 自动停止说明（真实停止时文件存在且可解码）。
    view.preview.as_mut().expect("preview").error = None;
    view.sync(None, Vec::new(), false, settings);
    let (notice, is_error) = view.notice_line().expect("auto-stop notice");
    assert!(!is_error);
    assert_eq!(notice, i18n::t("toast.recording_auto_stopped"));
    let mut harness = make_harness(view);
    harness.run();
    assert!(harness
        .query_by_label(&i18n::t("record.bar.save"))
        .is_some());
    harness
        .get_by_label(&i18n::t("record.pending.discard"))
        .click();
    harness.run();
    harness
        .get_by_label(&i18n::t("record.pending.discard_confirm"))
        .click();
    harness.run();
    assert_eq!(
        harness.state().1.last(),
        Some(&RecordCommand::DiscardPreview)
    );
}

#[test]
fn border_recording_chrome_stays_outside_capture_rect() {
    use crate::record::native_chrome::BORDER_LOGICAL;

    let border = BORDER_LOGICAL as f32;
    for (capture_w, capture_h) in [(360.0f32, 240.0f32), (200.0f32, 180.0f32)] {
        let overlay_w = capture_w + border * 2.0;
        let overlay_h = capture_h + border * 2.0;
        let mut view = BorderView::new();
        view.set_context(Some(crate::record::hud::HudRegion {
            x: 40,
            y: 40,
            width: capture_w as u32,
            height: capture_h as u32,
            scale: 1.0,
        }));
        view.set_layout(
            Some((1920, 1080)),
            (40.0 - f64::from(border), 40.0 - f64::from(border)),
            (border, border, border, border),
            false,
        );
        view.set_phase(Some(RecordingPhase::Recording));
        view.set_interactive(false);

        let ctx = egui::Context::default();
        ctx.set_fonts(fonts());
        let raw_input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(overlay_w, overlay_h),
            )),
            ..Default::default()
        };
        let mut output = ctx.run_ui(raw_input, |ui| {
            egui::CentralPanel::default()
                .frame(egui::Frame::NONE)
                .show(ui, |ui| {
                    let _ = border_ui(ui, &mut view);
                });
        });
        output.textures_delta.clear();

        let capture_interior = egui::Rect::from_min_max(
            egui::Pos2::new(border, border),
            egui::Pos2::new(overlay_w - border, overlay_h - border),
        );
        let primitives = ctx.tessellate(output.shapes, 1.0);
        for clipped in primitives {
            let egui::epaint::Primitive::Mesh(mesh) = clipped.primitive else {
                continue;
            };
            for tri in mesh.indices.chunks_exact(3) {
                let verts = [
                    mesh.vertices[tri[0] as usize],
                    mesh.vertices[tri[1] as usize],
                    mesh.vertices[tri[2] as usize],
                ];
                let opaque: Vec<egui::Pos2> = verts
                    .iter()
                    .filter(|v| v.color.a() > 0)
                    .map(|v| v.pos)
                    .collect();
                if opaque.is_empty() {
                    continue;
                }
                let tri_bounds = egui::Rect::from_points(&opaque);
                let painted = tri_bounds.intersect(clipped.clip_rect);
                if !painted.is_positive() {
                    continue;
                }
                let overlap = painted.intersect(capture_interior);
                assert!(
                    !overlap.is_positive(),
                    "outward border leaked into capture interior {capture_interior:?} on {capture_w}x{capture_h}: painted={painted:?}, overlap={overlap:?}"
                );
            }
        }
    }
}

#[test]
fn border_ready_drag_does_not_feedback_loop_when_overlay_origin_shifts() {
    use crate::record::native_chrome::BORDER_LOGICAL;
    use crate::record::RecordRegion;

    let border = BORDER_LOGICAL as f32;
    let run_frame = |ctx: &egui::Context,
                     view: &mut BorderView,
                     overlay_size: egui::Vec2,
                     events: Vec<egui::Event>|
     -> Vec<RecordCommand> {
        let raw_input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, overlay_size)),
            events,
            ..Default::default()
        };
        let mut emitted = Vec::new();
        let mut output = ctx.run_ui(raw_input, |ui| {
            egui::CentralPanel::default()
                .frame(egui::Frame::NONE)
                .show(ui, |ui| {
                    if let Some(commands) = border_ui(ui, view) {
                        emitted.extend(commands);
                    }
                });
        });
        output.textures_delta.clear();
        emitted
    };

    // 1. 无头/Wayland 路径（未注入 pointer_screen）：拖动 Move 后窗口原点随 place_record_overlay
    // 平移，连续合成重绘在局部指针未变时绝不再发射 UpdateRegion。
    {
        let start = RecordRegion::new(200, 160, 400, 300);
        let mut view = BorderView::new();
        view.set_context(Some(crate::record::hud::HudRegion {
            x: start.x,
            y: start.y,
            width: start.width,
            height: start.height,
            scale: 1.0,
        }));
        view.set_layout(
            Some((1920, 1080)),
            (f64::from(start.x) - f64::from(border), f64::from(start.y) - f64::from(border)),
            (border, border, border, border),
            true,
        );
        view.set_phase(Some(RecordingPhase::Ready));

        let ctx = egui::Context::default();
        ctx.set_fonts(fonts());
        let overlay_size = egui::vec2(start.width as f32 + border * 2.0, start.height as f32 + border * 2.0);
        let center = egui::pos2(overlay_size.x * 0.5, overlay_size.y * 0.5);

        // 首帧完成布局，把录制框矩形注册进 egui 命中树。
        assert!(run_frame(&ctx, &mut view, overlay_size, Vec::new()).is_empty());

        // 按下开始拖拽。
        let cmds = run_frame(
            &ctx,
            &mut view,
            overlay_size,
            vec![
                egui::Event::PointerMoved(center),
                egui::Event::PointerButton {
                    pos: center,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        );
        assert!(cmds.is_empty(), "press alone should not move region");
        assert!(view.is_ready_dragging());

        // 指针右移 14px、下移 10px -> 发射一次 UpdateRegion。
        let moved_local = center + egui::vec2(14.0, 10.0);
        let cmds = run_frame(
            &ctx,
            &mut view,
            overlay_size,
            vec![egui::Event::PointerMoved(moved_local)],
        );
        let expected = RecordRegion::new(214, 170, 400, 300);
        assert_eq!(cmds, vec![RecordCommand::UpdateRegion(expected)]);

        // 模拟 place_record_overlay：窗口原点平移 (+14, +10)，随后两次合成重绘无新指针事件。
        view.set_context(Some(crate::record::hud::HudRegion {
            x: expected.x,
            y: expected.y,
            width: expected.width,
            height: expected.height,
            scale: 1.0,
        }));
        view.set_layout(
            Some((1920, 1080)),
            (
                f64::from(expected.x) - f64::from(border),
                f64::from(expected.y) - f64::from(border),
            ),
            (border, border, border, border),
            true,
        );
        for frame in 0..3 {
            let synthetic = run_frame(&ctx, &mut view, overlay_size, Vec::new());
            assert!(
                synthetic.is_empty(),
                "synthetic redraw #{frame} after overlay_origin shift must not emit UpdateRegion, got {synthetic:?}"
            );
        }
    }

    // 2. 宿主事件同步屏幕坐标路径（set_pointer_screen）：拖拽 NorthWest 左上角既改变原点又改变尺寸；
    // 合成重绘不发漂移命令，且在恒速拖动（局部坐标碰巧不变、仅屏幕坐标前进）时仍能持续平滑更新。
    {
        let start = RecordRegion::new(200, 160, 400, 300);
        let origin0 = (
            f64::from(start.x) - f64::from(border),
            f64::from(start.y) - f64::from(border),
        );
        let mut view = BorderView::new();
        view.set_context(Some(crate::record::hud::HudRegion {
            x: start.x,
            y: start.y,
            width: start.width,
            height: start.height,
            scale: 1.0,
        }));
        view.set_layout(
            Some((1920, 1080)),
            origin0,
            (border, border, border, border),
            true,
        );
        view.set_phase(Some(RecordingPhase::Ready));

        let ctx = egui::Context::default();
        ctx.set_fonts(fonts());
        let overlay_size0 = egui::vec2(start.width as f32 + border * 2.0, start.height as f32 + border * 2.0);
        let nw_local = egui::pos2(border, border);
        let nw_screen0 = egui::pos2(origin0.0 as f32 + nw_local.x, origin0.1 as f32 + nw_local.y);
        view.set_pointer_screen(Some(nw_screen0));

        // 首帧完成布局，把录制框矩形注册进 egui 命中树。
        assert!(run_frame(&ctx, &mut view, overlay_size0, Vec::new()).is_empty());

        let cmds = run_frame(
            &ctx,
            &mut view,
            overlay_size0,
            vec![
                egui::Event::PointerMoved(nw_local),
                egui::Event::PointerButton {
                    pos: nw_local,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        );
        assert!(cmds.is_empty());

        // 向右下方拖 20px, 12px 缩小左上角。
        let step1_local = nw_local + egui::vec2(20.0, 12.0);
        let step1_screen = nw_screen0 + egui::vec2(20.0, 12.0);
        view.set_pointer_screen(Some(step1_screen));
        let cmds = run_frame(
            &ctx,
            &mut view,
            overlay_size0,
            vec![egui::Event::PointerMoved(step1_local)],
        );
        let expected1 = RecordRegion::new(220, 172, 380, 288);
        assert_eq!(cmds, vec![RecordCommand::UpdateRegion(expected1)]);

        // 模拟 place_record_overlay 移窗并缩窗后触发合成重绘：无进一步 UpdateRegion。
        let origin1 = (
            f64::from(expected1.x) - f64::from(border),
            f64::from(expected1.y) - f64::from(border),
        );
        let overlay_size1 = egui::vec2(
            expected1.width as f32 + border * 2.0,
            expected1.height as f32 + border * 2.0,
        );
        view.set_context(Some(crate::record::hud::HudRegion {
            x: expected1.x,
            y: expected1.y,
            width: expected1.width,
            height: expected1.height,
            scale: 1.0,
        }));
        view.set_layout(
            Some((1920, 1080)),
            origin1,
            (border, border, border, border),
            true,
        );
        let synthetic = run_frame(&ctx, &mut view, overlay_size1, Vec::new());
        assert!(
            synthetic.is_empty(),
            "synthetic redraw after NorthWest resize must not loop, got {synthetic:?}"
        );

        // 继续同速拖动 (+20, +12)：窗口局部坐标仍为 step1_local，但屏幕坐标前进。
        let step2_screen = step1_screen + egui::vec2(20.0, 12.0);
        view.set_pointer_screen(Some(step2_screen));
        let cmds = run_frame(
            &ctx,
            &mut view,
            overlay_size1,
            vec![egui::Event::PointerMoved(step1_local)],
        );
        let expected2 = RecordRegion::new(240, 184, 360, 276);
        assert_eq!(cmds, vec![RecordCommand::UpdateRegion(expected2)]);
    }
}

#[test]
fn ready_and_expanded_control_bounds_preserve_height_and_upward_placement_across_region_update() {
    let _guard = lock_hud_context();
    let monitor = crate::capture::geometry::MonitorGeom::from_physical("m", 0, 0, 1920, 640, 1.0);
    // 区域贴近底部，控制条必须外置在区域上方并向上展开，绝不侵入捕获区。
    let initial = crate::record::RecordRegion::new(240, 360, 600, 260);
    set_hud_context(initial, monitor);

    let settings = RecordingSettings::default();
    let mut view = RecordView::new(settings);
    view.sync(Some(status(RecordingPhase::Ready)), vec![], false, settings);
    assert_eq!(view.desired_height(), READY_COMPACT_HEIGHT);

    // 首次消费尺寸请求，缓存 last_requested_size = (420, 128)。
    assert_eq!(
        view.take_size_request(),
        Some(egui::vec2(CONTROL_WIDTH, READY_COMPACT_HEIGHT))
    );
    assert_eq!(view.take_size_request(), None);

    // 就绪态拖动/缩放录制框后，用 desired_height() 重新定位控制条应保留 128px 高度并向上贴合。
    let resized = crate::record::RecordRegion::new(260, 340, 640, 280);
    let plan = update_hud_region(resized).expect("updated plan");
    assert_eq!(plan.capture, resized);
    let (_, ready_y, ready_w, ready_h) =
        control_bounds_for_height(view.desired_height()).expect("ready bounds");
    assert_eq!(ready_w, f64::from(CONTROL_WIDTH));
    assert_eq!(ready_h, f64::from(READY_COMPACT_HEIGHT));
    assert!(
        ready_y + ready_h <= f64::from(resized.y),
        "ready control bar ({ready_y}..{}) must stay above resized capture top {}",
        ready_y + ready_h,
        resized.y
    );

    // 展开态下再次调整录制框：保留展开高度且依然向上对齐、不侵占捕获区。
    view.set_expanded(true);
    view.note("notice", false);
    let expanded_h = view.desired_height();
    assert!(expanded_h > READY_COMPACT_HEIGHT);
    let resized2 = crate::record::RecordRegion::new(280, 350, 620, 260);
    update_hud_region(resized2).expect("updated plan 2");
    let (_, exp_y, _, exp_h) =
        control_bounds_for_height(view.desired_height()).expect("expanded bounds");
    assert_eq!(exp_h, f64::from(expanded_h));
    assert!(
        exp_y + exp_h <= f64::from(resized2.y),
        "expanded control bar ({exp_y}..{}) must stay above capture top {}",
        exp_y + exp_h,
        resized2.y
    );

    clear_hud_context();
}

#[test]
fn park_preview_replaces_and_cleans_old_temp_file_and_clear_removes_active() {
    let _guard = lock_hud_context();
    clear_parked_preview();
    let dir = std::env::temp_dir().join(format!(
        "cropmark-park-preview-test-{}",
        std::process::id()
    ));
    let _ = std::fs::create_dir_all(&dir);
    let path_a = dir.join("a.mp4");
    let path_b = dir.join("b.mp4");
    std::fs::write(&path_a, b"first").expect("write a");
    std::fs::write(&path_b, b"second").expect("write b");

    let make_output = |path: PathBuf| RecordingOutput {
        format: RecordFormat::Mp4,
        temp_path: path,
        width: 160,
        height: 120,
        frame_count: 10,
        duration_ms: 1000,
        fps: 10,
        auto_stopped: false,
        interrupted: None,
    };

    park_preview(make_output(path_a.clone()));
    assert!(path_a.exists());

    // 覆盖不同路径的暂存预览必须立即删除旧临时文件。
    park_preview(make_output(path_b.clone()));
    assert!(!path_a.exists(), "replaced parked preview temp file must be deleted");
    assert!(path_b.exists());

    // 同一路径重复 park 不得误删当前文件。
    park_preview(make_output(path_b.clone()));
    assert!(path_b.exists());

    // clear_parked_preview 彻底删除活跃暂存文件。
    clear_parked_preview();
    assert!(!path_b.exists(), "clear_parked_preview must delete active temp file");
    assert!(parked_preview().is_none());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn record_control_420px_bounds_have_no_horizontal_or_vertical_clipping_in_zh_and_en() {
    use crate::capture::buffer::{accept_buffer, RawBuffer};
    use crate::i18n::Language;
    use crate::record::{RecordConfig, RecordRegion};

    let make_sized_harness = |view: RecordView, height: f32| {
        Harness::builder()
            .with_size(egui::vec2(CONTROL_WIDTH, height))
            .with_context_setup(|context| context.set_fonts(fonts()))
            .build_ui_state(
                |ui, state: &mut TestState| match record_ui(ui, &mut state.0) {
                    RecordOutcome::Commands(commands) => state.1.extend(commands),
                    RecordOutcome::Close => state.1.push(RecordCommand::Close),
                    RecordOutcome::None => {}
                },
                (view, Vec::new()),
            )
    };

    let assert_inside = |label: &str, rect: egui::Rect, height: f32, ctx: &str| {
        assert!(
            rect.left() >= 0.0 && rect.right() <= CONTROL_WIDTH + 0.5,
            "{ctx}: '{label}' horizontally overflows 420px bar: {rect:?}"
        );
        assert!(
            rect.top() >= 0.0 && rect.bottom() <= height + 0.5,
            "{ctx}: '{label}' vertically clips inside {height}px height: {rect:?}"
        );
    };

    // 构造真实短视频用于展开预览裁剪态测试（含 Reset 按钮与全部导出档位）。
    let region = RecordRegion::new(0, 0, 96, 64);
    let config = RecordConfig {
        format: RecordFormat::Gif,
        fps: 10,
        quality: 75,
        max_duration_ms: 2_000,
        ..RecordConfig::default()
    };
    let mut enc = crate::record::encoder::open(&config, region).expect("open gif");
    let clip_path = enc.temp_path().to_path_buf();
    let frame = accept_buffer(RawBuffer::ready(
        96,
        64,
        [80u8, 120, 200, 255].repeat(96 * 64),
    ))
    .expect("frame");
    for i in 0..6u64 {
        enc.push(&frame, i * 100).expect("push");
    }
    enc.finish(600).expect("finish");

    let settings = RecordingSettings::default();
    for lang in [Language::ZhCn, Language::En] {
        // 0) 就绪态（Ready）：紧凑态仅 Start/Cancel/Options，展开选项后格式/帧率与 Clicks/Keys 均不越界
        {
            let mut view = RecordView::new(settings);
            view.set_test_language(lang);
            view.sync(
                Some(status(RecordingPhase::Ready)),
                Vec::new(),
                false,
                settings,
            );
            let h = view.desired_height();
            let mut harness = make_sized_harness(view, h);
            harness.run();
            let ctx = format!("{lang:?} ready compact");
            for key in [
                "record.bar.start_ready",
                "record.bar.cancel",
                "record.bar.options",
            ] {
                let label = i18n::tr(lang, key);
                let rect = harness.get_by_label(&label).rect();
                assert_inside(&label, rect, h, &ctx);
            }

            // 展开选项后调整视口为新 desired_height，验证全部选项行不越界。
            harness
                .get_by_label(&i18n::tr(lang, "record.bar.options"))
                .click();
            harness.run();
            let opt_h = harness.state().0.desired_height();
            harness.set_size(egui::vec2(CONTROL_WIDTH, opt_h));
            harness.run();
            let opt_ctx = format!("{lang:?} ready options");
            for key in ["record.bar.clicks", "record.bar.keys"] {
                let label = i18n::tr(lang, key);
                let rect = harness.get_by_label(&label).rect();
                assert_inside(&label, rect, opt_h, &opt_ctx);
            }
            for pill in ["MP4", "GIF", "WebP", "10fps", "15fps", "30fps"] {
                let rect = harness.get_by_label(pill).rect();
                assert_inside(pill, rect, opt_h, &opt_ctx);
            }
        }

        // 1) 普通录制 + 2) 实时标注（interactive=true，"Finish annotating" 最宽）
        for interactive in [false, true] {
            let mut view = RecordView::new(settings);
            view.set_test_language(lang);
            view.sync(
                Some(status(RecordingPhase::Recording)),
                Vec::new(),
                interactive,
                settings,
            );
            let h = view.desired_height();
            let mut harness = make_sized_harness(view, h);
            harness.run();
            let ctx = format!("{lang:?} recording(interactive={interactive})");
            assert!(
                harness
                    .query_by_label(&i18n::tr(lang, "record.hud.keys_hint"))
                    .is_none(),
                "{ctx}: keys_hint should not permanently occupy the compact bar"
            );
            for key in [
                "record.bar.pause",
                "record.bar.stop",
                if interactive {
                    "record.bar.draw_done"
                } else {
                    "record.bar.draw"
                },
                "record.bar.options",
            ] {
                let label = i18n::tr(lang, key);
                let rect = harness.get_by_label(&label).rect();
                assert_inside(&label, rect, h, &ctx);
            }

            harness
                .get_by_label(&i18n::tr(lang, "record.bar.options"))
                .click();
            harness.run();
            let opt_h = harness.state().0.desired_height();
            harness.set_size(egui::vec2(CONTROL_WIDTH, opt_h));
            harness.run();
            let opt_ctx = format!("{lang:?} recording options(interactive={interactive})");
            for key in ["record.bar.clicks", "record.bar.keys"] {
                let label = i18n::tr(lang, key);
                let rect = harness.get_by_label(&label).rect();
                assert_inside(&label, rect, opt_h, &opt_ctx);
            }
        }

        // 3) 展开预览 + 裁剪态（含 Set start / Set end / Reset / 缩放 / 画质档位，且无重复 GIF 独立角标）
        let mut view = RecordView::new(settings);
        view.set_test_language(lang);
        view.set_preview(RecordingPreviewInfo {
            temp_path: clip_path.to_string_lossy().into_owned(),
            format: RecordFormat::Gif,
            width: 96,
            height: 64,
            duration_ms: 600,
            fps: 10,
            auto_stopped: false,
        });
        if let Some(video) = view.preview.as_mut().and_then(|p| p.video.as_mut()) {
            video.playback_mut().set_trim_range_ms(100, 500);
        }
        let h = view.desired_height();
        let mut harness = make_sized_harness(view, h);
        harness.run();
        let ctx = format!("{lang:?} expanded trimmed preview");
        assert!(
            harness.query_by_label("GIF").is_none(),
            "{ctx}: VideoView inside RecordView should not show a duplicate GIF badge"
        );
        for key in [
            "record.bar.save",
            "record.pending.discard",
            "record.trim.set_start",
            "record.trim.set_end",
            "record.trim.reset",
            "settings.export.quality.high",
            "settings.export.quality.medium",
            "settings.export.quality.low",
        ] {
            let label = i18n::tr(lang, key);
            let rect = harness.get_by_label(&label).rect();
            assert_inside(&label, rect, h, &ctx);
        }
        for scale_label in ["100%", "75%", "50%"] {
            let rect = harness.get_by_label(scale_label).rect();
            assert_inside(scale_label, rect, h, &ctx);
        }
        let est_text = format!(
            "96×64 · ~{}",
            crate::record::save::format_file_size(
                harness
                    .state()
                    .0
                    .preview
                    .as_ref()
                    .and_then(|p| p.video.as_ref())
                    .map(VideoView::estimated_bytes)
                    .unwrap_or(0)
            )
        );
        let est_rect = harness.get_by_label(&est_text).rect();
        assert_inside(&est_text, est_rect, h, &ctx);
    }

    let _ = std::fs::remove_file(&clip_path);
}

#[test]
fn record_control_window_initial_size_fits_two_row_recording_bar_without_clipping() {
    let (win_w, win_h) = crate::ui::window::WindowKey::RecordControl
        .spec()
        .initial_size;
    assert_eq!((win_w, win_h), (CONTROL_WIDTH, RECORDING_COMPACT_HEIGHT));
    let settings = RecordingSettings::default();
    for lang in [crate::i18n::Language::ZhCn, crate::i18n::Language::En] {
        let mut view = RecordView::new(settings);
        view.set_test_language(lang);
        view.sync(
            Some(status(RecordingPhase::Recording)),
            Vec::new(),
            false,
            settings,
        );
        let mut harness = Harness::builder()
            .with_size(egui::vec2(win_w, win_h))
            .with_context_setup(|context| context.set_fonts(fonts()))
            .build_ui_state(
                |ui, state: &mut TestState| match record_ui(ui, &mut state.0) {
                    RecordOutcome::Commands(commands) => state.1.extend(commands),
                    RecordOutcome::Close => state.1.push(RecordCommand::Close),
                    RecordOutcome::None => {}
                },
                (view, Vec::new()),
            );
        harness.run();
        harness.check_accessibility();
        for key in [
            "record.bar.pause",
            "record.bar.stop",
            "record.bar.draw",
            "record.bar.options",
        ] {
            let label = i18n::tr(lang, key);
            let rect = harness.get_by_label(&label).rect();
            assert!(
                rect.left() >= 0.0
                    && rect.right() <= win_w + 0.5
                    && rect.top() >= 0.0
                    && rect.bottom() <= win_h + 0.5,
                "{lang:?} {label:?} clipped outside initial_size ({win_w}x{win_h}): {rect:?}"
            );
        }
    }
}
