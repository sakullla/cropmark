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

#[test]
fn preview_upload_reuses_original_pixels_and_keeps_only_latest_frame() {
    let initial = frame(40, 30);
    let pixels = initial.rgba.as_ptr();
    let mut view = PreviewView::with_frame(&StoredSettings::default(), initial, vec![]);
    assert_eq!(view.source_frame.as_ref().unwrap().rgba.as_ptr(), pixels);
    let replacement = frame(30, 40);
    let pixels = replacement.rgba.as_ptr();
    view.set_frame_pixels(replacement);
    view.upload_pending(&egui::Context::default());
    assert_eq!(view.source_frame.as_ref().unwrap().rgba.as_ptr(), pixels);
    assert_eq!(view.texture.as_ref().unwrap().resolution(), [30, 40]);
    assert!(!view.upload_pending);
}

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
        filled: false,
        dashed: false,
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
        .get_by_label(&i18n::t("preview.action.more"))
        .click();
    harness.run_steps(2);
    harness.check_accessibility();
    harness
        .get_by_label(&i18n::t("preview.quality.medium_title"))
        .click();
    harness.run_steps(2);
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
    // R4/R9：预览内调参仅更新当次会话态，不自动写盘污染全局默认。
    assert!(commands(&harness).is_empty());

    let preset = i18n::t("settings.export.preset.slate");
    harness.get_by_label(&preset).click();
    harness.run();
    assert_eq!(harness.state().0.export.beautify.preset, "slate");
    assert!(commands(&harness).is_empty());

    // 显式点击「设为默认」才下发持久化命令。
    harness
        .get_by_label(&i18n::t("preview.beautify.set_default"))
        .click();
    harness.run();
    assert!(commands(&harness).iter().any(|cmd| matches!(
        cmd,
        PreviewCommand::SaveBeautifyDefaults { apply_beautify: true, options } if options.preset == "slate"
    )));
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
        crate::ui::ocr::OcrState::Running(_)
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
        !matches!(state.0.ocr.state, crate::ui::ocr::OcrState::Running(_)),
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
    // 单码场景：只展示单一复制按钮，无重复「复制全部 / 复制所选」或行内复制图标。
    let mut single = view_with(Vec::new());
    single.show_qr();
    single.apply_qr(Ok(crate::qr::QrPayload {
        contents: vec!["https://example.com".into()],
        codes: vec![crate::qr::QrCode {
            text: "https://example.com".into(),
            x: 10,
            y: 10,
            width: 80,
            height: 80,
        }],
    }));
    let mut harness_single = harness(single);
    harness_single.run_steps(2);
    harness_single.check_accessibility();
    assert!(harness_single
        .query_by_label(&i18n::t("preview.action.copy_all"))
        .is_none());
    assert!(harness_single
        .query_by_label(&i18n::t("preview.ocr_panel.copy_selected"))
        .is_none());
    let canvas = harness_single.state().0.canvas_rect;
    let qr_copy_label = i18n::t("preview.qr_panel.copy");
    let copy_buttons: Vec<_> = harness_single
        .get_all_by_label(&qr_copy_label)
        .filter(|node| node.rect().left() >= canvas.right() && node.rect().top() >= canvas.top())
        .collect();
    assert_eq!(copy_buttons.len(), 1, "单码场景检视器内应仅保留 1 个复制按钮");
    copy_buttons[0].click();
    harness_single.run_steps(2);
    assert!(commands(&harness_single).contains(&PreviewCommand::CopyQr("https://example.com".into())));

    // 多码场景：提供复制全部、复制所选及逐条复制。
    let mut multi = view_with(Vec::new());
    multi.show_qr();
    multi.apply_qr(Ok(crate::qr::QrPayload {
        contents: vec!["https://example.com".into(), "WIFI:T:WPA;S:Office;P:pass123;;".into()],
        codes: vec![
            crate::qr::QrCode {
                text: "https://example.com".into(),
                x: 10,
                y: 10,
                width: 80,
                height: 80,
            },
            crate::qr::QrCode {
                text: "WIFI:T:WPA;S:Office;P:pass123;;".into(),
                x: 100,
                y: 10,
                width: 80,
                height: 80,
            },
        ],
    }));
    let mut harness_multi = harness(multi);
    harness_multi.run_steps(2);
    harness_multi.check_accessibility();
    harness_multi.state_mut().0.qr.select(1);
    harness_multi.run_steps(2);
    harness_multi
        .get_by_label(&i18n::t("preview.ocr_panel.copy_selected"))
        .click();
    harness_multi.run_steps(2);
    assert!(commands(&harness_multi).contains(&PreviewCommand::CopyQr(
        "WIFI:T:WPA;S:Office;P:pass123;;".into()
    )));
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
    view.crop = Some(super::CropState::from_bounds(10.0, 10.0, 2.0, 2.0));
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
        clone.beautify_advanced_open = self.beautify_advanced_open;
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
fn fit_keeps_image_above_controls_and_manual_zoom_reaches_the_bottom_edge() {
    let view = PreviewView::with_frame(&StoredSettings::default(), frame(1280, 720), Vec::new());
    let mut harness = harness(view);
    for size in [Vec2::new(640.0, 480.0), Vec2::new(960.0, 640.0)] {
        harness.set_size(size);
        harness.state_mut().0.fit();
        harness.run_steps(4);
        let view = &mut harness.state_mut().0;
        let rect = view.canvas_rect;
        let viewport = view.image_viewport(rect);
        let fit = view.frame_view(rect);
        let image = Rect::from_min_size(fit.origin, view.image_size() * fit.scale);
        assert!(viewport.contains_rect(image));
        assert!(image.bottom() < view.tool_island_rect.top() - 35.0);
        assert!(image.top() >= viewport.top() && image.top() > rect.top() + 8.0);

        let anchor = viewport.center() + Vec2::new(25.0, 15.0);
        let before = fit.to_frame(anchor);
        view.set_scale(rect, 1.0, Some(anchor));
        let after = view.frame_view(rect).to_frame(anchor);
        assert!((before.0 - after.0).abs() < 0.01 && (before.1 - after.1).abs() < 0.01);
        view.pan = Vec2::splat(-10000.0);
        let bottom = view.frame_view(rect).origin.y + view.image_size().y;
        assert!((bottom - viewport.bottom()).abs() < 0.01);
    }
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

    // 切换预设卡自动启用本次预览美化并标记会话态脏位，但不立即写盘。
    harness
        .get_by_label(&i18n::t("settings.export.preset.ocean"))
        .click();
    harness.run_steps(2);
    assert_eq!(harness.state().0.export.beautify.preset, "ocean");
    assert!(harness.state().0.export.apply_beautify);
    assert!(commands(&harness).is_empty());

    // 切换 16:9 画幅比例与点击「重置」恢复默认配置。
    harness.get_by_label("16:9").click();
    harness.run_steps(2);
    assert_eq!(
        harness.state().0.export.beautify.aspect_ratio,
        crate::beautify::BeautifyAspectRatio::Ratio16x9
    );
    assert!(harness.state_mut().0.take_beautify_options_dirty());

    harness
        .get_by_label(&i18n::t("preview.beautify.reset"))
        .click();
    harness.run_steps(2);
    assert_eq!(harness.state().0.export.beautify.preset, "paper");
    assert_eq!(
        harness.state().0.export.beautify.aspect_ratio,
        crate::beautify::BeautifyAspectRatio::Auto
    );
    assert!(!harness.state().0.export.apply_beautify);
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
            background: false,
        },
    ]);
    let mut harness = harness(view);
    harness.run();

    // 未选中任何标注时，上下文样式胶囊不应渲染无意义的 4 个 Z-order 按钮。
    assert!(harness
        .query_by_label(&i18n::t("preview.style.bring_to_front"))
        .is_none());
    assert!(harness
        .query_by_label(&i18n::t("preview.style.send_to_back"))
        .is_none());

    // 选中第一个矩形后，去除静态 selected_hint 角标，同时按需展示 Z-order 与就地样式控件。
    assert!(harness.state_mut().0.editor.select_at(20.0, 20.0));
    harness.run_steps(2);
    assert!(harness
        .query_by_label(&i18n::t("preview.style.selected_hint"))
        .is_none());
    assert!(harness
        .query_by_label(&i18n::t("preview.style.bring_to_front"))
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

    // 预览内临时调整会话美化参数（留白/圆角/预设），不触发落盘。
    {
        let v = &mut harness.state_mut().0;
        v.export.beautify.padding = 84;
        v.export.beautify.radius = 24;
        v.export.beautify.shadow = false;
    }
    harness
        .get_by_label(&i18n::t("settings.export.preset.ocean"))
        .click();
    harness.run_steps(2);
    assert!(commands(&harness).is_empty());

    // 模拟外部更改保存质量后 runtime.rs 回调 view.sync(&settings)：会话态美化参数应完整保留。
    persisted.export.quality = crate::settings::ExportQuality::Medium;
    harness.state_mut().0.sync(&persisted);
    {
        let export = &harness.state().0.export;
        assert_eq!(export.quality, crate::settings::ExportQuality::Medium);
        assert_eq!(export.beautify.preset, "ocean");
        assert_eq!(export.beautify.padding, 84);
        assert_eq!(export.beautify.radius, 24);
        assert!(!export.beautify.shadow);
    }

    // 载入新截图会话后，自动回到全局默认美化配置，不继承上一次临时调参。
    harness.state_mut().0.load(PreviewInput {
        frame: frame(120, 80),
        annotations: Vec::new(),
        writeback: None,
        mode: CaptureMode::Region,
        long_capture: false,
        copy_state: 0,
        generation: 99,
    });
    {
        let export = &harness.state().0.export;
        assert!(!export.apply_beautify);
        assert_eq!(export.beautify.preset, "paper");
        assert_eq!(export.beautify.padding, 48);
        assert_eq!(export.beautify.radius, 12);
        assert!(export.beautify.shadow);
    }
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
        // 这里只验证布局。高负载下加载字体或渲染多帧可能超过提示的自动隐藏时间。
        view.note.as_mut().unwrap().until = None;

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
    // 空心矩形按描边边缘命中选中，中心不截胡绘制。
    assert!(!harness.state_mut().0.editor.select_at(80.0, 65.0));
    assert!(harness.state_mut().0.editor.select_at(40.0, 60.0));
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

#[test]
fn ctrl_enter_emits_copy_and_close_without_dropping_copy() {
    let mut harness = harness(view_with(vec![rect(10.0, 10.0, 40.0, 30.0)]));
    harness.run();
    harness.key_press_modifiers(Modifiers::COMMAND, Key::Enter);
    harness.run();
    assert!(
        commands(&harness).contains(&PreviewCommand::CopyAndClose),
        "Ctrl/Cmd+Enter 必须发出 CopyAndClose 而非直接关闭丢弃复制"
    );
    assert_ne!(
        harness.state().1.last(),
        Some(&PreviewOutcome::Close),
        "复制完成前不得立即返回 Close 丢弃命令"
    );
}

#[test]
fn escape_clears_selected_annotation_before_closing_preview() {
    let view = view_with(vec![rect(10.0, 10.0, 60.0, 40.0)]);
    let mut harness = harness(view);
    harness.run();
    assert!(harness.state_mut().0.editor.select_at(10.0, 25.0));
    harness.run();

    // 第一次按 Esc 先取消选中，不关闭窗口。
    harness.key_press(Key::Escape);
    harness.run();
    assert_eq!(harness.state().0.editor.selected_index(), None);
    assert_ne!(harness.state().1.last(), Some(&PreviewOutcome::Close));

    // 第二次按 Esc 关闭预览窗。
    harness.key_press(Key::Escape);
    harness.run();
    assert_eq!(harness.state().1.last(), Some(&PreviewOutcome::Close));
}

#[test]
fn qr_mode_canvas_click_selects_qr_and_never_creates_annotations() {
    let mut view = view_with(Vec::new());
    view.editor.select_tool(ToolId::Text);
    view.show_qr();
    view.apply_qr(Ok(crate::qr::QrPayload {
        contents: vec!["https://a.example".into(), "https://b.example".into()],
        codes: vec![
            crate::qr::QrCode {
                text: "https://a.example".into(),
                x: 10,
                y: 10,
                width: 40,
                height: 40,
            },
            crate::qr::QrCode {
                text: "https://b.example".into(),
                x: 100,
                y: 20,
                width: 50,
                height: 50,
            },
        ],
    }));
    let mut harness = harness(view);
    harness.run_steps(2);
    let canvas_rect = harness.state().0.canvas_rect;
    let view_xform = harness.state().0.frame_view(canvas_rect);
    let second_qr_screen = view_xform.to_screen(120.0, 40.0);

    harness.input_mut().events.push(egui::Event::PointerMoved(second_qr_screen));
    harness.input_mut().events.push(egui::Event::PointerButton {
        pos: second_qr_screen,
        button: egui::PointerButton::Primary,
        pressed: true,
        modifiers: Modifiers::NONE,
    });
    harness.step();
    harness.input_mut().events.push(egui::Event::PointerButton {
        pos: second_qr_screen,
        button: egui::PointerButton::Primary,
        pressed: false,
        modifiers: Modifiers::NONE,
    });
    harness.step();

    assert_eq!(harness.state().0.qr.selected, 1, "点击画布二维码框应选中对应项");
    assert!(
        harness.state().0.editor.is_empty() && harness.state().0.editor.text.is_none(),
        "QR 模式下点击画布绝不得穿透创建标注或文本框"
    );
}

#[test]
fn qr_panel_exposes_inline_copy_and_safe_http_url_confirmation_only() {
    let mut view = view_with(Vec::new());
    view.show_qr();
    view.apply_qr(Ok(crate::qr::QrPayload {
        contents: vec!["https://safe.example/doc".into(), "javascript:alert(1)".into()],
        codes: vec![
            crate::qr::QrCode {
                text: "https://safe.example/doc".into(),
                x: 10,
                y: 10,
                width: 50,
                height: 50,
            },
            crate::qr::QrCode {
                text: "javascript:alert(1)".into(),
                x: 80,
                y: 10,
                width: 50,
                height: 50,
            },
        ],
    }));
    let mut harness = harness(view);
    harness.run_steps(2);
    harness.check_accessibility();

    // 仅 https 链接有「打开链接」入口（共 1 个，javascript: 不得提供打开按钮）。
    let open_label = i18n::t("preview.qr_panel.open_url");
    let open_buttons: Vec<_> = harness.get_all_by_label(&open_label).collect();
    assert_eq!(open_buttons.len(), 1);
    open_buttons[0].click();
    harness.run_steps(2);

    // 点击打开后必须先呈现内联二次确认条，尚未发出 OpenQrUrl。
    assert_eq!(
        harness.state().0.qr.confirm_open_url.as_deref(),
        Some("https://safe.example/doc")
    );
    assert!(!commands(&harness)
        .iter()
        .any(|c| matches!(c, PreviewCommand::OpenQrUrl(_))));

    // 点击确认打开后才下发 OpenQrUrl。
    harness
        .get_by_label(&i18n::t("preview.qr_panel.open_confirm"))
        .click();
    harness.run_steps(2);
    assert!(commands(&harness).contains(&PreviewCommand::OpenQrUrl(
        "https://safe.example/doc".into()
    )));
    assert!(harness.state().0.qr.confirm_open_url.is_none());
}

#[test]
fn ocr_running_shows_stage_and_cancel_emits_cancel_ocr() {
    let mut view = view_with(Vec::new());
    view.show_ocr();
    view.ocr.start();
    view.ocr.set_stage(crate::ocr::OcrStage::Recognizing);
    view.set_busy(true);
    let mut harness = harness(view);
    harness.run_steps(2);
    harness.check_accessibility();

    let stage_text = i18n::t("preview.note.ocr_stage.recognizing");
    assert!(harness.get_all_by_label(&stage_text).count() >= 1);

    harness
        .get_by_label(&i18n::t("preview.ocr_panel.cancel"))
        .click();
    harness.run_steps(2);
    assert!(commands(&harness).contains(&PreviewCommand::CancelOcr));
    assert!(!harness.state().0.busy);
    assert_eq!(harness.state().0.ocr.state, crate::ui::ocr::OcrState::Idle);
}

#[test]
fn ocr_copy_selected_is_disabled_when_empty_and_search_enter_focuses_canvas() {
    let settings = StoredSettings::default();
    let mut view = PreviewView::with_frame(&settings, frame(1600, 1200), Vec::new());
    view.show_ocr();
    view.ocr.set_document(crate::ocr::OcrDocument {
        spans: vec![
            crate::ocr::hit::TextSpan {
                text: "top keyword".into(),
                x: 80.0,
                y: 80.0,
                width: 140.0,
                height: 24.0,
            },
            crate::ocr::hit::TextSpan {
                text: "bottom keyword".into(),
                x: 1300.0,
                y: 1050.0,
                width: 180.0,
                height: 24.0,
            },
        ],
        full_text: "top keyword\nbottom keyword".into(),
    });
    let mut harness = harness(view);
    harness.run_steps(2);

    // 尚未选中任何文本块且无搜索命中时，「复制所选」按钮必须禁用。
    let copy_selected_label = i18n::t("preview.ocr_panel.copy_selected");
    let copy_sel = harness.get_by_label(&copy_selected_label);
    assert!(copy_sel.accesskit_node().is_disabled());

    // 放大至 200% 后搜索关键词并按 Enter 跳转，画布视口应自动跟随平移。
    let canvas_rect = harness.state().0.canvas_rect;
    harness.state_mut().0.set_scale(canvas_rect, 2.0, None);
    harness.run_steps(1);

    let search = harness.get_by_role(egui::accesskit::Role::TextInput);
    search.focus();
    search.type_text("keyword");
    harness.run_steps(3);
    assert!(
        !harness
            .get_by_label(&i18n::t("preview.ocr_panel.copy_selected"))
            .accesskit_node()
            .is_disabled(),
        "有搜索命中时「复制所选」应启用"
    );
    let pan_first = harness.state().0.pan;

    harness.key_press(Key::Enter);
    harness.run_steps(4);
    assert_eq!(harness.state().0.ocr.current, Some(1));
    let pan_second = harness.state().0.pan;
    assert!(
        (pan_second - pan_first).length() > 10.0,
        "按 Enter 切换搜索命中应驱动放大画布平移定位: first={pan_first:?}, second={pan_second:?}"
    );

    harness.key_press_modifiers(Modifiers::SHIFT, Key::Enter);
    harness.run_steps(4);
    assert_eq!(harness.state().0.ocr.current, Some(0));
}

#[test]
fn crop_state_supports_edge_resize_move_and_shift_square() {
    let mut crop = super::CropState::from_bounds(20.0, 20.0, 100.0, 80.0);
    let frame_sz = (400.0, 300.0);

    // 拖拽右边缘手柄微调宽度。
    crop.begin_drag(120.0, 60.0, 8.0, frame_sz);
    crop.update_drag(180.0, 60.0, false, frame_sz);
    crop.end_drag();
    assert!((crop.width - 160.0).abs() < 0.01);
    assert!((crop.height - 80.0).abs() < 0.01);

    // 框内拖动整体平移。
    crop.begin_drag(100.0, 60.0, 8.0, frame_sz);
    crop.update_drag(140.0, 90.0, false, frame_sz);
    crop.end_drag();
    assert!((crop.x - 60.0).abs() < 0.01);
    assert!((crop.y - 50.0).abs() < 0.01);

    // Shift 拖角锁定正方形。
    crop.begin_drag(60.0 + 160.0, 50.0 + 80.0, 8.0, frame_sz);
    crop.update_drag(60.0 + 140.0, 50.0 + 90.0, true, frame_sz);
    crop.end_drag();
    assert!((crop.width - crop.height).abs() < 0.01);
}

#[test]
fn pixel_effect_annotations_bake_real_pixels_into_preview_texture() {
    let view = view_with(vec![Annotation::Mosaic {
        x: 10.0,
        y: 10.0,
        width: 40.0,
        height: 40.0,
        block: 8,
    }]);
    let mut harness = harness(view);
    harness.run_steps(2);
    assert!(
        harness.state().0.baked_texture.is_some(),
        "存在马赛克等像素图元时应烘焙真实像素预览纹理"
    );

    // 移除像素图元后自动释放烘焙纹理，恢复零开销原图路径。
    harness.state_mut().0.editor.set_annotations(Vec::new());
    harness.run_steps(2);
    assert!(harness.state().0.baked_texture.is_none());
}

#[test]
fn style_panel_persists_annotation_defaults_and_exposes_pre_draw_mosaic_blur_sliders() {
    let mut harness = harness(view_with(Vec::new()));
    harness.run_steps(2);

    // 修改默认颜色应发出 SaveAnnotationDefaults 跨会话持久化命令。
    let blue = crate::ui::annotation::registry::STYLE_COLORS[1];
    let blue_label = format!("{} {blue}", i18n::t("preview.style.color"));
    harness.get_by_label(&blue_label).click();
    harness.run_steps(2);
    assert!(
        commands(&harness)
            .iter()
            .any(|cmd| matches!(cmd, PreviewCommand::SaveAnnotationDefaults(d) if d.color == blue)),
        "调整工具默认颜色应触发 SaveAnnotationDefaults 持久化"
    );

    // 切到马赛克/模糊工具时，画前样式条应暴露块大小与模糊强度滑块。
    harness
        .get_by_label(&i18n::t("preview.tool.mosaic"))
        .click();
    harness.run_steps(2);
    assert!(harness
        .query_by_role_and_label(
            egui::accesskit::Role::Slider,
            &i18n::t("preview.tool.mosaic"),
        )
        .is_some());

    harness
        .get_by_label(&i18n::t("preview.tool.blur_title"))
        .click();
    harness.run_steps(2);
    assert!(harness
        .query_by_role_and_label(
            egui::accesskit::Role::Slider,
            &i18n::t("preview.tool.blur"),
        )
        .is_some());
}

#[test]
fn pixel_bake_preserves_annotation_z_order_identical_to_rasterize() {
    let source = frame(120, 80);
    let red_rect = Annotation::Rect {
        x: 10.0,
        y: 10.0,
        width: 50.0,
        height: 40.0,
        color: "#ff0000".into(),
        stroke_width: None,
        filled: true,
        dashed: false,
    };
    let mosaic_over = Annotation::Mosaic {
        x: 20.0,
        y: 20.0,
        width: 40.0,
        height: 30.0,
        block: 8,
    };
    let top_rect = rect(70.0, 10.0, 30.0, 30.0);
    let ops = vec![red_rect.clone(), mosaic_over.clone(), top_rect];

    let (baked_prefix, draft_baked, baked_ops) =
        super::pixel_bake_plan(&ops, None).expect("应生成像素前缀烘焙计划");
    assert_eq!(baked_prefix, 2);
    assert!(!draft_baked);
    assert_eq!(baked_ops, vec![red_rect, mosaic_over.clone()]);

    let baked_rgba = super::render_pixel_bake_rgba(&source, &baked_ops, false);
    let exported = crate::annotate::raster::rasterize(&source, &ops[..2]).unwrap();
    assert_eq!(
        baked_rgba, exported.rgba,
        "前缀烘焙像素必须与 rasterize 导出逐字节一致"
    );

    let mosaic_only = crate::annotate::raster::rasterize(&source, &[mosaic_over]).unwrap();
    assert_ne!(
        baked_rgba, mosaic_only.rgba,
        "马赛克之前的填充矩形必须已被烘焙并受马赛克作用，而非跳过后叠在最顶层"
    );

    // 像素草稿应把全部既有图元与该草稿按原顺序一并纳入前缀烘焙。
    let draft_blur = Annotation::Blur {
        x: 15.0,
        y: 15.0,
        width: 40.0,
        height: 30.0,
        sigma: 6.0,
    };
    let (draft_prefix, is_draft_baked, draft_baked_ops) =
        super::pixel_bake_plan(&ops, Some(&draft_blur)).expect("像素草稿应生成烘焙计划");
    assert_eq!(draft_prefix, ops.len());
    assert!(is_draft_baked);
    assert_eq!(draft_baked_ops.len(), ops.len() + 1);
    assert_eq!(draft_baked_ops.last(), Some(&draft_blur));
}

#[test]
fn preview_take_dirty_aggregates_subview_dirty_and_repaints_empty_ocr_marquee_release() {
    let mut view = view_with(Vec::new());
    view.show_ocr();
    view.ocr.set_document(crate::ocr::OcrDocument {
        spans: vec![crate::ocr::hit::TextSpan {
            text: "左上角".into(),
            x: 5.0,
            y: 5.0,
            width: 30.0,
            height: 16.0,
        }],
        full_text: "左上角".into(),
    });
    let _ = view.take_dirty();
    assert!(!view.take_dirty());

    // 子视图单独置脏也必须通过 PreviewView::take_dirty() 上报。
    view.editor.mark_dirty();
    assert!(view.take_dirty());
    assert!(!view.take_dirty());

    view.qr.set_payload(crate::qr::QrPayload {
        contents: vec!["https://example.com".into()],
        codes: vec![crate::qr::QrCode {
            text: "https://example.com".into(),
            x: 10,
            y: 10,
            width: 30,
            height: 30,
        }],
    });
    assert!(view.take_dirty());
    assert!(!view.take_dirty());

    // 在 OCR 模式下于画布空白区域拖框并松手：marquee 清空且 take_dirty 必须返回 true。
    let mut harness = harness(view);
    harness.run_steps(2);
    let canvas_rect = harness.state().0.canvas_rect;
    let xform = harness.state().0.frame_view(canvas_rect);
    let p0 = xform.to_screen(120.0, 70.0);
    let p1 = xform.to_screen(180.0, 110.0);

    harness.input_mut().events.push(egui::Event::PointerMoved(p0));
    harness.input_mut().events.push(egui::Event::PointerButton {
        pos: p0,
        button: egui::PointerButton::Primary,
        pressed: true,
        modifiers: Modifiers::NONE,
    });
    harness.step();
    harness.input_mut().events.push(egui::Event::PointerMoved(p1));
    harness.step();
    assert!(harness.state().0.ocr.marquee.is_some());
    let _ = harness.state_mut().0.take_dirty();

    harness.input_mut().events.push(egui::Event::PointerButton {
        pos: p1,
        button: egui::PointerButton::Primary,
        pressed: false,
        modifiers: Modifiers::NONE,
    });
    harness.step();
    assert!(
        harness.state().0.ocr.marquee.is_none(),
        "空白处松手应清除半透明选框"
    );
    assert!(
        harness.state_mut().0.take_dirty(),
        "空白处结束框选必须触发重绘以擦除上一帧残留选框"
    );
}

#[test]
fn ocr_panel_provides_readonly_full_text_and_syncs_multiline_selection() {
    let mut view = view_with(Vec::new());
    view.show_ocr();
    view.ocr.set_document(crate::ocr::OcrDocument {
        spans: vec![
            crate::ocr::hit::TextSpan {
                text: "第一行 alpha".into(),
                x: 10.0,
                y: 10.0,
                width: 90.0,
                height: 18.0,
            },
            crate::ocr::hit::TextSpan {
                text: "第二行 beta".into(),
                x: 10.0,
                y: 40.0,
                width: 90.0,
                height: 18.0,
            },
        ],
        full_text: "第一行 alpha\n第二行 beta".into(),
    });
    // 模拟画布拖框跨两行选中。
    view.ocr.begin_marquee(5.0, 5.0);
    view.ocr.update_marquee(110.0, 65.0);
    assert!(view.ocr.finish_marquee());
    assert_eq!(view.ocr.selected_spans, vec![0, 1]);

    let mut harness = harness(view);
    harness.run_steps(2);
    harness.check_accessibility();

    // 右侧面板暴露只读多行全文文本框，允许拖选与复制但不可改写内容。
    let full_text_box = harness.get_by_role(egui::accesskit::Role::MultilineTextInput);
    assert_eq!(
        full_text_box.value().as_deref(),
        Some("第一行 alpha\n第二行 beta")
    );
    full_text_box.focus();
    full_text_box.type_text("mutated");
    harness.run_steps(2);
    assert_eq!(
        harness.state().0.ocr.full_text(),
        "第一行 alpha\n第二行 beta",
        "右侧全文选择区必须保持只读"
    );

    // 画布多行框选时，右侧面板两行均应呈选中高亮。
    let lines = harness.state().0.ocr.lines();
    assert!(lines.iter().all(|line| harness.state().0.ocr.is_line_selected(line)));
}

#[test]
fn custom_color_drag_defers_defaults_persistence_until_commit() {
    let mut harness = harness(view_with(Vec::new()));
    harness.run_steps(2);

    // 打开自定义取色弹窗并按住主键拖动色盘：视图标记待持久化，但拖动期间不得每帧落盘。
    {
        let view = &mut harness.state_mut().0;
        view.editor.custom_color_open = true;
        view.editor.custom_color_dragging = true;
        view.editor.style.color = "#123456".into();
        view.style_touched = true;
        view.defaults_dirty = true;
    }
    let hold_pos = egui::pos2(10.0, 10.0);
    harness.input_mut().events.push(egui::Event::PointerMoved(hold_pos));
    harness.input_mut().events.push(egui::Event::PointerButton {
        pos: hold_pos,
        button: egui::PointerButton::Primary,
        pressed: true,
        modifiers: Modifiers::NONE,
    });
    harness.step();
    harness.state_mut().0.editor.style.color = "#234567".into();
    harness.step();
    harness.check_accessibility();
    assert!(
        !commands(&harness)
            .iter()
            .any(|cmd| matches!(cmd, PreviewCommand::SaveAnnotationDefaults(_))),
        "拖动自定义取色器过程中不得每帧触发 SaveAnnotationDefaults"
    );

    // 松开主键结束拖动后合并提交一次 SaveAnnotationDefaults（带最终颜色）。
    harness.input_mut().events.push(egui::Event::PointerButton {
        pos: hold_pos,
        button: egui::PointerButton::Primary,
        pressed: false,
        modifiers: Modifiers::NONE,
    });
    harness.run_steps(2);
    let saves: Vec<_> = commands(&harness)
        .into_iter()
        .filter(|cmd| matches!(cmd, PreviewCommand::SaveAnnotationDefaults(d) if d.color == "#234567"))
        .collect();
    assert_eq!(saves.len(), 1, "松手后应合并发射一次 SaveAnnotationDefaults");
}

#[test]
fn select_eyedropper_ruler_shortcuts_z_order_and_shift_c_crop_work() {
    let mut harness = harness(view_with(vec![
        rect(10.0, 10.0, 40.0, 30.0),
        rect(60.0, 10.0, 40.0, 30.0),
    ]));
    harness.run();

    // V 切选择工具，D 切吸管取色并按 F 切换格式，U 切像素标尺。
    harness.key_press(egui::Key::V);
    harness.run();
    assert_eq!(harness.state().0.editor.tool, ToolId::Select);
    assert!(harness.state().0.crop.is_none());

    harness.key_press(egui::Key::D);
    harness.run();
    assert_eq!(harness.state().0.editor.tool, ToolId::Eyedropper);
    assert_eq!(
        harness.state().0.eyedropper_format,
        crate::capture::selection::ColorFormat::Hex
    );
    harness.key_press(egui::Key::F);
    harness.run();
    assert_eq!(
        harness.state().0.eyedropper_format,
        crate::capture::selection::ColorFormat::Rgb
    );

    harness.key_press(egui::Key::U);
    harness.run();
    assert_eq!(harness.state().0.editor.tool, ToolId::Ruler);

    // 选中索引 0 按 ] 置前到索引 1，按 [ 退回索引 0。
    assert!(harness.state_mut().0.editor.select_at(10.0, 20.0));
    assert_eq!(harness.state().0.editor.selected_index(), Some(0));
    harness.key_press(egui::Key::CloseBracket);
    harness.run();
    assert_eq!(harness.state().0.editor.selected_index(), Some(1));
    harness.key_press(egui::Key::OpenBracket);
    harness.run();
    assert_eq!(harness.state().0.editor.selected_index(), Some(0));

    // Shift+C 进入裁剪模式
    harness.key_press_modifiers(Modifiers::SHIFT, egui::Key::C);
    harness.run();
    assert!(harness.state().0.crop.is_some());
}

#[test]
fn incremental_pixel_bake_matches_full_bake_and_restricts_dirty_rect_on_4k_drag() {
    // 1. 像素级精确等价性校验（马赛克、模糊、放大镜、擦除连续放大/缩小/平移草稿）。
    let src = frame(240, 160);
    let committed = vec![rect(10.0, 10.0, 40.0, 30.0)];
    let base = render_committed_bake_rgba(&src, &committed);
    let mut working = base.clone();
    let mut prev_dirty = None;

    let steps = [
        Annotation::Mosaic {
            x: 30.0,
            y: 25.0,
            width: 60.0,
            height: 40.0,
            block: 8,
        },
        Annotation::Mosaic {
            x: 30.0,
            y: 25.0,
            width: 110.0,
            height: 75.0,
            block: 8,
        },
        Annotation::Blur {
            x: 70.0,
            y: 50.0,
            width: 50.0,
            height: 45.0,
            sigma: 5.0,
        },
        Annotation::Magnifier {
            x: 100.0,
            y: 30.0,
            width: 64.0,
            height: 48.0,
            zoom: 2.0,
            color: crate::annotate::DEFAULT_COLOR.into(),
        },
        Annotation::Erase {
            x: 40.0,
            y: 60.0,
            width: 50.0,
            height: 36.0,
            color: None,
        },
    ];

    for draft in &steps {
        let (upload_dirty, next_dirty) = apply_draft_incremental(
            &mut working,
            &base,
            src.width,
            src.height,
            src.scale,
            prev_dirty,
            Some(draft),
        );
        prev_dirty = next_dirty;
        assert!(upload_dirty.is_some(), "active draft must produce a dirty rect");
        let mut expected_ops = committed.clone();
        expected_ops.push(draft.clone());
        let expected = render_pixel_bake_rgba(&src, &expected_ops, true);
        assert_eq!(working, expected, "incremental bake diverged for {draft:?}");
    }

    // 撤销草稿后应完整还原为底图 base。
    let (restore_dirty, next_dirty) =
        apply_draft_incremental(&mut working, &base, src.width, src.height, src.scale, prev_dirty, None);
    assert!(restore_dirty.is_some());
    assert!(next_dirty.is_none());
    assert_eq!(working, base);

    // 2. 4K 画面拖拽局部马赛克/模糊：确认上传脏矩形远小于整帧（< 2% 像素面积）。
    let (w4k, h4k) = (3840u32, 2160u32);
    let base_4k = vec![120u8; (w4k * h4k * 4) as usize];
    let mut work_4k = base_4k.clone();
    let draft_a = Annotation::Mosaic {
        x: 600.0,
        y: 400.0,
        width: 180.0,
        height: 120.0,
        block: 10,
    };
    let (dirty_a, prev_a) =
        apply_draft_incremental(&mut work_4k, &base_4k, w4k, h4k, 1.0, None, Some(&draft_a));
    let rect_a = dirty_a.expect("4k dirty rect A");
    let area_a = u64::from(rect_a.width) * u64::from(rect_a.height);
    assert!(
        area_a < u64::from(w4k) * u64::from(h4k) / 50,
        "4K dirty rect should stay tiny, got {rect_a:?}"
    );

    let draft_b = Annotation::Blur {
        x: 620.0,
        y: 410.0,
        width: 200.0,
        height: 140.0,
        sigma: 6.0,
    };
    let (dirty_b, _) =
        apply_draft_incremental(&mut work_4k, &base_4k, w4k, h4k, 1.0, prev_a, Some(&draft_b));
    let rect_b = dirty_b.expect("4k dirty rect B");
    assert!(rect_b.width <= 260 && rect_b.height <= 200, "got {rect_b:?}");
}

#[test]
fn rounded_beautify_clips_vector_annotations_via_unified_bake_plan() {
    let vector_ops = vec![rect(0.0, 0.0, 40.0, 30.0)];
    // 未开圆角裁切时，纯矢量标注无需烘焙（零开销直绘）。
    assert_eq!(pixel_bake_plan_ex(&vector_ops, None, false), None);
    // 开启圆角裁切（force_bake_all = true）时，所有矢量标注统一走烘焙纹理以严格按圆角裁切。
    assert_eq!(
        pixel_bake_plan_ex(&vector_ops, None, true),
        Some((1, false))
    );
    let draft = rect(2.0, 2.0, 20.0, 20.0);
    assert_eq!(
        pixel_bake_plan_ex(&vector_ops, Some(&draft), true),
        Some((1, true))
    );
}

#[test]
fn preview_beautify_sliders_never_emit_disk_persist_commands_while_dragging() {
    let mut view = view_with(Vec::new());
    view.show_beautify();
    view.export.apply_beautify = true;
    let mut harness = Harness::builder()
        .with_size(Vec2::new(1000.0, 960.0))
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
        );
    harness.run_steps(2);

    let padding_rect = harness
        .get_by_role_and_label(
            egui::accesskit::Role::Slider,
            &i18n::t("preview.beautify.padding"),
        )
        .rect();
    // 模拟在预览美化内边距滑块上多步拖动。
    let start = egui::pos2(padding_rect.left() + 8.0, padding_rect.center().y);
    let mid = egui::pos2(padding_rect.center().x, padding_rect.center().y);
    let end = egui::pos2(padding_rect.right() - 8.0, padding_rect.center().y);
    harness.input_mut().events.push(egui::Event::PointerMoved(start));
    harness.input_mut().events.push(egui::Event::PointerButton {
        pos: start,
        button: egui::PointerButton::Primary,
        pressed: true,
        modifiers: Modifiers::NONE,
    });
    harness.step();
    harness.input_mut().events.push(egui::Event::PointerMoved(mid));
    harness.step();
    harness.input_mut().events.push(egui::Event::PointerMoved(end));
    harness.step();
    harness.input_mut().events.push(egui::Event::PointerButton {
        pos: end,
        button: egui::PointerButton::Primary,
        pressed: false,
        modifiers: Modifiers::NONE,
    });
    harness.step();

    // 整个拖动与松手过程更新了内存会话态，但写入磁盘命令次数为 0。
    assert!(
        harness.state().0.export.beautify.padding != 32,
        "dragging padding slider should update in-memory session state"
    );
    assert!(
        commands(&harness).is_empty(),
        "preview slider dragging must not emit disk-writing commands: {:?}",
        commands(&harness)
    );
}

