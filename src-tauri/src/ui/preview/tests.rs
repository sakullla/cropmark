//! `egui_kittest` 与状态测试：工具注册表、裁剪、保存格式、OCR/二维码状态与
//! 变换重映射。

use egui::{Modifiers, Vec2};
use egui_kittest::{kittest::NodeT, kittest::Queryable, Harness};

use super::*;
use crate::annotate::{Annotation, FrameTransform};
use crate::capture::buffer::{accept_buffer, Frame, RawBuffer};
use crate::i18n;
use crate::settings::StoredSettings;

type TestState = (PreviewView, Vec<PreviewOutcome>);

fn frame(width: u32, height: u32) -> Frame {
    let mut rgba = Vec::with_capacity((width * height * 4) as usize);
    for y in 0..height {
        for x in 0..width {
            let value = ((x + y) % 2 == 0) as u8 * 120 + 60;
            rgba.extend_from_slice(&[value, value, value, 255]);
        }
    }
    accept_buffer(RawBuffer::ready(width, height, rgba)).unwrap()
}

fn rect(x: f64, y: f64, width: f64, height: f64) -> Annotation {
    Annotation::Rect {
        x,
        y,
        width,
        height,
        color: crate::annotate::DEFAULT_COLOR.into(),
        stroke_width: None,
    }
}

fn view_with(annotations: Vec<Annotation>) -> PreviewView {
    let settings = StoredSettings::default();
    PreviewView::with_frame(&settings, frame(200, 120), annotations)
}

fn test_fonts() -> egui::FontDefinitions {
    static FONTS: std::sync::OnceLock<egui::FontDefinitions> = std::sync::OnceLock::new();
    FONTS
        .get_or_init(|| crate::ui::fonts::font_definitions().0)
        .clone()
}

fn harness(view: PreviewView) -> Harness<'static, TestState> {
    Harness::builder()
        .with_size(Vec2::new(1000.0, 640.0))
        .with_step_dt(0.05)
        .with_context_setup(|context| context.set_fonts(test_fonts()))
        .build_ui_state(
            |ui, state: &mut TestState| {
                let outcome = preview_ui(ui, &mut state.0);
                if !outcome.is_empty() {
                    state.1.push(outcome);
                }
            },
            (view, Vec::new()),
        )
}

fn commands(harness: &Harness<'static, TestState>) -> Vec<PreviewCommand> {
    harness
        .state()
        .1
        .iter()
        .filter_map(|outcome| match outcome {
            PreviewOutcome::Commands(commands) => Some(commands.clone()),
            _ => None,
        })
        .flatten()
        .collect()
}

#[test]
fn preview_exposes_actions_tools_and_accessibility_names() {
    let mut harness = harness(view_with(Vec::new()));
    harness.run();
    harness.check_accessibility();

    for key in [
        "preview.action.copy",
        "preview.action.save",
        "preview.action.pin",
        "preview.action.crop",
        "preview.action.rotate_left",
        "preview.action.rotate_right",
        "preview.tool.arrow",
        "preview.tool.rect",
        "preview.zoom.toggle_title",
    ] {
        assert!(
            harness.query_by_label(&i18n::t(key)).is_some(),
            "预览应暴露 {key}"
        );
    }
}

#[test]
fn copy_save_pin_and_close_emit_commands() {
    let mut harness = harness(view_with(Vec::new()));
    harness.run();
    harness
        .get_by_label(&i18n::t("preview.action.copy"))
        .click();
    harness.run();
    assert!(commands(&harness).contains(&PreviewCommand::Copy));

    harness
        .get_by_label(&i18n::t("preview.action.save"))
        .click();
    harness.run();
    assert!(commands(&harness).contains(&PreviewCommand::Save));

    harness.get_by_label(&i18n::t("preview.action.pin")).click();
    harness.run();
    assert!(commands(&harness).contains(&PreviewCommand::Pin));

    harness.get_by_label(&i18n::t("preview.close")).click();
    harness.run();
    assert_eq!(harness.state().1.last(), Some(&PreviewOutcome::Close));
}

#[test]
fn update_pin_only_appears_for_pin_writeback_sessions() {
    let mut view = view_with(Vec::new());
    let mut first = harness(view);
    first.run();
    assert!(first
        .query_by_label(&i18n::t("preview.action.update_pin"))
        .is_none());

    view = first.state_mut().0.clone_for_test();
    view.writeback = Some("pin-1".into());
    let mut harness_with_writeback = harness(view);
    harness_with_writeback.run();
    harness_with_writeback
        .get_by_label(&i18n::t("preview.action.update_pin"))
        .click();
    harness_with_writeback.run();
    assert!(commands(&harness_with_writeback).contains(&PreviewCommand::UpdatePin));
}

#[test]
fn tool_buttons_switch_the_active_tool_and_mode() {
    let mut harness = harness(view_with(Vec::new()));
    harness.run();
    harness.get_by_label(&i18n::t("preview.tool.rect")).click();
    harness.run();
    assert_eq!(harness.state().0.editor.tool, ToolId::Rect);

    harness
        .get_by_label(&i18n::t("preview.tool.mosaic"))
        .click();
    harness.run();
    harness
        .get_by_label(&i18n::t("preview.tool.blur_title"))
        .click();
    harness.run();
    assert_eq!(harness.state().0.editor.tool, ToolId::Mosaic);
    assert_eq!(
        harness.state().0.editor.mode,
        crate::ui::annotation::ToolMode::Blur
    );
}

#[test]
fn crop_button_enters_crop_mode_and_confirm_emits_pixel_rect() {
    let mut harness = harness(view_with(vec![rect(10.0, 10.0, 50.0, 40.0)]));
    harness.run();
    harness
        .get_by_label(&i18n::t("preview.action.crop"))
        .click();
    harness.run();
    assert!(harness.state().0.crop.is_some(), "应进入裁剪模式");

    // 默认裁剪框是帧的 10%–90%，确认后按帧物理像素下发。
    harness
        .get_by_label(&i18n::t("preview.crop.confirm"))
        .click();
    harness.run();
    assert_eq!(
        commands(&harness).last(),
        Some(&PreviewCommand::Crop {
            x: 20,
            y: 12,
            width: 160,
            height: 96,
        })
    );
}

#[test]
fn cancel_crop_leaves_the_frame_untouched() {
    let mut harness = harness(view_with(Vec::new()));
    harness.run();
    harness
        .get_by_label(&i18n::t("preview.action.crop"))
        .click();
    harness.run();
    harness
        .get_by_label(&i18n::t("preview.crop.cancel"))
        .click();
    harness.run();
    assert!(harness.state().0.crop.is_none());
    assert!(!commands(&harness)
        .iter()
        .any(|command| matches!(command, PreviewCommand::Crop { .. })));
}

#[test]
fn rotate_buttons_emit_transform_commands() {
    let mut harness = harness(view_with(Vec::new()));
    harness.run();
    harness
        .get_by_label(&i18n::t("preview.action.rotate_right"))
        .click();
    harness.run();
    assert!(commands(&harness).contains(&PreviewCommand::RotateRight));
    harness
        .get_by_label(&i18n::t("preview.action.rotate_left"))
        .click();
    harness.run();
    assert!(commands(&harness).contains(&PreviewCommand::RotateLeft));
}

