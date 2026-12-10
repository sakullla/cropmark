use egui_kittest::{kittest::Queryable, Harness};

use super::border::{border_color, border_rects, BorderView};
use super::*;

type TestState = (RecordView, Vec<RecordCommand>);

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
    let monitor =
        crate::capture::geometry::MonitorGeom::from_physical("m", 1000, 0, 1920, 1080, 2.0);
    let region = crate::record::RecordRegion::new(100, 100, 400, 300);
    set_hud_context(region, monitor);
    let (x, y, width, height) = overlay_bounds().expect("overlay bounds");
    assert_eq!((x, y, width, height), (550.0, 50.0, 200.0, 150.0));
    let (x, y, width, height) = control_bounds().expect("control bounds");
    assert_eq!((width, height), (420.0, COMPACT_HEIGHT as f64));
    assert!(x >= 500.0, "control must stay on the monitor: {x}");
    assert!(y >= 0.0 && y + 248.0 <= 540.0);
    clear_hud_context();
    assert!(overlay_bounds().is_none());
    assert!(control_bounds().is_none());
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
    assert_eq!(
        border_color(Some(RecordingPhase::Paused), false),
        egui::Color32::from_rgb(240, 178, 64)
    );
    assert_eq!(
        border_color(Some(RecordingPhase::Recording), true),
        egui::Color32::from_rgb(255, 120, 80)
    );
}

#[test]
fn border_view_drops_annotations_when_leaving_annotation_mode() {
    let mut view = BorderView::new();
    view.set_context(Some(crate::record::hud::HudRegion {
        x: 0,
        y: 0,
        width: 640,
        height: 480,
        scale: 2.0,
    }));
    view.set_interactive(true);
    assert!(view.interactive());
    view.set_interactive(false);
    assert!(view.annotations().is_empty());
}