#[test]
fn checkerboard_visible_grid_culls_to_viewport_on_zoomed_4k_transparent_canvas() {
    // 4K 画面放大 400% 后 backdrop 尺寸达 15360×8640，但当前视口仅 1000×700。
    let backdrop = Rect::from_min_size(egui::pos2(-4200.0, -2800.0), Vec2::new(15360.0, 8640.0));
    let viewport = Rect::from_min_size(egui::pos2(0.0, 0.0), Vec2::new(1000.0, 700.0));
    let (vis, r0, r1, c0, c1) =
        checkerboard_visible_grid(backdrop, viewport, 12.0).expect("visible checkerboard");
    assert_eq!(vis, viewport);
    let cells = (r1 - r0) * (c1 - c0);
    assert!(
        cells < 6_000,
        "clipped checkerboard must iterate only visible cells, got {cells} (rows {r0}..{r1}, cols {c0}..{c1})"
    );
    assert!(r0 > 200 && c0 > 300, "grid indices must preserve world origin offset");

    // 完全在视口外时不产生任何绘制。
    let offscreen = Rect::from_min_size(egui::pos2(2000.0, 2000.0), Vec2::new(500.0, 500.0));
    assert!(checkerboard_visible_grid(offscreen, viewport, 12.0).is_none());
}

