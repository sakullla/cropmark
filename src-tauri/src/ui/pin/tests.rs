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

#[test]
fn pin_in_place_ocr_copy_esc_exit_and_grouped_single_vs_group_close() {
    let mut state = pin_state();
    state.grouped = true;
    state.group_size = 3;
    state.group = Some("g1".into());
    state.group_number = Some(1);

    let mut view = PinView::new(state, pin_options());
    view.pin_count = 3;
    view.set_frame(CaptureFrame {
        width: 200,
        height: 120,
        rgba: vec![240; 200 * 120 * 4],
        scale: 1.0,
    });
    view.open_menu();

    let mut harness = Harness::builder()
        .with_size(Vec2::new(400.0, 560.0))
        .with_step_dt(0.05)
        .with_context_setup(|ctx| ctx.set_fonts(test_fonts()))
        .build_ui_state(
            |ui, st: &mut (PinView, Vec<PinCommand>)| {
                if let PinOutcome::Commands(cmds) = pin_ui(ui, &mut st.0) {
                    st.1.extend(cmds);
                }
            },
            (view, Vec::new()),
        );
    harness.run();
    // R6: 编组菜单同时呈现单张关闭与独立「关闭整组」菜单项。
    assert!(harness.query_by_label(&i18n::t("pin.menu.close")).is_some());
    assert!(harness.query_by_label(&i18n::t("pin.menu.close_group")).is_some());
    harness.get_by_label(&i18n::t("pin.menu.close_group")).click();
    harness.run();
    assert!(harness.state().1.contains(&PinCommand::CloseGroup));

    // R6: 原地离线 OCR 模式——点击文字框原地复制，按 Esc 退出取字而非关闭贴图。
    harness.state_mut().1.clear();
    harness.state_mut().0.start_in_place_ocr();
    harness.state_mut().0.apply_ocr_result(crate::ocr::OcrDocument {
        spans: vec![crate::ocr::hit::TextSpan {
            text: "Cropmark OCR".into(),
            x: 20.0,
            y: 20.0,
            width: 160.0,
            height: 80.0,
        }],
        full_text: "Cropmark OCR".into(),
    });
    harness.run();
    assert!(harness.state().0.ocr_active);
    let click_pos = Pos2::new(200.0, 280.0);
    harness
        .input_mut()
        .events
        .push(egui::Event::PointerMoved(click_pos));
    harness.input_mut().events.push(egui::Event::PointerButton {
        pos: click_pos,
        button: egui::PointerButton::Primary,
        pressed: true,
        modifiers: egui::Modifiers::NONE,
    });
    harness.step();
    harness.input_mut().events.push(egui::Event::PointerButton {
        pos: click_pos,
        button: egui::PointerButton::Primary,
        pressed: false,
        modifiers: egui::Modifiers::NONE,
    });
    harness.run();
    assert!(harness
        .state()
        .1
        .contains(&PinCommand::CopyOcrText("Cropmark OCR".into())));

    // 按 Esc 先退出原地取字模式，不触发 PinCommand::Close。
    harness.state_mut().1.clear();
    harness.key_press(egui::Key::Escape);
    harness.run();
    assert!(!harness.state().0.ocr_active);
    assert!(!harness.state().1.contains(&PinCommand::Close));

    // 再次按 Esc 触发默认单张关闭 PinCommand::Close。
    harness.key_press(egui::Key::Escape);
    harness.run();
    assert!(harness.state().1.contains(&PinCommand::Close));
}

