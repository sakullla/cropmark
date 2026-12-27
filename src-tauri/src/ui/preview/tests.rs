//! Preview 原生窗口核心 `egui_kittest` 烟测：像素上传、动作按钮与可访问性。

use egui::Vec2;
use egui_kittest::{kittest::Queryable, Harness};

use super::*;
use crate::capture::buffer::{accept_buffer, Frame, RawBuffer};
use crate::i18n;
use crate::settings::StoredSettings;

fn sample_frame(width: u32, height: u32) -> Frame {
    let mut rgba = Vec::with_capacity((width * height * 4) as usize);
    for y in 0..height {
        for x in 0..width {
            let value = ((x + y) % 2 == 0) as u8 * 120 + 60;
            rgba.extend_from_slice(&[value, value, value, 255]);
        }
    }
    accept_buffer(RawBuffer::ready(width, height, rgba)).unwrap()
}

fn test_fonts() -> egui::FontDefinitions {
    static FONTS: std::sync::OnceLock<egui::FontDefinitions> = std::sync::OnceLock::new();
    FONTS
        .get_or_init(|| crate::ui::fonts::font_definitions().0)
        .clone()
}

#[test]
fn preview_window_smoke_upload_actions_tools_and_accessibility() {
    let settings = StoredSettings::default();
    let mut view = PreviewView::with_frame(&settings, sample_frame(200, 120), Vec::new());
    view.upload_pending(&egui::Context::default());
    assert_eq!(view.texture.as_ref().unwrap().resolution(), [200, 120]);
    assert!(!view.upload_pending);

    let mut harness = Harness::builder()
        .with_size(Vec2::new(1000.0, 640.0))
        .with_step_dt(0.05)
        .with_context_setup(|ctx| ctx.set_fonts(test_fonts()))
        .build_ui_state(
            |ui, state: &mut (PreviewView, Vec<PreviewCommand>)| {
                if let PreviewOutcome::Commands(cmds) = preview_ui(ui, &mut state.0) {
                    state.1.extend(cmds);
                }
            },
            (view, Vec::new()),
        );
    harness.run();
    harness.check_accessibility();

    for key in [
        "preview.action.copy",
        "preview.action.save",
        "preview.action.pin",
        "preview.action.crop",
        "preview.tool.arrow",
        "preview.tool.rect",
    ] {
        assert!(harness.query_by_label(&i18n::t(key)).is_some(), "missing {key}");
    }

    harness.get_by_label(&i18n::t("preview.action.copy")).click();
    harness.run();
    assert!(harness.state().1.contains(&PreviewCommand::Copy));

    harness.get_by_label(&i18n::t("preview.action.save")).click();
    harness.run();
    assert!(harness.state().1.contains(&PreviewCommand::Save));

    harness.get_by_label(&i18n::t("preview.action.rotate_right")).click();
    harness.run();
    assert!(harness.state().1.contains(&PreviewCommand::RotateRight));

    harness.get_by_label(&i18n::t("preview.action.flip_h")).click();
    harness.run();
    assert!(harness.state().1.contains(&PreviewCommand::FlipHorizontal));

    harness.get_by_label(&i18n::t("preview.action.flip_v")).click();
    harness.run();
    assert!(harness.state().1.contains(&PreviewCommand::FlipVertical));

    harness.get_by_label(&i18n::t("preview.action.always_on_top")).click();
    harness.run();
    assert!(harness.state().1.contains(&PreviewCommand::SetAlwaysOnTop(false)));
    assert!(!harness.state().0.always_on_top);

    harness.get_by_label(&i18n::t("preview.action.import_overlay")).click();
    harness.run();
    assert!(harness.state().1.contains(&PreviewCommand::ImportOverlay));
}

#[test]
fn preview_min_size_640x480_layout_and_beautify_controls_accessible() {
    let mut settings = StoredSettings::default();
    settings.export.apply_beautify = true;
    settings.export.beautify.watermark.enabled = true;
    settings.export.beautify.watermark.text = "Cropmark".into();
    let mut view = PreviewView::with_frame(&settings, sample_frame(400, 240), Vec::new());
    view.show_beautify();
    view.beautify_advanced_open = true;

    let mut harness = Harness::builder()
        .with_size(Vec2::new(640.0, 480.0))
        .with_step_dt(0.05)
        .with_context_setup(|ctx| ctx.set_fonts(test_fonts()))
        .build_ui_state(
            |ui, state: &mut PreviewView| {
                let _ = preview_ui(ui, state);
            },
            view,
        );
    harness.run();
    harness.check_accessibility();

    for key in [
        "preview.action.copy",
        "preview.action.flip_h",
        "preview.action.flip_v",
        "preview.action.always_on_top",
        "preview.beautify.border_color",
        "preview.beautify.watermark_color",
    ] {
        assert!(harness.query_by_label(&i18n::t(key)).is_some(), "missing {key}");
    }
}