#[test]
fn annotation_dirty_rect_covers_ruler_pill_and_thick_hidpi_strokes_without_ghosting() {
    // 3x HiDPI 画布验证垂直/靠边标尺（居中宽胶囊）、粗线宽弯曲双向箭头、粗荧光笔、序号、带底文字与气泡：
    // 每个图元增量绘制后都不得写脏区外像素，且清除草稿后必须 100% 还原底图无任何残影。
    let src = Frame {
        width: 480,
        height: 360,
        rgba: vec![240u8; 480 * 360 * 4],
        scale: 3.0,
    };
    let base = src.rgba.clone();
    let cases = vec![
        // 垂直像素标尺：线段宽仅 1px，居中胶囊远宽于线段
        Annotation::Ruler {
            x1: 240.0,
            y1: 40.0,
            x2: 240.0,
            y2: 300.0,
            color: "#0ea5e9".into(),
            scale_factor: 3.0,
        },
        // 贴近左边界的标尺：读数胶囊会被 clamp 到 x=2.0
        Annotation::Ruler {
            x1: 6.0,
            y1: 50.0,
            x2: 6.0,
            y2: 260.0,
            color: "#e11d48".into(),
            scale_factor: 3.0,
        },
        // 3x HiDPI 粗线宽弯曲双向箭头（线宽 15px，箭头长度 70px）
        Annotation::Arrow {
            from: crate::annotate::Point { x: 100.0, y: 120.0 },
            to: crate::annotate::Point { x: 360.0, y: 240.0 },
            color: "#e11d48".into(),
            stroke_width: Some(5.0),
            bidirectional: true,
            curve_offset: Some((20.0, -70.0)),
        },
        // 3x HiDPI 粗荧光笔（线宽 15 * 2.4 = 36px）
        Annotation::Highlighter {
            points: vec![
                crate::annotate::Point { x: 80.0, y: 180.0 },
                crate::annotate::Point { x: 380.0, y: 180.0 },
            ],
            color: "#facc15".into(),
            stroke_width: Some(5.0),
        },
        // 3x HiDPI 序号步骤徽章
        Annotation::Number {
            x: 200.0,
            y: 160.0,
            value: 12,
            size: 48.0,
            color: "#2563eb".into(),
        },
        // 带背景文字
        Annotation::Text {
            x: 90.0,
            y: 110.0,
            text: "HiDPI Label 123".into(),
            size: 32.0,
            color: "#111827".into(),
            background: true,
        },
        // 带自定义尾尖气泡
        Annotation::Bubble {
            x: 120.0,
            y: 80.0,
            width: 180.0,
            height: 70.0,
            text: "Callout".into(),
            size: 18.0,
            color: "#e11d48".into(),
            tail: Some((70.0, 220.0)),
        },
    ];

    for op in &cases {
        let mut working = base.clone();
        let (upload_dirty, curr_dirty) = apply_draft_incremental(
            &mut working,
            &base,
            src.width,
            src.height,
            src.scale,
            None,
            Some(op),
        );
        let dirty = curr_dirty.expect("annotation must produce dirty rect");
        assert_eq!(upload_dirty, Some(dirty));
        // 验证不存在脏区之外被改写的像素（否则 set_partial 会截断且下次恢复残留鬼影）
        for py in 0..src.height {
            for px in 0..src.width {
                let in_dirty = px >= dirty.x
                    && px < dirty.x + dirty.width
                    && py >= dirty.y
                    && py < dirty.y + dirty.height;
                if !in_dirty {
                    let i = ((py * src.width + px) * 4) as usize;
                    assert_eq!(
                        &working[i..i + 4],
                        &base[i..i + 4],
                        "pixel ({px}, {py}) outside dirty {dirty:?} was modified by {op:?}"
                    );
                }
            }
        }
        // 清除草稿后必须 100% 恢复原底图，零残影
        let (restore_dirty, next_dirty) = apply_draft_incremental(
            &mut working,
            &base,
            src.width,
            src.height,
            src.scale,
            curr_dirty,
            None,
        );
        assert_eq!(restore_dirty, Some(dirty));
        assert!(next_dirty.is_none());
        assert_eq!(
            working, base,
            "clearing draft must leave zero ghost pixels for {op:?}"
        );
    }
}