#[test]
fn save_quality_menu_emits_and_persists_selection() {
    let mut harness = harness(view_with(Vec::new()));
    harness.run();
    harness
        .get_by_label(&i18n::t("preview.quality.high"))
        .click();
    harness.run();
    harness
        .get_by_label(&i18n::t("preview.quality.medium_title"))
        .click();
    harness.run();
    assert!(commands(&harness).contains(&PreviewCommand::SetQuality(
        crate::settings::ExportQuality::Medium
    )));
    assert_eq!(
        harness.state().0.export.quality,
        crate::settings::ExportQuality::Medium
    );
}

#[test]
fn beautify_toggle_emits_state_and_presets_apply() {
    let mut harness = harness(view_with(Vec::new()));
    harness.run();
    harness
        .get_by_label(&i18n::t("preview.beautify.toggle"))
        .click();
    harness.run();
    assert!(harness.state().0.export.apply_beautify);
    assert!(!commands(&harness).is_empty());

    let preset = i18n::t("settings.export.preset.slate");
    harness.get_by_label(&preset).click();
    harness.run();
    assert_eq!(harness.state().0.export.beautify.preset, "slate");
}

#[test]
fn ocr_panel_searches_navigates_and_copies() {
    let mut view = view_with(Vec::new());
    view.show_ocr();
    view.ocr.set_document(crate::ocr::OcrDocument {
        spans: vec![
            crate::ocr::hit::TextSpan {
                text: "第一行".into(),
                x: 10.0,
                y: 10.0,
                width: 60.0,
                height: 18.0,
            },
            crate::ocr::hit::TextSpan {
                text: "second line".into(),
                x: 10.0,
                y: 40.0,
                width: 120.0,
                height: 18.0,
            },
        ],
        full_text: "第一行\nsecond line".into(),
    });
    let mut harness = harness(view);
    harness.run_steps(2);
    harness.check_accessibility();

    let search = harness.get_by_role(egui::accesskit::Role::TextInput);
    search.focus();
    search.type_text("second");
    harness.run_steps(2);
    assert_eq!(harness.state().0.ocr.matches.len(), 1);
    assert_eq!(harness.state().0.ocr.current, Some(0));

    harness
        .get_by_label(&i18n::t("preview.ocr_panel.copy_selected"))
        .click();
    harness.run_steps(2);
    assert!(commands(&harness).contains(&PreviewCommand::CopyOcrSelected));

    harness
        .get_by_label(&i18n::t("preview.action.copy_all"))
        .click();
    harness.run_steps(2);
    assert!(commands(&harness).contains(&PreviewCommand::CopyOcrAll));
}

#[test]
fn ocr_failure_state_shows_retry_and_emits_recognition() {
    let mut view = view_with(Vec::new());
    view.show_ocr();
    view.ocr.start();
    view.apply_ocr(Err("无法识别".into()));
    let mut harness = harness(view);
    harness.run_steps(2);
    assert!(harness.query_by_label("无法识别").is_some());
    harness
        .get_by_label(&i18n::t("preview.ocr_panel.retry"))
        .click();
    harness.run_steps(2);
    assert!(commands(&harness).contains(&PreviewCommand::RecognizeOcr));
}

#[test]
fn ocr_retry_does_not_preset_busy_and_failure_clears_it() {
    let mut view = view_with(Vec::new());
    view.show_ocr();
    view.ocr.fail("无法识别");
    let mut harness = harness(view);
    harness.run_steps(2);
    harness
        .get_by_label(&i18n::t("preview.ocr_panel.retry"))
        .click();
    harness.run_steps(1);
    assert!(commands(&harness).contains(&PreviewCommand::RecognizeOcr));
    // 视图不能先把 busy 设上，否则运行时 start_preview_ocr 的守卫会拒绝重试。
    assert!(!harness.state().0.busy);
    assert!(matches!(
        harness.state().0.ocr.state,
        crate::ui::ocr::OcrState::Running
    ));

    let mut failed = harness.state_mut().0.clone_for_test();
    failed.set_busy(true);
    failed.apply_ocr(Err("无法识别".into()));
    assert!(!failed.busy);
    assert!(matches!(
        failed.ocr.state,
        crate::ui::ocr::OcrState::Failed(_)
    ));
}

#[test]
fn delete_button_requires_selection_and_removes_the_selected_annotation() {
    let view = view_with(vec![
        rect(5.0, 5.0, 40.0, 30.0),
        rect(60.0, 5.0, 40.0, 30.0),
    ]);
    let mut harness = harness(view);
    harness.run();

    // 没有选中时删除按钮禁用：不应退回删除最后一个图元。
    let delete_label = i18n::t("preview.tool.delete");
    let delete = harness.get_by_label(&delete_label);
    assert!(delete.accesskit_node().is_disabled());
    delete.click();
    harness.run();
    assert_eq!(harness.state().0.editor.len(), 2);

    // 选中第一个后删除只移除它，保留末尾图元。
    assert!(harness.state_mut().0.editor.select_at(10.0, 10.0));
    harness.run();
    harness.get_by_label(&delete_label).click();
    harness.run();
    let annotations = harness.state().0.editor.annotations();
    assert_eq!(annotations.len(), 1);
    match &annotations[0] {
        Annotation::Rect { x, .. } => assert!((*x - 60.0).abs() < f64::EPSILON),
        other => panic!("expected remaining rect, got {other:?}"),
    }
    assert!(harness.state().0.editor.selected_index().is_none());
}

#[test]
fn keyboard_delete_does_not_fall_back_to_deleting_the_last_annotation() {
    let view = view_with(vec![
        rect(5.0, 5.0, 40.0, 30.0),
        rect(60.0, 5.0, 40.0, 30.0),
    ]);
    let mut harness = harness(view);
    harness.run();

    harness.key_press(egui::Key::Delete);
    harness.run();
    assert_eq!(
        harness.state().0.editor.len(),
        2,
        "未选中时 Delete 不得删除最后一个图元"
    );

    assert!(harness.state_mut().0.editor.select_at(10.0, 10.0));
    harness.run();
    harness.key_press(egui::Key::Delete);
    harness.run();
    let annotations = harness.state().0.editor.annotations();
    assert_eq!(annotations.len(), 1);
    match &annotations[0] {
        Annotation::Rect { x, .. } => assert!((*x - 60.0).abs() < f64::EPSILON),
        other => panic!("expected remaining rect, got {other:?}"),
    }
}