#[test]
fn preview_wheel_pan_default_cmd_zoom_and_setting_switch() {
    let settings = StoredSettings::default();
    let mut view = PreviewView::with_frame(&settings, sample_frame(400, 3000), Vec::new());
    view.long_capture = true;

    let mut harness = Harness::builder()
        .with_size(Vec2::new(900.0, 600.0))
        .with_step_dt(0.05)
        .with_context_setup(|ctx| ctx.set_fonts(test_fonts()))
        .build_ui_state(
            |ui, state: &mut PreviewView| {
                let _ = preview_ui(ui, state);
            },
            view,
        );
    harness.run();

    let rect = harness.state().canvas_rect;
    let initial_scale = harness.state().scale_for(rect);
    let initial_pan_y = harness.state().pan.y;
    // Tall long screenshot fits width (not shrunk to tiny ~0.16) and starts aligned at top
    assert!(initial_scale > 0.7, "expected fit-width scale, got {initial_scale}");
    assert!(initial_pan_y > 100.0, "expected top-aligned pan, got {initial_pan_y}");

    // Default PreviewWheelMode::Pan: plain scroll wheel pans vertically without zooming
    let center = rect.center();
    harness.input_mut().events.push(egui::Event::PointerMoved(center));
    harness.input_mut().events.push(egui::Event::MouseWheel {
        unit: egui::MouseWheelUnit::Point,
        delta: Vec2::new(0.0, -120.0),
        phase: egui::TouchPhase::Move,
        source: egui::MouseWheelSource::Unknown,
        modifiers: Modifiers::NONE,
    });
    harness.run_steps(4);
    assert!(
        (harness.state().scale_for(rect) - initial_scale).abs() < 1e-3,
        "plain scroll in Pan mode must not zoom"
    );
    assert!(
        harness.state().pan.y < initial_pan_y - 10.0,
        "plain scroll in Pan mode must pan down: before={initial_pan_y} after={}",
        harness.state().pan.y
    );

    // Hold Command + scroll wheel: zooms
    harness.input_mut().events.push(egui::Event::MouseWheel {
        unit: egui::MouseWheelUnit::Point,
        delta: Vec2::new(0.0, 120.0),
        phase: egui::TouchPhase::Move,
        source: egui::MouseWheelSource::Unknown,
        modifiers: Modifiers::COMMAND,
    });
    harness.run_steps(4);
    let after_cmd_zoom = harness.state().scale_for(rect);
    assert!(
        after_cmd_zoom > initial_scale + 0.01,
        "Cmd+scroll must zoom in: before={initial_scale} after={after_cmd_zoom}"
    );

    // Switch preference to PreviewWheelMode::Zoom: plain scroll wheel zooms
    let mut zoom_settings = settings.clone();
    zoom_settings.preview.wheel_mode = PreviewWheelMode::Zoom;
    harness.state_mut().sync(&zoom_settings);
    let before_plain_zoom = harness.state().scale_for(rect);
    harness.input_mut().events.push(egui::Event::MouseWheel {
        unit: egui::MouseWheelUnit::Point,
        delta: Vec2::new(0.0, 120.0),
        phase: egui::TouchPhase::Move,
        source: egui::MouseWheelSource::Unknown,
        modifiers: Modifiers::NONE,
    });
    harness.run_steps(4);
    assert!(
        harness.state().scale_for(rect) > before_plain_zoom + 0.01,
        "plain scroll in Zoom mode must zoom"
    );
}