#[test]
fn resizing_and_moving_existing_pixel_annotation_reuses_pre_draft_cache_and_partial_dirty_rect() {
    // 1. 底层增量逻辑：在 4K 缓冲上移动位于底层索引 0 的马赛克，其上方有一个近邻重叠模糊与一个远端不相交马赛克。
    let src = frame(320, 200);
    let blur_top = Annotation::Blur {
        x: 70.0,
        y: 40.0,
        width: 60.0,
        height: 50.0,
        sigma: 4.0,
    };
    let far_mosaic = Annotation::Mosaic {
        x: 240.0,
        y: 130.0,
        width: 50.0,
        height: 40.0,
        block: 8,
    };
    let tail_after = vec![blur_top.clone(), far_mosaic.clone()];
    let base = src.rgba.clone();

    let pos0 = Annotation::Mosaic {
        x: 20.0,
        y: 20.0,
        width: 70.0,
        height: 50.0,
        block: 8,
    };
    let mut working = render_committed_bake_rgba(
        &src,
        &[pos0.clone(), blur_top.clone(), far_mosaic.clone()],
    );
    let mut prev_dirty = annotation_dirty_rect(&pos0, src.width, src.height, src.scale);

    // 逐步移动/缩放索引 0 的马赛克（先重叠 blur_top，再移离 blur_top 但仍与 far_mosaic 不相交）。
    let moved_positions = [
        Annotation::Mosaic {
            x: 35.0,
            y: 25.0,
            width: 85.0,
            height: 60.0,
            block: 8,
        },
        Annotation::Mosaic {
            x: 10.0,
            y: 110.0,
            width: 55.0,
            height: 45.0,
            block: 8,
        },
        Annotation::Mosaic {
            x: 18.0,
            y: 116.0,
            width: 58.0,
            height: 48.0,
            block: 8,
        },
    ];
    for (step, moved) in moved_positions.iter().enumerate() {
        let (upload_dirty, next_dirty) = apply_tail_incremental(
            &mut working,
            &base,
            src.width,
            src.height,
            src.scale,
            prev_dirty,
            Some(moved),
            false,
            &tail_after,
        );
        prev_dirty = next_dirty;
        let expected = render_committed_bake_rgba(
            &src,
            &[moved.clone(), blur_top.clone(), far_mosaic.clone()],
        );
        assert_eq!(working, expected, "step {step} diverged from full bake");
        // 最后一步完全远离 blur_top 与 far_mosaic，上传脏区不得波及远端马赛克区域。
        if step == 2 {
            let dirty = upload_dirty.expect("step 2 dirty rect");
            assert!(
                dirty.x + dirty.width < 120,
                "disjoint move must not expand dirty rect to far ops, got {dirty:?}"
            );
        }
    }

    // 2. PreviewView 端到端验证：选中已有马赛克并拖拽右下角手柄连续缩放时，
    //    `pre_draft_rgba` 指针在后续帧保持复用（零重建），且 `working_rgba` 逐像素等价全量烘焙。
    let mosaic_initial = Annotation::Mosaic {
        x: 30.0,
        y: 30.0,
        width: 80.0,
        height: 60.0,
        block: 8,
    };
    let mut view = view_with(vec![rect(10.0, 10.0, 40.0, 20.0), mosaic_initial]);
    let ctx = egui::Context::default();
    let init_ops = view.editor.annotations();
    let _ = view.update_pixel_preview(&ctx, &init_ops, None, None, false);

    // 选中索引 1（马赛克）并按住右下角手柄 (110, 90) 拖拽缩放。
    assert!(view.editor.select_at(60.0, 60.0));
    assert_eq!(view.editor.selected_index(), Some(1));
    view.editor.pointer_down(110.0, 90.0);
    assert_eq!(view.editor.active_edit_index(), Some(1));

    // 第 1 次拖动：切分出 ops[..1] 作为 pre_draft_rgba 底图缓存。
    view.editor.pointer_move(130.0, 105.0);
    let ops1 = view.editor.annotations();
    let _ = view.update_pixel_preview(&ctx, &ops1, None, view.editor.active_edit_index(), false);
    let cached_ptr = Arc::as_ptr(view.pre_draft_rgba.as_ref().expect("cached base"));
    let expected1 = render_committed_bake_rgba(view.source_frame.as_ref().unwrap(), &ops1);
    assert_eq!(view.working_rgba, expected1);

    // 后续连续缩放拖动帧必须命中同一份 pre_draft_rgba（零整图重烘），且输出逐字节一致。
    for (tx, ty) in [(145.0, 115.0), (160.0, 120.0), (120.0, 95.0)] {
        view.editor.pointer_move(tx, ty);
        let ops_now = view.editor.annotations();
        let _ = view.update_pixel_preview(
            &ctx,
            &ops_now,
            None,
            view.editor.active_edit_index(),
            false,
        );
        let ptr_now = Arc::as_ptr(view.pre_draft_rgba.as_ref().expect("cached base"));
        assert_eq!(
            ptr_now, cached_ptr,
            "resizing existing pixel annotation must reuse pre_draft_rgba without rebuilding"
        );
        let expected = render_committed_bake_rgba(view.source_frame.as_ref().unwrap(), &ops_now);
        assert_eq!(view.working_rgba, expected);
    }

    // 抬起鼠标完成缩放后，active_edit_index 为 None 且 baked_key 精确命中，无需重新烘焙。
    assert!(view.editor.pointer_up());
    assert_eq!(view.editor.active_edit_index(), None);
}