#[test]
fn busy_disables_context_bar_edits_and_rail_recognition() {
    let mut settings = StoredSettings::default();
    settings.region_tools.qr = true;
    let mut view = PreviewView::with_frame(
        &settings,
        frame(200, 120),
        vec![rect(5.0, 5.0, 40.0, 30.0), rect(60.0, 5.0, 40.0, 30.0)],
    );
    assert!(view.editor.select_at(10.0, 10.0));
    view.set_busy(true);
    let mut harness = harness(view);
    harness.run_steps(2);

    for key in [
        "preview.tool.delete",
        "preview.tool.undo",
        "preview.tool.redo",
    ] {
        let label = i18n::t(key);
        let nodes: Vec<_> = harness.get_all_by_label(&label).collect();
        assert!(!nodes.is_empty(), "{key} 应存在");
        assert!(
            nodes.iter().all(|node| node.accesskit_node().is_disabled()),
            "{key} 在 busy 期间应全部禁用"
        );
    }
    let color = crate::ui::annotation::registry::STYLE_COLORS[1];
    let color_label = format!("{} {color}", i18n::t("preview.style.color"));
    assert!(harness
        .get_by_label(&color_label)
        .accesskit_node()
        .is_disabled());

    harness
        .get_by_label(&i18n::t("preview.tool.delete"))
        .click();
    harness.get_by_label(&i18n::t("preview.action.ocr")).click();
    harness.get_by_label(&i18n::t("preview.action.qr")).click();
    harness.get_by_label(&color_label).click();
    harness.run_steps(2);

    let state = harness.state();
    assert_eq!(state.0.editor.len(), 2, "busy 时删除不应生效");
    assert_eq!(
        state.0.editor.style.color,
        crate::annotate::DEFAULT_COLOR,
        "busy 时样式不应被改写"
    );
    assert!(
        !matches!(state.0.ocr.state, crate::ui::ocr::OcrState::Running),
        "busy 时点击 OCR 不得进入识别中"
    );
    assert!(
        !matches!(state.0.qr.state, crate::ui::qr::QrState::Running),
        "busy 时点击二维码不得进入识别中"
    );
    assert!(!commands(&harness).contains(&PreviewCommand::RecognizeOcr));
    assert!(!commands(&harness).contains(&PreviewCommand::RecognizeQr));
}

#[test]
fn load_propagates_frame_scale_to_sticker_placement() {
    let mut settings = StoredSettings::default();
    settings.region_tools.sticker = true;
    let mut scaled = frame(200, 120);
    scaled.scale = 2.0;
    let mut view = PreviewView::with_frame(&settings, scaled, Vec::new());
    view.editor.select_tool(ToolId::Sticker);
    view.editor.pointer_down(100.0, 60.0);
    let annotations = view.editor.annotations();
    match &annotations[0] {
        Annotation::Sticker { width, height, .. } => {
            // 默认 96 档位 × max(2.0, 200/1920) = 192。
            assert!((*width - 192.0).abs() < f64::EPSILON);
            assert!((*height - 192.0).abs() < f64::EPSILON);
        }
        other => panic!("expected sticker, got {other:?}"),
    }
}

#[test]
fn long_capture_again_only_shows_in_a_long_capture_session() {
    let mut view = view_with(Vec::new());
    view.long_capture = true;
    view.mode = crate::hotkeys::CaptureMode::Region;
    let mut harness = harness(view);
    harness.run();
    assert!(
        harness
            .query_by_label(&i18n::t("preview.action.again"))
            .is_none(),
        "普通预览即使开启了长截图功能也不应出现“再来一次”"
    );

    harness.state_mut().0.mode = crate::hotkeys::CaptureMode::LongCapture;
    harness.run();
    assert!(
        harness
            .query_by_label(&i18n::t("preview.action.again"))
            .is_some(),
        "长截图会话应出现“再来一次”"
    );
}

#[test]
fn text_enter_commits_and_shift_enter_keeps_a_line_break() {
    let mut view = view_with(Vec::new());
    view.editor.select_tool(ToolId::Text);
    view.editor.begin_text(30.0, 30.0);
    let mut harness = harness(view);
    harness.run_steps(2);
    harness
        .get_by_role(egui::accesskit::Role::MultilineTextInput)
        .type_text("first");
    harness.run_steps(1);
    harness.key_press_modifiers(Modifiers::SHIFT, egui::Key::Enter);
    harness.run_steps(1);
    harness
        .get_by_role(egui::accesskit::Role::MultilineTextInput)
        .type_text("second");
    harness.run_steps(1);
    harness.key_press(egui::Key::Enter);
    harness.run_steps(2);
    match &harness.state().0.editor.annotations()[0] {
        Annotation::Text { text, .. } => assert_eq!(text, "first\nsecond"),
        other => panic!("expected text annotation, got {other:?}"),
    }
}

#[test]
fn switching_tools_closes_the_ocr_panel() {
    let mut view = view_with(Vec::new());
    view.show_ocr();
    let mut harness = harness(view);
    harness.run();
    harness.get_by_label(&i18n::t("preview.tool.rect")).click();
    harness.run();
    assert!(!harness.state().0.ocr.open);
}

#[test]
fn crop_mode_isolates_other_shortcuts() {
    let mut view = view_with(vec![rect(10.0, 10.0, 50.0, 40.0)]);
    view.transform_can_undo = true;
    view.enter_crop();
    let mut harness = harness(view);
    harness.run();
    harness.key_press_modifiers(Modifiers::COMMAND, egui::Key::Z);
    harness.key_press_modifiers(Modifiers::COMMAND, egui::Key::S);
    harness.run();
    assert!(!commands(&harness)
        .iter()
        .any(|command| matches!(command, PreviewCommand::UndoTransform)));
    assert!(!commands(&harness).contains(&PreviewCommand::Save));
    assert!(harness.state().0.crop.is_some());
}

#[test]
fn recording_content_cannot_enter_crop_or_rotate() {
    let mut view = view_with(Vec::new());
    view.mode = crate::hotkeys::CaptureMode::Recording;
    let mut harness = harness(view);
    harness.run();
    harness
        .get_by_label(&i18n::t("preview.action.crop"))
        .click();
    harness.run();
    assert!(harness.state().0.crop.is_none());
    harness
        .get_by_label(&i18n::t("preview.action.rotate_left"))
        .click();
    harness.run();
    assert!(!commands(&harness)
        .iter()
        .any(|command| matches!(command, PreviewCommand::RotateLeft)));
}

#[test]
fn ctrl_1_selects_actual_size() {
    let mut harness = harness(view_with(Vec::new()));
    harness.run();
    harness.key_press_modifiers(Modifiers::COMMAND, egui::Key::Num1);
    harness.run();
    assert!(matches!(
        harness.state().0.zoom,
        super::ZoomMode::Manual(scale) if (scale - 1.0).abs() < f32::EPSILON
    ));
}

#[test]
fn qr_panel_lists_codes_and_copies_selected_text() {
    let mut view = view_with(Vec::new());
    view.show_qr();
    view.apply_qr(Ok(crate::qr::QrPayload {
        contents: vec!["https://example.com".into()],
        codes: vec![crate::qr::QrCode {
            text: "https://example.com".into(),
            x: 10,
            y: 10,
            width: 80,
            height: 80,
        }],
    }));
    let mut harness = harness(view);
    harness.run();
    harness.check_accessibility();
    harness
        .get_by_label(&i18n::t("preview.ocr_panel.copy_selected"))
        .click();
    harness.run();
    assert!(commands(&harness).contains(&PreviewCommand::CopyQr("https://example.com".into())));
}

#[test]
fn keyboard_escape_closes_and_undo_falls_back_to_transform_history() {
    let mut view = view_with(vec![rect(5.0, 5.0, 40.0, 30.0)]);
    view.transform_can_undo = true;
    let mut harness = harness(view);
    harness.run();
    harness.key_press_modifiers(Modifiers::COMMAND, egui::Key::Z);
    harness.run();
    assert!(commands(&harness).contains(&PreviewCommand::UndoTransform));

    harness.key_press(egui::Key::Escape);
    harness.run();
    assert_eq!(harness.state().1.last(), Some(&PreviewOutcome::Close));
}