#[test]
fn unified_undo_redo_across_annotations_overlay_crop_rotate_flip_and_qr_ocr_remap() {
    let settings = StoredSettings::default();
    let base_frame = sample_frame(200, 120);
    let mut view = PreviewView::with_frame(&settings, base_frame.clone(), Vec::new());

    // 1. Draw 3 annotations
    view.editor.select_tool(ToolId::Rect);
    for i in 0..3 {
        let offset = (i * 55) as f64;
        view.editor.pointer_down(10.0 + offset, 10.0);
        view.editor.pointer_move(30.0 + offset, 30.0);
        assert!(view.editor.pointer_up());
        view.sync_editor_history();
    }
    assert_eq!(view.editor.len(), 3);

    // Seed OCR & 2 QR codes (one inside crop [20..120, 10..90], one outside crop)
    view.ocr.set_document(crate::ocr::OcrDocument {
        full_text: "Hello".into(),
        spans: vec![crate::ocr::hit::TextSpan {
            text: "Hello".into(),
            x: 30.0,
            y: 20.0,
            width: 40.0,
            height: 16.0,
        }],
    });
    view.qr.set_payload(crate::qr::QrPayload {
        contents: vec!["https://in.example".into(), "https://out.example".into()],
        codes: vec![
            crate::qr::QrCode {
                text: "https://in.example".into(),
                x: 40,
                y: 20,
                width: 30,
                height: 30,
            },
            crate::qr::QrCode {
                text: "https://out.example".into(),
                x: 160,
                y: 80,
                width: 25,
                height: 25,
            },
        ],
    });

    // 2. Add overlay image
    let overlay_frame = accept_buffer(RawBuffer::ready(
        10,
        10,
        [255, 0, 0, 255].repeat(100),
    ))
    .unwrap();
    assert!(view.add_overlay(overlay_frame));
    assert_eq!(view.overlays().len(), 1);

    // Verify overlay composites onto base frame
    let composited = composite_overlays(&base_frame, &view.overlays());
    let ov = &view.overlays()[0];
    let cx = (ov.x + ov.width * 0.5).round() as u32;
    let cy = (ov.y + ov.height * 0.5).round() as u32;
    let idx = ((cy * composited.width + cx) * 4) as usize;
    assert_eq!(&composited.rgba[idx..idx + 4], &[255, 0, 0, 255]);

    // 3. Crop to (20, 10, 100, 80)
    let crop_tf = FrameTransform::Crop { dx: -20.0, dy: -10.0 };
    let cropped_frame = crate::capture::buffer::crop_rgba(&base_frame, 20, 10, 100, 80).unwrap();
    let cropped_anns = crate::annotate::transformed_all(&view.editor.annotations(), crop_tf);
    view.apply_transform_with_frame(
        crate::capture::session::PreviewTransformOutcome {
            width: 100,
            height: 80,
            annotations: cropped_anns,
            ocr: None,
            can_undo: true,
            can_redo: false,
        },
        cropped_frame.clone(),
        TransformDirection::Apply(crop_tf),
        "preview.note.cropped",
    );
    assert_eq!(view.size, (100, 80));
    // QR outside crop was dropped, QR inside crop shifted from (40,20) to (20,10)
    assert_eq!(view.qr.codes.len(), 1);
    assert_eq!(view.qr.codes[0].text, "https://in.example");
    assert_eq!((view.qr.codes[0].x, view.qr.codes[0].y), (20, 10));
    // OCR span shifted from (30,20) to (10,10)
    assert!((view.ocr.document.as_ref().unwrap().spans[0].x - 10.0).abs() < 1e-6);

    // 4. Rotate CW 90° (100x80 -> 80x100)
    let rot_tf = FrameTransform::RotateCw { height: 80.0 };
    let rot_frame = crate::capture::buffer::rotate_frame_cw(&cropped_frame);
    let rot_anns = crate::annotate::transformed_all(&view.editor.annotations(), rot_tf);
    view.apply_transform_with_frame(
        crate::capture::session::PreviewTransformOutcome {
            width: 80,
            height: 100,
            annotations: rot_anns,
            ocr: None,
            can_undo: true,
            can_redo: false,
        },
        rot_frame,
        TransformDirection::Apply(rot_tf),
        "preview.note.rotated_right",
    );
    assert_eq!(view.size, (80, 100));
    assert_eq!(view.qr.codes.len(), 1, "QR code must follow rotation instead of clearing");
    // (20,10,30,30) rotated CW in h=80 -> x' = 80 - (10+30) = 40, y' = 20
    assert_eq!((view.qr.codes[0].x, view.qr.codes[0].y), (40, 20));

    // 5. Undo 6 times: Rotate -> Crop -> Overlay -> Ann3 -> Ann2 -> Ann1
    assert!(matches!(view.undo_unified(), UndoStepResult::AppliedFrame(_)));
    assert_eq!(view.size, (100, 80));
    assert_eq!((view.qr.codes[0].x, view.qr.codes[0].y), (20, 10));

    assert!(matches!(view.undo_unified(), UndoStepResult::AppliedFrame(_)));
    assert_eq!(view.size, (200, 120));
    assert_eq!(view.qr.codes.len(), 2, "undoing crop must restore cropped-out QR code");
    assert!((view.ocr.document.as_ref().unwrap().spans[0].x - 30.0).abs() < 1e-6);

    assert!(matches!(view.undo_unified(), UndoStepResult::Applied));
    assert!(view.overlays().is_empty());

    assert!(matches!(view.undo_unified(), UndoStepResult::Applied));
    assert_eq!(view.editor.len(), 2);
    assert!(matches!(view.undo_unified(), UndoStepResult::Applied));
    assert_eq!(view.editor.len(), 1);
    assert!(matches!(view.undo_unified(), UndoStepResult::Applied));
    assert_eq!(view.editor.len(), 0);
    assert!(!view.can_undo());

    // 6. Redo all 6 steps back to rotated state
    for _ in 0..6 {
        assert!(!matches!(view.redo_unified(), UndoStepResult::Nothing));
    }
    assert_eq!(view.size, (80, 100));
    assert_eq!(view.editor.len(), 3);
    assert_eq!(view.overlays().len(), 1);
    assert_eq!(view.qr.codes.len(), 1);
    assert_eq!((view.qr.codes[0].x, view.qr.codes[0].y), (40, 20));
}