#[test]
fn beautify_panning_and_focus_clamp_to_beautify_output_size() {
    let mut view = view_with(Vec::new());
    view.export.apply_beautify = true;
    view.export.beautify.padding = 96;
    view.export.beautify.aspect_ratio = crate::beautify::BeautifyAspectRatio::Ratio16x9;
    view.zoom = ZoomMode::Manual(2.0);

    let mut harness = harness(view);
    harness.run_steps(2);

    let canvas = harness.state().0.canvas_rect;
    let viewport = harness.state().0.image_viewport(canvas);
    let scale = harness.state().0.scale_for(canvas);
    let raw_max_x = ((harness.state().0.image_size().x * scale - viewport.width()) / 2.0).max(0.0);
    let (beautify_display, _) = harness.state().0.display_geometry_for_scale(scale);
    let beautify_max_x = ((beautify_display.x - viewport.width()) / 2.0).max(0.0);
    assert!(
        beautify_max_x > raw_max_x + 40.0,
        "test setup must have larger beautify output ({beautify_max_x}) than raw image ({raw_max_x})"
    );

    // 模拟中键向左大幅拖移画布，验证平移量可突破原图尺寸限制到达美化画布边缘。
    let start = canvas.center();
    let end = start + Vec2::new(beautify_max_x + 80.0, 0.0);
    harness
        .input_mut()
        .events
        .push(egui::Event::PointerMoved(start));
    harness.input_mut().events.push(egui::Event::PointerButton {
        pos: start,
        button: egui::PointerButton::Middle,
        pressed: true,
        modifiers: Modifiers::NONE,
    });
    harness.step();
    harness
        .input_mut()
        .events
        .push(egui::Event::PointerMoved(end));
    harness.step();
    harness.input_mut().events.push(egui::Event::PointerButton {
        pos: end,
        button: egui::PointerButton::Middle,
        pressed: false,
        modifiers: Modifiers::NONE,
    });
    harness.step();

    let panned_x = harness.state().0.pan.x;
    assert!(
        panned_x > raw_max_x + 20.0,
        "middle-drag panning must clamp to beautify output ({beautify_max_x}), not raw image ({raw_max_x}), got {panned_x}"
    );
    assert!(
        (panned_x - beautify_max_x).abs() < 2.0,
        "expected pan.x near {beautify_max_x}, got {panned_x}"
    );

    // focus_frame_point 同样按美化输出尺寸与 origin 偏移计算并夹紧，不会把边缘点误夹紧回原图范围。
    harness
        .state_mut()
        .0
        .focus_frame_point(crate::annotate::Point { x: 0.0, y: 0.0 });
    let target = harness
        .state()
        .0
        .pan_target
        .expect("focus_frame_point sets pan_target");
    assert!(
        target.x.abs() <= beautify_max_x + 0.5,
        "focus_frame_point target {target:?} must respect beautify bounds ({beautify_max_x})"
    );
}