#[test]
fn applying_a_transform_remaps_annotations_and_clear_crop() {
    let mut view = view_with(vec![rect(10.0, 20.0, 30.0, 40.0)]);
    view.enter_crop();
    view.ocr.set_document(crate::ocr::OcrDocument {
        spans: vec![crate::ocr::hit::TextSpan {
            text: "字".into(),
            x: 10.0,
            y: 20.0,
            width: 30.0,
            height: 40.0,
        }],
        full_text: "字".into(),
    });
    view.apply_transform(
        crate::capture::session::PreviewTransformOutcome {
            width: 120,
            height: 200,
            annotations: vec![rect(130.0, 10.0, 40.0, 30.0)],
            ocr: None,
            can_undo: true,
            can_redo: false,
        },
        TransformDirection::Apply(FrameTransform::RotateCw { height: 120.0 }),
        "preview.note.rotated_right",
    );
    assert!(view.crop.is_none());
    assert!(view.transform_can_undo);
    assert_eq!(view.editor.len(), 1);
    assert_eq!(view.size, (120, 200));
    let span = &view.ocr.document.as_ref().unwrap().spans[0];
    assert_eq!((span.x, span.y), (60.0, 10.0));
    assert_eq!(
        view.notice_text(),
        Some(i18n::t("preview.note.rotated_right").as_str())
    );
}

#[test]
fn text_tool_commits_and_shows_in_export_list() {
    let mut view = view_with(Vec::new());
    view.editor.select_tool(ToolId::Text);
    let mut harness = harness(view);
    harness.run();
    // 通过状态 API 输入文字（IME/键盘输入在真实窗口里由 egui-winit 转发）。
    {
        let view = &mut harness.state_mut().0;
        view.editor.begin_text(30.0, 30.0);
        view.editor.text.as_mut().unwrap().text = "中文 text".into();
    }
    harness.run();
    harness
        .get_by_label(&i18n::t("preview.crop.confirm"))
        .click();
    harness.run();
    let view = &harness.state().0;
    assert_eq!(view.editor.len(), 1);
    match &view.editor.annotations()[0] {
        Annotation::Text { text, .. } => assert_eq!(text, "中文 text"),
        other => panic!("expected text annotation, got {other:?}"),
    }
    assert_eq!(view.editor.export_list().len(), 1);
}

#[test]
fn crop_smaller_than_the_minimum_reports_and_emits_nothing() {
    let mut view = view_with(Vec::new());
    view.crop = Some(super::CropState {
        start: (10.0, 10.0),
        current: (12.0, 12.0),
    });
    let mut harness = harness(view);
    harness.run();
    harness
        .get_by_label(&i18n::t("preview.crop.confirm"))
        .click();
    harness.run();
    assert!(i18n::t("preview.crop.too_small")
        .split("{detail}")
        .next()
        .is_some_and(|prefix| harness
            .state()
            .0
            .notice_text()
            .is_some_and(|text| text.starts_with(prefix))));
    assert!(!commands(&harness)
        .iter()
        .any(|command| matches!(command, PreviewCommand::Crop { .. })));
}

#[test]
fn undo_and_redo_restore_ocr_coordinates() {
    let mut view = view_with(Vec::new());
    view.ocr.set_document(crate::ocr::OcrDocument {
        spans: vec![crate::ocr::hit::TextSpan {
            text: "字".into(),
            x: 10.0,
            y: 20.0,
            width: 30.0,
            height: 40.0,
        }],
        full_text: "字".into(),
    });
    let outcome = || crate::capture::session::PreviewTransformOutcome {
        width: 100,
        height: 100,
        annotations: Vec::new(),
        ocr: None,
        can_undo: true,
        can_redo: true,
    };
    view.apply_transform(
        outcome(),
        TransformDirection::Apply(FrameTransform::Crop {
            dx: -10.0,
            dy: -20.0,
        }),
        "preview.note.cropped",
    );
    assert_eq!(
        (
            view.ocr.document.as_ref().unwrap().spans[0].x,
            view.ocr.document.as_ref().unwrap().spans[0].y
        ),
        (0.0, 0.0)
    );

    view.apply_transform(
        outcome(),
        TransformDirection::Undo,
        "preview.note.transform_undone",
    );
    assert_eq!(
        (
            view.ocr.document.as_ref().unwrap().spans[0].x,
            view.ocr.document.as_ref().unwrap().spans[0].y
        ),
        (10.0, 20.0)
    );

    view.apply_transform(
        outcome(),
        TransformDirection::Redo,
        "preview.note.transform_redone",
    );
    assert_eq!(
        (
            view.ocr.document.as_ref().unwrap().spans[0].x,
            view.ocr.document.as_ref().unwrap().spans[0].y
        ),
        (0.0, 0.0)
    );
}

#[test]
fn text_editor_accepts_typed_input_and_commit_adds_the_annotation() {
    let mut view = view_with(Vec::new());
    view.editor.select_tool(ToolId::Text);
    view.editor.begin_text(20.0, 20.0);
    let mut harness = harness(view);
    harness.run();
    let input = harness.get_by_role(egui::accesskit::Role::MultilineTextInput);
    input.type_text("中文ime");
    harness.run();
    harness
        .get_by_label(&i18n::t("preview.crop.confirm"))
        .click();
    harness.run();
    match &harness.state().0.editor.annotations()[0] {
        Annotation::Text { text, .. } => assert_eq!(text, "中文ime"),
        other => panic!("expected text annotation, got {other:?}"),
    }
}

#[test]
fn text_cancel_keeps_the_list_unchanged() {
    let mut view = view_with(Vec::new());
    view.editor.select_tool(ToolId::Text);
    view.editor.begin_text(10.0, 10.0);
    view.editor.text.as_mut().unwrap().text = "中文".into();
    let mut harness = harness(view);
    harness.run();
    harness
        .get_by_label(&i18n::t("preview.crop.cancel"))
        .click();
    harness.run();
    assert_eq!(harness.state().0.editor.len(), 0);
}

#[test]
fn number_tool_creates_sequential_numbers_through_pointer_flow() {
    let mut editor = crate::ui::annotation::AnnotationEditor::new(
        &crate::settings::AnnotationDefaults::default(),
        ToolId::ALL.to_vec(),
    );
    editor.set_frame_size(200, 120);
    editor.select_tool(ToolId::Number);
    assert_eq!(
        editor.pointer_down(20.0, 20.0),
        crate::ui::annotation::PointerFlow::Placed
    );
    assert_eq!(
        editor.pointer_down(60.0, 20.0),
        crate::ui::annotation::PointerFlow::Placed
    );
    let values: Vec<u32> = editor
        .annotations()
        .iter()
        .filter_map(|op| match op {
            Annotation::Number { value, .. } => Some(*value),
            _ => None,
        })
        .collect();
    assert_eq!(values, vec![1, 2]);
}

#[test]
fn zoom_controls_change_scale_and_fit_restores() {
    let mut view = view_with(Vec::new());
    let mut harness = harness(view.clone_for_test());
    harness.run();
    harness.get_by_label(&i18n::t("preview.zoom.in")).click();
    harness.run();
    assert!(matches!(harness.state().0.zoom, super::ZoomMode::Manual(_)));
    // 缩放按钮在非适应态显示百分比，用稳定无障碍名切回适应窗口。
    harness
        .get_by_label(&i18n::t("preview.zoom.toggle_title"))
        .click();
    harness.run();
    assert!(harness.state().0.is_fit());

    // 状态层验证缩放锚点数学：切换倍率后光标下的图像坐标不变。
    let rect = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), Vec2::new(800.0, 400.0));
    let anchor = egui::pos2(400.0, 200.0);
    view.set_scale(rect, 2.0, Some(anchor));
    let mapped = view.frame_view(rect).to_frame(anchor);
    assert!((mapped.0 - 100.0).abs() < 0.5);
    assert!((mapped.1 - 60.0).abs() < 0.5);
}