#[test]
fn preview_beautify_hidpi_scale_matches_export_layout_and_ocr_inline_edit() {
    let mut settings = StoredSettings::default();
    settings.export.apply_beautify = true;
    settings.export.beautify.padding = 40;
    settings.export.beautify.radius = 16;

    let mut f1 = sample_frame(500, 300);
    f1.scale = 1.0;
    let mut f2 = sample_frame(1000, 600);
    f2.scale = 2.0;

    let v1 = PreviewView::with_frame(&settings, f1, Vec::new());
    let v2 = PreviewView::with_frame(&settings, f2, Vec::new());
    let (d1, o1) = v1.display_geometry_for_scale(1.0);
    let (d2, o2) = v2.display_geometry_for_scale(1.0);
    assert!(
        (d2.x - d1.x * 2.0).abs() <= 2.0 && (d2.y - d1.y * 2.0).abs() <= 2.0,
        "2x HiDPI beautify preview must scale proportionally: 1x={d1:?} 2x={d2:?}"
    );
    assert!(
        (o2.x - o1.x * 2.0).abs() <= 2.0 && (o2.y - o1.y * 2.0).abs() <= 2.0,
        "2x HiDPI beautify origin must scale proportionally: 1x={o1:?} 2x={o2:?}"
    );

    // OCR inline typo editing + Copy returns revised text
    let mut view = v1;
    view.ocr.set_document(crate::ocr::OcrDocument {
        full_text: "Helo Café".into(),
        spans: vec![crate::ocr::hit::TextSpan {
            text: "Helo Café".into(),
            x: 10.0,
            y: 10.0,
            width: 80.0,
            height: 20.0,
        }],
    });
    view.ocr.set_editing(true);
    view.ocr.set_edited_text("Hello Café".into());
    view.ocr.set_editing(false);
    assert_eq!(view.ocr.all_text().as_deref(), Some("Hello Café"));
    view.ocr.set_query("CAFÉ".into());
    assert_eq!(view.ocr.matches.len(), 1);
}

#[test]
fn overlay_limit_enforced_at_max_overlay_images() {
    let settings = StoredSettings::default();
    let mut view = PreviewView::with_frame(&settings, sample_frame(200, 200), Vec::new());
    let tiny = accept_buffer(RawBuffer::ready(4, 4, [10, 20, 30, 255].repeat(16))).unwrap();
    for _ in 0..MAX_OVERLAY_IMAGES {
        assert!(view.add_overlay(tiny.clone()));
    }
    assert!(!view.add_overlay(tiny));
    assert_eq!(view.overlays().len(), MAX_OVERLAY_IMAGES);
}