#[test]
fn preview_image_and_file_controls_fit_on_one_row() {
    let mut settings = StoredSettings::default();
    settings.region_tools.ocr = true;
    settings.region_tools.qr = true;
    let mut harness = harness(PreviewView::with_frame(&settings, frame(200, 120), vec![]));
    for width in [640.0, 720.0, 788.0, 878.0, 960.0, 1048.0] {
        harness.set_size(Vec2::new(width, 520.0));
        harness.run();
        assert!(
            harness.query_by_label("Cropmark").is_none(),
            "预览顶栏不应再占用品牌文字占位"
        );
        let mut right = 0.0;
        for key in [
            "preview.action.crop",
            "preview.action.rotate_left",
            "preview.action.rotate_right",
            "preview.beautify.toggle",
            "preview.action.ocr",
            "preview.action.qr",
            "preview.action.pin",
            "preview.action.save",
            "preview.action.more",
            "preview.action.copy",
            "preview.close",
        ] {
            let rect = harness.get_by_label(&i18n::t(key)).rect();
            assert!(
                rect.left() >= right && rect.right() <= width,
                "{width}: {key} at {rect:?}, previous right edge {right}"
            );
            right = rect.right();
        }
    }

    harness.state_mut().0.mode = CaptureMode::LongCapture;
    harness.state_mut().0.long_capture = true;
    harness.set_size(Vec2::new(640.0, 480.0));
    harness.run();
    let qr = harness.get_by_label(&i18n::t("preview.action.qr")).rect();
    let again = harness
        .get_by_label(&i18n::t("preview.action.again"))
        .rect();
    let pin = harness.get_by_label(&i18n::t("preview.action.pin")).rect();
    assert!(qr.right() <= again.left() && again.right() <= pin.left());
}