impl PreviewView {
    /// 测试克隆：视图只持有纹理句柄与可克隆状态；纹理在下一帧重建。
    fn clone_for_test(&self) -> Self {
        let mut clone = PreviewView::new(&StoredSettings::default());
        clone.size = self.size;
        clone.editor = self.editor.clone();
        clone.ocr = self.ocr.clone();
        clone.qr = self.qr.clone();
        clone.inspector = self.inspector;
        clone.export = self.export.clone();
        clone.tools = self.tools;
        clone.writeback = self.writeback.clone();
        clone.mode = self.mode;
        clone.long_capture = self.long_capture;
        clone.busy = self.busy;
        clone.transform_can_undo = self.transform_can_undo;
        clone.transform_can_redo = self.transform_can_redo;
        clone.zoom = self.zoom;
        clone.pan = self.pan;
        clone.quality_open = self.quality_open;
        clone.canvas_rect = self.canvas_rect;
        clone.copy_state = self.copy_state;
        clone.crop = self.crop;
        clone.loaded = true;
        clone.load_error = self.load_error.clone();
        clone.defaults = self.defaults.clone();
        clone.style_touched = self.style_touched;
        clone.beautify_options_dirty = self.beautify_options_dirty;
        clone.loaded_generation = self.loaded_generation;
        clone.transform_history = self.transform_history.clone();
        clone.transform_position = self.transform_position;
        clone
    }
}

#[test]
fn fit_keeps_beautify_padding_and_shadow_inside_canvas() {
    let mut view = view_with(vec![]);
    view.export.apply_beautify = true;
    view.export.beautify.padding = 120;
    view.export.beautify.shadow = true;
    let layout = crate::beautify::layout(view.size.0, view.size.1, &view.export.beautify);
    let canvas = egui::Rect::from_min_size(egui::Pos2::ZERO, Vec2::new(360.0, 220.0));
    let scale = view.frame_view(canvas).scale;
    assert!(scale > 0.0 && scale * (layout.output_width as f32) < canvas.width());
    assert!(scale * (layout.output_height as f32) < canvas.height());
    view.zoom = ZoomMode::Manual(1.0);
    assert_eq!(view.frame_view(canvas).scale, 1.0);
}

#[test]
fn compact_toolbar_keeps_beautify_and_history_actions_separate() {
    let mut harness = harness(view_with(Vec::new()));
    harness.set_size(Vec2::new(640.0, 480.0));
    for enabled in [false, true] {
        harness.state_mut().0.export.apply_beautify = enabled;
        harness.run();
        let button = |key: &str| harness.get_by_label(&i18n::t(key)).rect();
        let toggle = button("preview.beautify.toggle");
        for key in [
            "preview.tool.undo",
            "preview.tool.redo",
            "preview.tool.delete",
        ] {
            let action = button(key);
            assert!(action.right() <= 640.0);
            assert!(
                !action.intersects(toggle),
                "{key} overlaps the beautify control"
            );
        }
    }
}

#[test]
fn frameless_canvas_has_no_permanent_left_rail_and_inspector_is_collapsed_by_default() {
    let mut harness = harness(view_with(Vec::new()));
    harness.run();
    assert_eq!(harness.state().0.inspector, None);
    let full_canvas = harness.state().0.canvas_rect;
    // Harness 外层 CentralPanel 默认带 8px 边距（1000 - 16 = 984），无左侧 60px 工具栏。
    assert!(
        full_canvas.width() >= 980.0,
        "去框化大画布默认不应有永久左侧工具栏，实测宽度 {}",
        full_canvas.width()
    );
    assert!(
        full_canvas.height() >= 560.0,
        "去框化大画布不应保留画布上方嵌套条或永久底栏，实测高度 {}",
        full_canvas.height()
    );

    harness.state_mut().0.show_beautify();
    harness.run();
    let with_inspector = harness.state().0.canvas_rect;
    assert!(
        (with_inspector.width() - (full_canvas.width() - INSPECTOR_WIDTH)).abs() < 1.0,
        "展开 320px 统一检视器后画布应收缩 320px，实测宽度 {}",
        with_inspector.width()
    );
}

#[test]
fn unified_inspector_switches_between_beautify_ocr_and_qr_and_collapses() {
    let mut harness = harness(view_with(Vec::new()));
    harness.run();
    let full_width = harness.state().0.canvas_rect.width();

    // 点击顶栏美化按钮展开右侧统一检视器并启用美化。
    harness
        .get_by_label(&i18n::t("preview.beautify.toggle"))
        .click();
    harness.run_steps(2);
    assert_eq!(harness.state().0.inspector, Some(InspectorTab::Beautify));
    harness.check_accessibility();

    for preset_key in [
        "settings.export.preset.paper",
        "settings.export.preset.slate",
        "settings.export.preset.ink",
        "settings.export.preset.dawn",
        "settings.export.preset.ocean",
        "settings.export.preset.dusk",
    ] {
        assert!(
            harness.query_by_label(&i18n::t(preset_key)).is_some(),
            "美化检视器应展示 6 个渐变预设卡之一：{preset_key}"
        );
    }

    // 切到 OCR 页签并触发离线识别。
    harness
        .get_by_role_and_label(
            egui::accesskit::Role::Tab,
            &i18n::t("preview.inspector.ocr"),
        )
        .click();
    harness.run_steps(2);
    assert_eq!(harness.state().0.inspector, Some(InspectorTab::Ocr));
    assert!(harness.state().0.ocr.open);
    assert!(commands(&harness).contains(&PreviewCommand::RecognizeOcr));
    harness.check_accessibility();

    // 切到二维码页签并触发识别。
    harness
        .get_by_role_and_label(
            egui::accesskit::Role::Tab,
            &i18n::t("preview.inspector.qr"),
        )
        .click();
    harness.run_steps(2);
    assert_eq!(harness.state().0.inspector, Some(InspectorTab::Qr));
    assert!(harness.state().0.qr.open);
    assert!(!harness.state().0.ocr.open);
    assert!(commands(&harness).contains(&PreviewCommand::RecognizeQr));
    harness.check_accessibility();

    // 收起检视器按钮将面板折叠并恢复全宽画布。
    harness
        .get_by_label(&i18n::t("preview.inspector.close"))
        .click();
    harness.run_steps(2);
    assert_eq!(harness.state().0.inspector, None);
    assert!(!harness.state().0.qr.open);
    assert!((harness.state().0.canvas_rect.width() - full_width).abs() < 1.0);

    // Esc 优先收起美化检视器，不直接关闭预览窗。
    harness.state_mut().0.show_beautify();
    harness.run();
    harness.key_press(egui::Key::Escape);
    harness.run();
    assert_eq!(harness.state().0.inspector, None);
    assert_ne!(harness.state().1.last(), Some(&PreviewOutcome::Close));
}