#[test]
fn record_preview_widescreen_window_delivery_commands_and_scroll_speed_selector() {
    use crate::capture::scroll::{AutoScrollSpeed, CaptureAxis, ScrollPreviewThumbnail, ScrollStatus};
    use crate::ui::record::{preview_info, record_preview_ui, RecordPreviewView};
    use crate::ui::scroll::{scroll_ui, ScrollCommand, ScrollOutcome, ScrollView};

    // 1. R8: ScrollView 展示清晰尾部切片预览并支持展开切换与三档调速
    let mut scroll_view = ScrollView::new();
    scroll_view.apply_status(Some(ScrollStatus {
        state: "running".into(),
        axis: CaptureAxis::Vertical,
        width: 800,
        height: 4000,
        appended: 12,
        segment_count: 13,
        can_undo: true,
    }));
    scroll_view.apply_preview(Some(ScrollPreviewThumbnail {
        revision: 1,
        width: 280,
        height: 420,
        rgba: vec![180; 280 * 420 * 4],
    }));
    assert_eq!(scroll_view.take_height_request(), Some(308.0));
    assert!(scroll_view.desired_window_height() > 260.0);

    let mut scroll_harness = Harness::builder()
        .with_size(Vec2::new(320.0, 340.0))
        .with_step_dt(0.05)
        .with_context_setup(|ctx| ctx.set_fonts(test_fonts()))
        .build_ui_state(
            |ui, st: &mut (ScrollView, Vec<ScrollCommand>)| {
                if let ScrollOutcome::Commands(cmds) = scroll_ui(ui, &mut st.0) {
                    st.1.extend(cmds);
                }
            },
            (scroll_view, Vec::new()),
        );
    scroll_harness.run();
    assert!(!scroll_harness.state().0.preview_expanded());
    assert_eq!(scroll_harness.state_mut().0.take_height_request(), None);
    scroll_harness
        .get_by_label(&i18n::t("scroll.preview.expand"))
        .click();
    scroll_harness.run();
    assert!(scroll_harness.state().0.preview_expanded());
    assert_eq!(scroll_harness.state_mut().0.take_height_request(), Some(396.0));
    assert!(scroll_harness.state().0.desired_window_height() > 360.0);
    // 打开选项弹层并切换自动滚动速度
    scroll_harness.get_by_label(&i18n::t("scroll.options")).click();
    scroll_harness.run();
    if let Some(fast_btn) = scroll_harness.query_by_label(&i18n::t("scroll.speed.fast")) {
        fast_btn.click();
        scroll_harness.run();
        assert!(scroll_harness
            .state()
            .1
            .contains(&ScrollCommand::SetAutoScrollSpeed(AutoScrollSpeed::Fast)));
    }

    // 2. R9: RecordPreviewView 在默认 880×620（MP4 含跨格式胶囊）与最小 640×440 尺寸下
    //    所有底部交付按钮均完全位于窗口视口内，且拖出按钮仅在按住拖动 >= 6px 时发射。
    let cfg = crate::record::RecordConfig {
        format: RecordFormat::Mp4,
        fps: 10,
        quality: 80,
        max_duration_ms: 2_000,
        ..crate::record::RecordConfig::default()
    };
    let mut enc = crate::record::encoder::open(&cfg, crate::record::RecordRegion::new(0, 0, 64, 48))
        .expect("open mp4");
    let path = enc.temp_path().to_path_buf();
    let frame = CaptureFrame {
        width: 64,
        height: 48,
        rgba: vec![90; 64 * 48 * 4],
        scale: 1.0,
    };
    enc.push(&frame, 0).expect("push 0");
    enc.push(&frame, 100).expect("push 1");
    enc.finish(200).expect("finish");
    let output = crate::record::RecordingOutput {
        format: RecordFormat::Mp4,
        temp_path: path.clone(),
        width: 64,
        height: 48,
        frame_count: 2,
        duration_ms: 200,
        fps: 10,
        auto_stopped: false,
        interrupted: None,
    };

    let delivery_keys = [
        "record.pending.discard",
        "record.preview.drag_out",
        "record.preview.copy_file",
        "record.preview.quick_save",
        "record.bar.save",
    ];
    let assert_delivery_in_viewport = |harness: &Harness<'_, (RecordPreviewView, Vec<RecordCommand>)>,
                                       viewport: Vec2| {
        for key in delivery_keys {
            let label = i18n::t(key);
            let node = harness.get_by_label(&label);
            let rect = node.rect();
            assert!(
                rect.width() > 0.0 && rect.height() > 0.0,
                "button {key} ({label}) has empty rect {rect:?} in viewport {viewport:?}"
            );
            assert!(
                rect.min.x >= -0.5
                    && rect.min.y >= -0.5
                    && rect.max.x <= viewport.x + 0.5
                    && rect.max.y <= viewport.y + 0.5,
                "button {key} ({label}) rect {rect:?} overflows viewport {viewport:?}"
            );
        }
    };

    for viewport in [Vec2::new(880.0, 620.0), Vec2::new(640.0, 440.0)] {
        let mut preview_view = RecordPreviewView::new();
        preview_view.set_preview(preview_info(&output));
        let mut preview_harness = Harness::builder()
            .with_size(viewport)
            .with_step_dt(0.05)
            .with_context_setup(|ctx| ctx.set_fonts(test_fonts()))
            .build_ui_state(
                |ui, st: &mut (RecordPreviewView, Vec<RecordCommand>)| {
                    if let RecordOutcome::Commands(cmds) = record_preview_ui(ui, &mut st.0) {
                        st.1.extend(cmds);
                    }
                },
                (preview_view, Vec::new()),
            );
        preview_harness.run();
        assert_delivery_in_viewport(&preview_harness, viewport);

        // 确认 MP4 跨格式导出胶囊与 VideoView 底部快捷键提示均在视口内且不与交付栏重叠
        assert!(preview_harness
            .query_by_label(&i18n::t("record.preview.export_format"))
            .is_some());
        let hint_rect = preview_harness
            .get_by_label(&i18n::t("record.preview.shortcuts_hint"))
            .rect();
        let discard_rect = preview_harness
            .get_by_label(&i18n::t("record.pending.discard"))
            .rect();
        assert!(
            hint_rect.max.y <= discard_rect.min.y + 0.5,
            "VideoView shortcuts hint {hint_rect:?} overlaps delivery bar {discard_rect:?} in viewport {viewport:?}"
        );

        if viewport.x >= 800.0 {
            preview_harness
                .get_by_label(&i18n::t("record.preview.quick_save"))
                .click();
            preview_harness.run();
            assert!(preview_harness
                .state()
                .1
                .contains(&RecordCommand::QuickSavePreview));

            preview_harness
                .get_by_label(&i18n::t("record.preview.copy_file"))
                .click();
            preview_harness.run();
            assert!(preview_harness
                .state()
                .1
                .contains(&RecordCommand::CopyPreviewFile));

            // 单击松手 drag_out 不得触发 DragOutPreview
            preview_harness.state_mut().1.clear();
            let drag_rect = preview_harness
                .get_by_label(&i18n::t("record.preview.drag_out"))
                .rect();
            preview_harness
                .get_by_label(&i18n::t("record.preview.drag_out"))
                .click();
            preview_harness.run();
            assert!(
                !preview_harness
                    .state()
                    .1
                    .contains(&RecordCommand::DragOutPreview),
                "clicking drag_out without dragging must not emit DragOutPreview"
            );

            // 主按键按住并拖动 >= 6px 时发射 DragOutPreview
            let start = drag_rect.center();
            let dragged_to = egui::pos2(start.x + 12.0, start.y);
            preview_harness.event(egui::Event::PointerMoved(start));
            preview_harness.event(egui::Event::PointerButton {
                pos: start,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            });
            preview_harness.step();
            preview_harness.event(egui::Event::PointerMoved(dragged_to));
            preview_harness.step();
            assert!(
                preview_harness
                    .state()
                    .1
                    .contains(&RecordCommand::DragOutPreview),
                "dragging drag_out >= 6px with primary button held must emit DragOutPreview"
            );
            preview_harness.event(egui::Event::PointerButton {
                pos: dragged_to,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            });
            preview_harness.step();

            // Space 暂停/恢复播放
            assert!(preview_harness
                .state()
                .0
                .preview()
                .unwrap()
                .video
                .as_ref()
                .unwrap()
                .playback()
                .is_playing());
            preview_harness.key_press(egui::Key::Space);
            preview_harness.run();
            assert!(!preview_harness
                .state()
                .0
                .preview()
                .unwrap()
                .video
                .as_ref()
                .unwrap()
                .playback()
                .is_playing());
        }
    }

    let _ = std::fs::remove_file(&path);
}