#[test]
fn preview_more_menu_exposes_quick_save_copy_file_drag_out_and_escapes_cleanly() {
    let mut harness = harness(view_with(Vec::new()));
    harness.run();

    // 顶栏不再直接铺开快存/复制为文件/拖出文件/质量按钮，全部收纳至 preview.action.more 菜单。
    for key in [
        "preview.action.quick_save",
        "preview.action.copy_file",
        "preview.action.drag_out",
    ] {
        assert!(
            harness.query_by_label(&i18n::t(key)).is_none(),
            "{key} 不应常驻预览顶栏"
        );
    }

    // 打开菜单并测试快存、复制为文件、拖出文件。
    for (key, expected) in [
        ("preview.action.quick_save", PreviewCommand::QuickSave),
        ("preview.action.copy_file", PreviewCommand::CopyFile),
        ("preview.action.drag_out", PreviewCommand::DragOut),
    ] {
        harness
            .get_by_label(&i18n::t("preview.action.more"))
            .click();
        harness.run_steps(2);
        harness.get_by_label(&i18n::t(key)).click();
        harness.run_steps(2);
        assert!(
            commands(&harness).contains(&expected),
            "通过 preview.action.more 应能触发 {expected:?}"
        );
    }

    // 菜单展开期间按裸键（如 O）不误触发识别，按 Esc 先关闭菜单不关闭预览窗。
    harness
        .get_by_label(&i18n::t("preview.action.more"))
        .click();
    harness.run_steps(2);
    harness.key_press(egui::Key::O);
    harness.run_steps(2);
    assert_eq!(harness.state().0.inspector, None);

    harness.key_press(egui::Key::Escape);
    harness.run_steps(2);
    assert_ne!(harness.state().1.last(), Some(&PreviewOutcome::Close));
    assert!(harness
        .query_by_label(&i18n::t("preview.action.quick_save"))
        .is_none());

    // 快捷键 Ctrl/Cmd+Shift+S / Ctrl/Cmd+S / Ctrl/Cmd+C 保持有效。
    harness.key_press_modifiers(Modifiers::COMMAND | Modifiers::SHIFT, egui::Key::S);
    harness.run();
    assert!(commands(&harness)
        .iter()
        .filter(|c| matches!(c, PreviewCommand::QuickSave))
        .count()
        >= 2);
}

#[test]
fn canvas_hides_permanent_dims_badge_and_shows_transient_notice_only() {
    let mut harness = harness(view_with(Vec::new()));
    harness.run_steps(2);

    let dims = i18n::tp(
        "preview.zoom.dimensions",
        &[("width", "200"), ("height", "120")],
    );
    assert!(
        harness.query_by_label(&dims).is_none(),
        "画布左上角不应常驻带框尺寸角标"
    );

    harness
        .state_mut()
        .0
        .set_note_key("preview.note.rotated_right");
    harness.state_mut().0.note.as_mut().unwrap().until = None;
    harness.run_steps(2);
    assert!(harness
        .query_by_label(&i18n::t("preview.note.rotated_right"))
        .is_some());
}

#[test]
fn beautify_advanced_section_collapses_by_default_and_expands_on_demand() {
    let mut view = view_with(Vec::new());
    view.show_beautify();
    let mut harness = Harness::builder()
        .with_size(Vec2::new(1000.0, 900.0))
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
        );
    harness.run_steps(2);
    harness.check_accessibility();

    // 首屏直显核心项，高级项默认收起。
    assert!(harness
        .query_by_label(&i18n::t("preview.beautify.advanced"))
        .is_some());
    assert!(harness
        .query_by_role_and_label(
            egui::accesskit::Role::Slider,
            &i18n::t("preview.beautify.padding"),
        )
        .is_some());
    assert!(harness
        .query_by_role_and_label(
            egui::accesskit::Role::Slider,
            &i18n::t("preview.beautify.inset"),
        )
        .is_none());
    assert!(harness
        .query_by_label(&i18n::t("preview.beautify.watermark"))
        .is_none());

    // 展开高级外观后，内框/描边/样机/阴影/水印全部可见且无障碍通过。
    harness
        .get_by_label(&i18n::t("preview.beautify.advanced"))
        .click();
    harness.run_steps(2);
    harness.check_accessibility();
    assert!(harness.state().0.beautify_advanced_open);
    assert!(harness
        .query_by_role_and_label(
            egui::accesskit::Role::Slider,
            &i18n::t("preview.beautify.inset"),
        )
        .is_some());
    assert!(harness
        .query_by_role_and_label(
            egui::accesskit::Role::Slider,
            &i18n::t("preview.beautify.border"),
        )
        .is_some());
    assert!(harness
        .query_by_label(&i18n::t("preview.beautify.frame.mac"))
        .is_some());
    assert!(harness
        .query_by_role_and_label(
            egui::accesskit::Role::CheckBox,
            &i18n::t("preview.beautify.shadow"),
        )
        .is_some());
    assert!(harness
        .query_by_role_and_label(
            egui::accesskit::Role::CheckBox,
            &i18n::t("preview.beautify.watermark"),
        )
        .is_some());
}