#[test]
fn beautify_inspector_controls_update_live_options_and_auto_enable() {
    let mut view = view_with(Vec::new());
    view.show_beautify();
    view.export.apply_beautify = false;
    view.export.beautify.shadow = true;
    let mut harness = harness(view);
    harness.run_steps(2);

    // 关闭阴影开关应同步更新美化选项、标记参数脏位并自动启用美化预览。
    harness
        .get_by_role_and_label(
            egui::accesskit::Role::CheckBox,
            &i18n::t("preview.beautify.shadow"),
        )
        .click();
    harness.run_steps(2);
    assert!(!harness.state().0.export.beautify.shadow);
    assert!(harness.state().0.export.apply_beautify);
    assert!(harness.state_mut().0.take_beautify_options_dirty());
    assert!(commands(&harness).contains(&PreviewCommand::SetBeautify(true)));

    // 切换预设卡同步下发预设命令。
    harness
        .get_by_label(&i18n::t("settings.export.preset.ocean"))
        .click();
    harness.run_steps(2);
    assert_eq!(harness.state().0.export.beautify.preset, "ocean");
    assert!(commands(&harness).contains(&PreviewCommand::SetBeautifyPreset("ocean".into())));
}

#[test]
fn selected_annotation_in_place_style_editing_pushes_single_undo_step() {
    let view = view_with(vec![
        rect(10.0, 10.0, 60.0, 40.0),
        Annotation::Text {
            x: 100.0,
            y: 20.0,
            text: "标注".into(),
            size: 22.0,
            color: crate::annotate::DEFAULT_COLOR.into(),
        },
    ]);
    let mut harness = harness(view);
    harness.run();

    // 选中第一个矩形后，上下文样式胶囊出现选中编辑提示。
    assert!(harness.state_mut().0.editor.select_at(20.0, 20.0));
    harness.run_steps(2);
    assert!(harness
        .query_by_label(&i18n::t("preview.style.selected_hint"))
        .is_some());

    let blue = crate::ui::annotation::registry::STYLE_COLORS[1];
    let blue_label = format!("{} {blue}", i18n::t("preview.style.color"));
    harness.get_by_label(&blue_label).click();
    harness.run_steps(2);
    harness
        .get_by_label(&i18n::t("preview.style.width_thick"))
        .click();
    harness.run_steps(2);

    // 就地改色改线宽保持选中态且不改写工具默认颜色。
    assert_eq!(harness.state().0.editor.selected_index(), Some(0));
    assert_eq!(
        harness.state().0.editor.style.color,
        crate::annotate::DEFAULT_COLOR
    );
    match &harness.state().0.editor.annotations()[0] {
        Annotation::Rect {
            color,
            stroke_width,
            ..
        } => {
            assert_eq!(color, blue);
            assert_eq!(*stroke_width, Some(5.0));
        }
        other => panic!("expected rect, got {other:?}"),
    }

    // 单步撤销线宽，再单步撤销颜色。
    harness.key_press_modifiers(Modifiers::COMMAND, egui::Key::Z);
    harness.run();
    match &harness.state().0.editor.annotations()[0] {
        Annotation::Rect {
            color,
            stroke_width,
            ..
        } => {
            assert_eq!(color, blue);
            assert_eq!(*stroke_width, None);
        }
        other => panic!("expected rect, got {other:?}"),
    }
    harness.key_press_modifiers(Modifiers::COMMAND, egui::Key::Z);
    harness.run();
    match &harness.state().0.editor.annotations()[0] {
        Annotation::Rect { color, .. } => assert_eq!(color, crate::annotate::DEFAULT_COLOR),
        other => panic!("expected rect, got {other:?}"),
    }

    // 选中文字图元并就地修改字号。
    assert!(harness.state_mut().0.editor.select_at(105.0, 25.0));
    harness.run_steps(2);
    harness
        .get_by_label(&i18n::t("preview.style.text_large"))
        .click();
    harness.run_steps(2);
    match &harness.state().0.editor.annotations()[1] {
        Annotation::Text { size, .. } => assert!((*size - 32.0).abs() < f64::EPSILON),
        other => panic!("expected text, got {other:?}"),
    }
    harness.key_press_modifiers(Modifiers::COMMAND, egui::Key::Z);
    harness.run();
    match &harness.state().0.editor.annotations()[1] {
        Annotation::Text { size, .. } => assert!((*size - 22.0).abs() < f64::EPSILON),
        other => panic!("expected text, got {other:?}"),
    }
}

#[test]
fn secondary_tools_open_in_more_popover_and_select_cleanly() {
    let mut settings = StoredSettings::default();
    settings.region_tools.number = true;
    settings.region_tools.spotlight = true;
    settings.region_tools.erase = true;
    let view = PreviewView::with_frame(&settings, frame(200, 120), Vec::new());
    let mut harness = harness(view);
    harness.run_steps(2);

    harness
        .get_by_label(&i18n::t("preview.tool.more"))
        .click();
    harness.run_steps(2);
    assert!(harness.state().0.editor.more_open);
    harness
        .get_by_label(&i18n::t("preview.tool.number"))
        .click();
    harness.run_steps(2);
    assert_eq!(harness.state().0.editor.tool, ToolId::Number);
    assert!(!harness.state().0.editor.more_open);
}

#[test]
fn floating_island_renders_cleanly_in_light_and_dark_themes() {
    use crate::ui::theme::{Accent, Theme, ThemeMode};

    for (mode, dark) in [(ThemeMode::Light, false), (ThemeMode::Dark, true)] {
        let mut view = view_with(vec![rect(12.0, 12.0, 50.0, 36.0)]);
        view.show_beautify();
        view.export.apply_beautify = true;
        let mut harness = Harness::builder()
            .with_size(Vec2::new(1000.0, 640.0))
            .with_step_dt(0.05)
            .with_context_setup(move |context| {
                context.set_fonts(test_fonts());
                Theme::with(mode, Accent::Cobalt).apply(context, dark);
            })
            .build_ui_state(
                |ui, state: &mut TestState| {
                    let outcome = preview_ui(ui, &mut state.0);
                    if !outcome.is_empty() {
                        state.1.push(outcome);
                    }
                },
                (view, Vec::new()),
            );
        harness.run_steps(2);
        harness.check_accessibility();
        assert!(harness.state().0.tool_island_rect.width() > 100.0);
        assert!(
            harness.state().0.tool_island_rect.right()
                <= harness.state().0.canvas_rect.right()
        );
        let zoom_rect = harness
            .get_by_label(&i18n::t("preview.zoom.toggle_title"))
            .rect();
        assert!(
            !zoom_rect.intersects(harness.state().0.tool_island_rect),
            "展开 320px 检视器时缩放浮标不得与底部悬浮工具岛重叠"
        );
    }
}