#[test]
fn ocr_panel_unifies_text_area_and_removes_redundant_hints_and_lists() {
    let mut view = view_with(Vec::new());
    view.show_ocr();
    view.ocr.set_document(crate::ocr::OcrDocument {
        spans: vec![
            crate::ocr::hit::TextSpan {
                text: "第一行 alpha".into(),
                x: 10.0,
                y: 10.0,
                width: 90.0,
                height: 18.0,
            },
            crate::ocr::hit::TextSpan {
                text: "第二行 beta".into(),
                x: 10.0,
                y: 40.0,
                width: 90.0,
                height: 18.0,
            },
        ],
        full_text: "第一行 alpha\n第二行 beta".into(),
    });
    let mut harness = harness(view);
    harness.run_steps(2);
    harness.check_accessibility();

    // 不再渲染冗长副标题与常驻操作提示，也不再重复渲染逐行 selectable_label 列表。
    assert!(harness
        .query_by_label(&i18n::t("preview.ocr_panel.subtitle"))
        .is_none());
    assert!(harness
        .query_by_label(&i18n::t("preview.ocr_panel.selection_hint"))
        .is_none());
    assert!(harness.query_by_label("第一行 alpha").is_none());
    assert!(harness.query_by_label("第二行 beta").is_none());

    // 单一只读全文区包含完整内容，搜索时也不再额外叠出重复命中卡片。
    let search = harness.get_by_role(egui::accesskit::Role::TextInput);
    search.focus();
    search.type_text("beta");
    harness.run_steps(2);
    assert!(harness.query_by_label("第二行 beta").is_none());
    let full_text = harness.get_by_role(egui::accesskit::Role::MultilineTextInput);
    assert_eq!(full_text.value().as_deref(), Some("第一行 alpha\n第二行 beta"));

    // 清空搜索后，在只读全文区点击第一行应联动选中该行文本块。
    harness.state_mut().0.ocr.set_query(String::new());
    harness.run_steps(2);
    let text_rect = harness
        .get_by_role(egui::accesskit::Role::MultilineTextInput)
        .rect();
    let click_first_line = egui::pos2(text_rect.left() + 18.0, text_rect.top() + 8.0);
    harness
        .input_mut()
        .events
        .push(egui::Event::PointerMoved(click_first_line));
    harness.input_mut().events.push(egui::Event::PointerButton {
        pos: click_first_line,
        button: egui::PointerButton::Primary,
        pressed: true,
        modifiers: Modifiers::NONE,
    });
    harness.step();
    harness.input_mut().events.push(egui::Event::PointerButton {
        pos: click_first_line,
        button: egui::PointerButton::Primary,
        pressed: false,
        modifiers: Modifiers::NONE,
    });
    harness.run_steps(2);
    assert_eq!(
        harness.state().0.ocr.selected_spans,
        vec![0],
        "单击统一只读全文区第一行应定位并选中对应文本块"
    );
}

#[test]
fn select_tool_without_selection_skips_style_capsule_and_keeps_viewport_height() {
    let mut view = view_with(vec![
        rect(10.0, 10.0, 50.0, 40.0),
        rect(80.0, 10.0, 50.0, 40.0),
    ]);
    view.editor.select_tool(ToolId::Select);
    assert!(view.editor.selected_annotation().is_none());

    let mut harness = harness(view);
    harness.run_steps(3);
    harness.check_accessibility();

    let canvas_rect = harness.state().0.canvas_rect;
    let island_height = canvas_rect.bottom() - harness.state().0.tool_island_rect.top();
    let controls_without_selection = harness.state().0.controls_height;
    assert!(
        harness
            .ctx
            .memory(|m| m.area_rect(egui::Id::unique("preview-style-capsule")))
            .is_none(),
        "未选中标注且处于选择工具时，不应渲染空的悬浮样式胶囊"
    );
    assert!(
        (controls_without_selection - island_height).abs() < 0.5,
        "未渲染样式胶囊时 controls_height ({controls_without_selection}) 应与底部工具岛高度 ({island_height}) 一致"
    );
    let viewport_without_selection = harness.state().0.image_viewport(canvas_rect);

    // 选中标注后，选择工具下应立即渲染样式胶囊并展示层级与样式控件。
    assert!(harness.state_mut().0.editor.select_at(15.0, 15.0));
    harness.run_steps(3);
    harness.check_accessibility();
    assert!(
        harness
            .ctx
            .memory(|m| m.area_rect(egui::Id::unique("preview-style-capsule")))
            .is_some(),
        "选中标注时应渲染悬浮样式胶囊"
    );
    assert!(
        harness
            .query_by_label(&i18n::t("preview.style.bring_to_front"))
            .is_some(),
        "选中标注且存在多层图元时应展示 Z 序控制"
    );
    let controls_with_selection = harness.state().0.controls_height;
    assert!(
        controls_with_selection > island_height + 20.0,
        "渲染样式胶囊时 controls_height ({controls_with_selection}) 应高于工具岛 ({island_height})"
    );
    let viewport_with_selection = harness.state().0.image_viewport(canvas_rect);
    assert!(
        viewport_without_selection.height() > viewport_with_selection.height() + 20.0,
        "无样式胶囊时图像可视高度 ({}) 应大于有样式胶囊时 ({})",
        viewport_without_selection.height(),
        viewport_with_selection.height()
    );

    // 取消选中后，样式胶囊收起，controls_height 与图像可视高度恢复至工具岛高度。
    harness.state_mut().0.editor.clear_selection();
    harness.run_steps(3);
    assert!(
        harness
            .query_by_label(&i18n::t("preview.style.bring_to_front"))
            .is_none()
    );
    assert!(
        (harness.state().0.controls_height - island_height).abs() < 0.5,
        "取消选中后 controls_height ({}) 应收敛回工具岛高度 ({island_height})",
        harness.state().0.controls_height
    );
}

#[test]
fn beautify_advanced_section_auto_expands_for_customized_saved_defaults() {
    // 非高级参数自定义（预设/留白/圆角/比例）仍保持默认折叠。
    let mut basic_only = StoredSettings::default();
    basic_only.export.beautify.preset = "slate".into();
    basic_only.export.beautify.padding = 48;
    basic_only.export.beautify.radius = 24;
    basic_only.export.beautify.aspect_ratio = crate::beautify::BeautifyAspectRatio::Ratio16x9;
    let basic_view = PreviewView::with_frame(&basic_only, frame(200, 120), Vec::new());
    assert!(
        !basic_view.beautify_advanced_open,
        "仅自定义基础美化参数时高级区应保持默认折叠"
    );

    // 各类高级参数自定义均应在 new() 与 load() 后自动展开高级外观区。
    type BeautifyMutator = fn(&mut crate::beautify::BeautifyOptions);
    let cases: [(&str, BeautifyMutator); 7] = [
        ("inset", |b| b.inset = 12),
        ("border_width", |b| b.border_width = 2.0),
        ("frame_style", |b| {
            b.frame_style = crate::beautify::BeautifyFrameStyle::MacTitlebar;
        }),
        ("shadow_off", |b| b.shadow = false),
        ("shadow_strength", |b| b.shadow_strength = 0.65),
        ("shadow_blur", |b| b.shadow_blur = 1.5),
        ("watermark", |b| b.watermark.enabled = true),
    ];
    for (name, mutate) in cases {
        let mut settings = StoredSettings::default();
        mutate(&mut settings.export.beautify);
        let mut view = PreviewView::new(&settings);
        assert!(
            view.beautify_advanced_open,
            "{name}: new() 应自动展开已自定义的高级外观区"
        );
        view.beautify_advanced_open = false;
        view.load(PreviewInput {
            frame: frame(200, 120),
            annotations: Vec::new(),
            writeback: None,
            mode: CaptureMode::Region,
            long_capture: false,
            copy_state: 0,
            generation: 1,
        });
        assert!(
            view.beautify_advanced_open,
            "{name}: load() 应根据已保存默认值自动展开高级外观区"
        );
    }

    // 渲染校验：带已自定义高级默认值打开美化检视器时无需二次点击即可见到高级控件。
    let mut customized = StoredSettings::default();
    customized.export.beautify.watermark.enabled = true;
    let mut view = PreviewView::with_frame(&customized, frame(200, 120), Vec::new());
    view.show_beautify();
    let mut harness = Harness::builder()
        .with_size(Vec2::new(1000.0, 900.0))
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
        );
    harness.run_steps(2);
    harness.check_accessibility();
    assert!(harness
        .query_by_role_and_label(
            egui::accesskit::Role::CheckBox,
            &i18n::t("preview.beautify.watermark"),
        )
        .is_some());
}