#[test]
fn sync_preserves_dirty_beautify_options_across_set_beautify_preset_and_quality() {
    let mut persisted = StoredSettings::default();
    persisted.export.apply_beautify = false;
    persisted.export.beautify.padding = 48;
    persisted.export.beautify.radius = 12;
    persisted.export.beautify.shadow = true;

    let mut view = PreviewView::with_frame(&persisted, frame(200, 120), Vec::new());
    view.show_beautify();
    let mut harness = harness(view);
    harness.run_steps(2);

    // 在 apply_beautify = false 时修改阴影开关并调整留白/圆角，模拟预览内实时编辑。
    {
        let v = &mut harness.state_mut().0;
        v.export.beautify.padding = 84;
        v.export.beautify.radius = 24;
    }
    harness
        .get_by_role_and_label(
            egui::accesskit::Role::CheckBox,
            &i18n::t("preview.beautify.shadow"),
        )
        .click();
    harness.run_steps(2);
    assert!(commands(&harness).contains(&PreviewCommand::SetBeautify(true)));

    // 模拟 runtime.rs 处理 SetBeautify(true) 后立即回调 view.sync(&settings)（旧 padding/radius/shadow）。
    persisted.export.apply_beautify = true;
    harness.state_mut().0.sync(&persisted);
    harness.run_steps(1);
    {
        let beautify = &harness.state().0.export.beautify;
        assert!(harness.state().0.export.apply_beautify);
        assert_eq!(beautify.padding, 84, "SetBeautify 同步不得回弹内边距");
        assert_eq!(beautify.radius, 24, "SetBeautify 同步不得回弹圆角");
        assert!(!beautify.shadow, "SetBeautify 同步不得回弹阴影开关");
    }

    // 模拟切换预设卡后 runtime.rs 回调 view.sync(&settings)。
    harness
        .get_by_label(&i18n::t("settings.export.preset.ocean"))
        .click();
    harness.run_steps(2);
    assert!(commands(&harness).contains(&PreviewCommand::SetBeautifyPreset("ocean".into())));
    persisted.export.beautify.preset = "ocean".into();
    harness.state_mut().0.sync(&persisted);
    harness.run_steps(1);
    {
        let beautify = &harness.state().0.export.beautify;
        assert_eq!(beautify.preset, "ocean");
        assert_eq!(beautify.padding, 84, "切换预设同步不得丢失内边距");
        assert_eq!(beautify.radius, 24, "切换预设同步不得丢失圆角");
        assert!(!beautify.shadow, "切换预设同步不得丢失阴影开关");
    }

    // 模拟更改保存质量后 runtime.rs 回调 view.sync(&settings)。
    persisted.export.quality = crate::settings::ExportQuality::Medium;
    harness.state_mut().0.sync(&persisted);
    {
        let export = &harness.state().0.export;
        assert_eq!(export.quality, crate::settings::ExportQuality::Medium);
        assert_eq!(export.beautify.padding, 84);
        assert_eq!(export.beautify.radius, 24);
        assert!(!export.beautify.shadow);
    }

    // 运行时持久化并消费 dirty 标记后，后续外部设置同步应正常生效。
    assert!(harness.state_mut().0.take_beautify_options_dirty());
    persisted.export.beautify.padding = 32;
    persisted.export.beautify.radius = 8;
    persisted.export.beautify.shadow = true;
    harness.state_mut().0.sync(&persisted);
    let beautify = &harness.state().0.export.beautify;
    assert_eq!(beautify.padding, 32);
    assert_eq!(beautify.radius, 8);
    assert!(beautify.shadow);
}

#[test]
fn minimum_window_with_inspector_keeps_island_hud_and_zoom_inside_canvas_without_overlap() {
    let mut settings = StoredSettings::default();
    settings.region_tools.number = true;
    settings.region_tools.spotlight = true;
    settings.region_tools.magnifier = true;
    settings.region_tools.bubble = true;
    settings.region_tools.sticker = true;
    settings.region_tools.erase = true;
    settings.region_tools.ocr = true;
    settings.region_tools.qr = true;

    for tab in [InspectorTab::Ocr, InspectorTab::Beautify] {
        let mut view = PreviewView::with_frame(&settings, frame(1920, 1080), Vec::new());
        // 选中次级工具以覆盖最宽场景（6 主工具 + 1 当前次级工具 + 更多 + 撤销/重做/删除）。
        view.editor.select_tool(ToolId::Number);
        match tab {
            InspectorTab::Ocr => view.show_ocr(),
            InspectorTab::Beautify => view.show_beautify(),
            InspectorTab::Qr => view.show_qr(),
        }
        view.set_note_key("preview.note.ocr_running");

        let mut harness = harness(view);
        harness.set_size(Vec2::new(640.0, 480.0));
        harness.run_steps(3);
        harness.check_accessibility();

        let canvas = harness.state().0.canvas_rect;
        let island = harness.state().0.tool_island_rect;
        assert!(
            island.left() >= canvas.left() && island.right() <= canvas.right(),
            "640×480 展开检视器({tab:?})时悬浮工具岛不应超出画布左右边界: island={island:?}, canvas={canvas:?}"
        );
        assert!(
            island.bottom() <= canvas.bottom(),
            "悬浮工具岛底边不应超出画布: island={island:?}, canvas={canvas:?}"
        );

        for key in [
            "preview.tool.arrow",
            "preview.tool.rect",
            "preview.tool.ellipse",
            "preview.tool.highlighter",
            "preview.tool.mosaic",
            "preview.tool.text",
            "preview.tool.number",
            "preview.tool.more",
            "preview.tool.undo",
            "preview.tool.redo",
            "preview.tool.delete",
        ] {
            let rect = harness.get_by_label(&i18n::t(key)).rect();
            assert!(
                rect.left() >= canvas.left() && rect.right() <= canvas.right(),
                "最小窗口展开检视器({tab:?})时按钮 {key} 不应被裁切: rect={rect:?}, canvas={canvas:?}"
            );
            assert!(
                rect.top() >= canvas.top() && rect.bottom() <= canvas.bottom(),
                "最小窗口展开检视器({tab:?})时按钮 {key} 应在画布纵向范围内: rect={rect:?}, canvas={canvas:?}"
            );
        }

        // 状态徽标应垂直堆叠在尺寸徽标下方，不得与右上角缩放浮标重叠。
        let status_rect = harness
            .get_by_label(&i18n::t("preview.note.ocr_running"))
            .rect();
        for zoom_key in [
            "preview.zoom.out",
            "preview.zoom.toggle_title",
            "preview.zoom.in",
        ] {
            let zoom_rect = harness.get_by_label(&i18n::t(zoom_key)).rect();
            assert!(
                !status_rect.intersects(zoom_rect),
                "窄画布({tab:?})状态提示不得与缩放控件 {zoom_key} 重叠: status={status_rect:?}, zoom={zoom_rect:?}"
            );
        }
    }
}

#[test]
fn more_tools_popover_hides_style_capsule_and_stays_inside_canvas() {
    let mut settings = StoredSettings::default();
    settings.region_tools.number = true;
    settings.region_tools.spotlight = true;
    settings.region_tools.magnifier = true;
    settings.region_tools.bubble = true;
    settings.region_tools.sticker = true;
    settings.region_tools.erase = true;

    let color_label = format!(
        "{} {}",
        i18n::t("preview.style.color"),
        crate::ui::annotation::registry::STYLE_COLORS[0]
    );

    for (window_size, open_inspector) in [
        (Vec2::new(1000.0, 640.0), false),
        (Vec2::new(640.0, 480.0), true),
    ] {
        let mut view = PreviewView::with_frame(&settings, frame(200, 120), Vec::new());
        if open_inspector {
            view.show_beautify();
        }
        let mut harness = harness(view);
        harness.set_size(window_size);
        harness.run_steps(2);

        // 展开更多工具前，上下文样式胶囊可见。
        assert!(
            harness.query_by_label(&color_label).is_some(),
            "默认状态下上下文样式胶囊应可见"
        );

        // 点击「更多」展开次级工具弹层：样式胶囊必须隐去以避免重叠遮挡。
        harness
            .get_by_label(&i18n::t("preview.tool.more"))
            .click();
        harness.run_steps(2);
        assert!(harness.state().0.editor.more_open);
        assert!(
            harness.query_by_label(&color_label).is_none(),
            "展开更多工具弹层时上下文样式胶囊应自动隐去以避免重叠"
        );

        let canvas = harness.state().0.canvas_rect;
        let island = harness.state().0.tool_island_rect;
        for key in [
            "preview.tool.number",
            "preview.tool.spotlight",
            "preview.tool.magnifier",
            "preview.tool.bubble",
            "preview.tool.sticker",
            "preview.tool.erase",
        ] {
            let rect = harness.get_by_label(&i18n::t(key)).rect();
            assert!(
                rect.left() >= canvas.left() && rect.right() <= canvas.right(),
                "更多工具弹层按钮 {key} 不得越出画布（覆盖检视器）: rect={rect:?}, canvas={canvas:?}"
            );
            assert!(
                rect.bottom() <= island.top(),
                "更多工具弹层按钮 {key} 应位于工具岛外框上方且不重叠: rect={rect:?}, island={island:?}"
            );
        }

        // 选择一个次级工具后弹层自动收起且样式胶囊恢复可见。
        harness
            .get_by_label(&i18n::t("preview.tool.spotlight"))
            .click();
        harness.run_steps(2);
        assert_eq!(harness.state().0.editor.tool, ToolId::Spotlight);
        assert!(!harness.state().0.editor.more_open);
        assert!(harness
            .query_by_role_and_label(
                egui::accesskit::Role::Slider,
                &i18n::t("preview.style.dim"),
            )
            .is_some());
    }
}

#[test]
fn advance_ime_composing_tracks_preedit_commit_and_empty_preedit() {
    use egui::{Event, ImeEvent};

    // 非空 Preedit 进入跨帧组合态。
    assert_eq!(
        advance_ime_composing(
            false,
            &[Event::Ime(ImeEvent::Preedit {
                text: "ni".into(),
                active_range_chars: None,
            })]
        ),
        (true, true)
    );
    // 下一帧无 IME 事件但仍处于组合态（候选框等待选词）：保持受保护。
    assert_eq!(advance_ime_composing(true, &[]), (true, true));
    // 提交瞬间同帧仍受保护（防止选词 Enter 误关文本框），下一帧退出组合态。
    assert_eq!(
        advance_ime_composing(true, &[Event::Ime(ImeEvent::Commit("你".into()))]),
        (true, false)
    );
    // 空 Preedit 退出组合态。
    assert_eq!(
        advance_ime_composing(
            true,
            &[Event::Ime(ImeEvent::Preedit {
                text: String::new(),
                active_range_chars: None,
            })]
        ),
        (true, false)
    );
    // 非组合态且无 IME 事件时放行 Enter/Esc。
    assert_eq!(advance_ime_composing(false, &[]), (false, false));
}

#[test]
fn text_editor_preserves_draft_across_ime_composition_frames_on_enter_escape_and_blur() {
    use egui::{Event, ImeEvent, Key};

    let mut view = view_with(Vec::new());
    view.editor.select_tool(ToolId::Text);
    view.editor.begin_text(20.0, 20.0);
    let mut harness = harness(view);
    harness.run();
    assert!(harness.state().0.editor.text.is_some());

    // Frame 1: 进入 IME 预编辑。
    harness.input_mut().events.push(Event::Ime(ImeEvent::Preedit {
        text: "nihao".into(),
        active_range_chars: None,
    }));
    harness.step();
    assert!(harness.state().0.ime_composing);
    assert!(harness.state().0.editor.text.is_some());

    // Frame 2: 无 IME 事件的后续帧按 Enter（选词/确认拼音），不得提前提交关闭文本框。
    harness.key_press(Key::Enter);
    harness.step();
    assert!(
        harness.state().0.editor.text.is_some(),
        "Enter during cross-frame IME composition must not close preview text editor"
    );
    assert!(harness.state().0.editor.annotations().is_empty());

    // Frame 3: 组合态中按 Escape（取消候选框），不得取消文本框。
    harness.key_press(Key::Escape);
    harness.step();
    assert!(
        harness.state().0.editor.text.is_some(),
        "Escape during cross-frame IME composition must not cancel preview text editor"
    );

    // Frame 4: 组合态中候选框引起短暂失焦，不得自动提交关闭文本框，且应维持焦点恢复。
    let focused_id = harness.ctx.memory(|m| m.focused());
    if let Some(id) = focused_id {
        harness.ctx.memory_mut(|m| m.surrender_focus(id));
    }
    harness.step();
    assert!(
        harness.state().0.editor.text.is_some(),
        "Transient focus loss during IME composition must not close preview text editor"
    );

    // 同帧携带 ImeEvent::Commit + Key::Enter：写入汉字且本帧不关闭文本框，同时退出组合态。
    // 使用随包 NotoSansSC-Subset.ttf 必含的「中文」，确保无系统中文字体的 Linux CI 不因缺字 panic。
    harness
        .input_mut()
        .events
        .push(Event::Ime(ImeEvent::Commit("中文".into())));
    harness.input_mut().events.push(Event::Key {
        key: Key::Enter,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: Modifiers::NONE,
    });
    harness.step();
    assert!(
        harness.state().0.editor.text.is_some(),
        "Enter on the same frame as ImeEvent::Commit must not close preview text editor"
    );
    assert!(!harness.state().0.ime_composing);

    // 下一帧已退出组合态，此时按 Enter 正常确认提交。
    harness.key_press(Key::Enter);
    harness.step();
    assert!(harness.state().0.editor.text.is_none());
    assert_eq!(harness.state().0.editor.annotations().len(), 1);
    match &harness.state().0.editor.annotations()[0] {
        Annotation::Text { text, .. } => assert!(
            text.contains("中文"),
            "committed text should preserve IME Chinese output, got {text:?}"
        ),
        other => panic!("expected text annotation, got {other:?}"),
    }
}

#[test]
fn selected_annotation_supports_keyboard_nudge_and_duplicate() {
    let view = view_with(vec![rect(40.0, 40.0, 80.0, 50.0)]);
    let mut harness = harness(view);
    harness.run();
    assert!(harness.state_mut().0.editor.select_at(60.0, 60.0));
    harness.run();

    // 方向键微调 1px，Shift+方向键微调 10px。
    harness.key_press(Key::ArrowRight);
    harness.step();
    harness.key_press_modifiers(Modifiers::SHIFT, Key::ArrowDown);
    harness.step();
    match &harness.state().0.editor.annotations()[0] {
        Annotation::Rect { x, y, .. } => {
            assert_eq!((*x, *y), (41.0, 50.0));
        }
        other => panic!("expected nudged rect, got {other:?}"),
    }

    // Cmd/Ctrl+D 复制选中图元并选中新副本。
    harness.key_press_modifiers(Modifiers::COMMAND, Key::D);
    harness.step();
    assert_eq!(harness.state().0.editor.annotations().len(), 2);
    assert_eq!(harness.state().0.editor.selected_index(), Some(1));
}
