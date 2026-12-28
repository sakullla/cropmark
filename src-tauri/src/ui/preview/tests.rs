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

#[test]
fn pixel_preview_bake_keeps_multi_spotlight_union_during_draft_and_edit() {
    let settings = StoredSettings::default();
    let white = accept_buffer(RawBuffer::ready(
        100,
        60,
        [255, 255, 255, 255].repeat(100 * 60),
    ))
    .unwrap();
    let mut view = PreviewView::with_frame(&settings, white, Vec::new());
    let ctx = egui::Context::default();

    let s1 = Annotation::Spotlight {
        x: 10.0,
        y: 10.0,
        width: 30.0,
        height: 30.0,
        dim: 0.5,
    };
    let s2 = Annotation::Spotlight {
        x: 60.0,
        y: 10.0,
        width: 30.0,
        height: 30.0,
        dim: 0.5,
    };
    let px = |rgba: &[u8], x: u32, y: u32| -> [u8; 4] {
        let i = ((y * 100 + x) * 4) as usize;
        [rgba[i], rgba[i + 1], rgba[i + 2], rgba[i + 3]]
    };

    // 1. 已有聚光灯 + 拖拽绘制第二个聚光灯草稿（开启美化圆角 force_bake_all=true）
    let bake = view.update_pixel_preview(&ctx, std::slice::from_ref(&s1), Some(&s2), None, true);
    assert!(bake.is_some());
    assert_eq!(px(&view.working_rgba, 25, 25), [255, 255, 255, 255]);
    assert_eq!(px(&view.working_rgba, 75, 25), [255, 255, 255, 255]);
    let bg = px(&view.working_rgba, 50, 50);
    assert!(
        (120..=135).contains(&bg[0]),
        "background must be dimmed once (~128), got {bg:?}"
    );

    // 2. 两个已提交聚光灯 + 正在移动/缩放第一个聚光灯（active_edit_index = Some(0)）
    let ops_two = vec![s1.clone(), s2.clone()];
    let bake_edit = view.update_pixel_preview(&ctx, &ops_two, None, Some(0), true);
    assert!(bake_edit.is_some());
    assert_eq!(px(&view.working_rgba, 25, 25), [255, 255, 255, 255]);
    assert_eq!(px(&view.working_rgba, 75, 25), [255, 255, 255, 255]);
    let bg_edit = px(&view.working_rgba, 50, 50);
    assert!(
        (120..=135).contains(&bg_edit[0]),
        "background must be dimmed once (~128) while editing spotlight, got {bg_edit:?}"
    );

    // 3. 两个聚光灯之间夹有其它图元且正在编辑中间图元（tail_after 含聚光灯）
    let mid_rect = Annotation::Rect {
        x: 2.0,
        y: 2.0,
        width: 5.0,
        height: 5.0,
        color: "#2563eb".into(),
        stroke_width: Some(1.0),
        filled: false,
        dashed: false,
        corner_radius: 0.0,
    };
    let ops_sandwich = vec![s1, mid_rect, s2];
    let bake_mid = view.update_pixel_preview(&ctx, &ops_sandwich, None, Some(1), true);
    assert!(bake_mid.is_some());
    assert_eq!(px(&view.working_rgba, 25, 25), [255, 255, 255, 255]);
    assert_eq!(px(&view.working_rgba, 75, 25), [255, 255, 255, 255]);
    let bg_mid = px(&view.working_rgba, 50, 50);
    assert!(
        (120..=135).contains(&bg_mid[0]),
        "background must be dimmed once (~128) when tail has spotlight, got {bg_mid:?}"
    );
}

#[test]
fn pixel_preview_bake_composites_overlays_before_annotations_matching_export() {
    let settings = StoredSettings::default();
    let base = accept_buffer(RawBuffer::ready(
        80,
        80,
        [0, 0, 0, 255].repeat(80 * 80),
    ))
    .unwrap();
    let mut view = PreviewView::with_frame(&settings, base.clone(), Vec::new());

    // 构造棋盘格红白叠图覆盖画布中心
    let mut ov_rgba = Vec::with_capacity(40 * 40 * 4);
    for y in 0..40u32 {
        for x in 0..40u32 {
            if (x + y) % 2 == 0 {
                ov_rgba.extend_from_slice(&[240, 20, 20, 255]);
            } else {
                ov_rgba.extend_from_slice(&[20, 220, 20, 255]);
            }
        }
    }
    let ov_frame = accept_buffer(RawBuffer::ready(40, 40, ov_rgba)).unwrap();
    assert!(view.add_overlay(ov_frame));
    let overlays = view.overlays();
    let ov = &overlays[0];

    let ctx = egui::Context::default();
    // 1. 美化圆角开启（force_bake_all=true）且无标注时，叠图仍进入烘焙底图以受圆角裁切
    let bake_only_ov = view.update_pixel_preview(&ctx, &[], None, None, true);
    assert!(bake_only_ov.is_some());
    let expected_only_ov = composite_overlays(&base, &overlays);
    assert_eq!(view.working_rgba, expected_only_ov.rgba);

    // 2. 在叠图上绘制马赛克标注，预览烘焙像素与导出链路（先叠图再标注）逐像素一致
    let mosaic = Annotation::Mosaic {
        x: ov.x,
        y: ov.y,
        width: ov.width,
        height: ov.height,
        block: 8,
    };
    let ops = vec![mosaic];
    let bake_mosaic = view.update_pixel_preview(&ctx, &ops, None, None, false);
    assert!(bake_mosaic.is_some());
    let expected_export =
        crate::export::annotated_frame(composite_overlays(&base, &overlays), &ops).unwrap();
    assert_eq!(view.working_rgba, expected_export.rgba);
}

#[test]
fn preview_export_1x_override_toggle_visibility_sync_and_prepare_export_frame() {
    let label = i18n::t("settings.export.export_1x_label");

    // 1. 1× 标准屏帧不展示 1× 逻辑导出开关
    let settings = StoredSettings::default();
    let mut f1 = sample_frame(200, 120);
    f1.scale = 1.0;
    let view_1x = PreviewView::with_frame(&settings, f1, Vec::new());
    let mut harness_1x = Harness::builder()
        .with_size(Vec2::new(1000.0, 640.0))
        .with_step_dt(0.05)
        .with_context_setup(|ctx| ctx.set_fonts(test_fonts()))
        .build_ui_state(
            |ui, state: &mut PreviewView| {
                let _ = preview_ui(ui, state);
            },
            view_1x,
        );
    harness_1x.run();
    assert!(
        harness_1x.query_by_label(&label).is_none(),
        "1x toggle must be hidden on scale <= 1.0 frames"
    );

    // 2. 2× 高分屏帧：默认同步自 settings.export.export_1x，可单次切换并作用于 prepare_export_frame
    let mut f2 = sample_frame(200, 120);
    f2.scale = 2.0;
    let view_2x = PreviewView::with_frame(&settings, f2.clone(), Vec::new());
    assert!(!view_2x.export_1x());

    let mut harness_2x = Harness::builder()
        .with_size(Vec2::new(1000.0, 640.0))
        .with_step_dt(0.05)
        .with_context_setup(|ctx| ctx.set_fonts(test_fonts()))
        .build_ui_state(
            |ui, state: &mut PreviewView| {
                let _ = preview_ui(ui, state);
            },
            view_2x,
        );
    harness_2x.run();
    harness_2x.check_accessibility();
    harness_2x.get_by_label(&label).click();
    harness_2x.run();
    assert!(harness_2x.state().export_1x());

    // 后台 sync(settings) 不覆盖当次预览的手动切换
    harness_2x.state_mut().sync(&settings);
    assert!(harness_2x.state().export_1x());

    // 接入 prepare_export_frame 输出 1× 逻辑尺寸 100×60；切回关闭输出原 200×120
    let out_1x =
        crate::export::prepare_export_frame(f2.clone(), &harness_2x.state().export, false)
            .expect("prepare 1x");
    assert_eq!((out_1x.width, out_1x.height), (100, 60));

    harness_2x.get_by_label(&label).click();
    harness_2x.run();
    assert!(!harness_2x.state().export_1x());
    let out_2x =
        crate::export::prepare_export_frame(f2.clone(), &harness_2x.state().export, false)
            .expect("prepare 2x");
    assert_eq!((out_2x.width, out_2x.height), (200, 120));

    // 新会话 load(...) 重新同步全局默认 settings.export.export_1x
    let mut global_on = StoredSettings::default();
    global_on.export.export_1x = true;
    harness_2x.state_mut().sync(&global_on);
    assert!(!harness_2x.state().export_1x(), "override persists within same session");
    harness_2x.state_mut().load(PreviewInput {
        frame: f2.clone(),
        annotations: Vec::new(),
        writeback: None,
        mode: CaptureMode::Region,
        long_capture: false,
        copy_state: 0,
        generation: 42,
    });
    assert!(
        harness_2x.state().export_1x(),
        "new preview session must sync from global settings.export.export_1x"
    );

    // 3. 最小尺寸 640x480 下 2× 高分屏仍可通过「更多」菜单访问 1× 覆盖开关且通过可访问性检查
    let view_narrow = PreviewView::with_frame(&settings, f2, Vec::new());
    let mut harness_narrow = Harness::builder()
        .with_size(Vec2::new(640.0, 480.0))
        .with_step_dt(0.05)
        .with_context_setup(|ctx| ctx.set_fonts(test_fonts()))
        .build_ui_state(
            |ui, state: &mut PreviewView| {
                let _ = preview_ui(ui, state);
            },
            view_narrow,
        );
    harness_narrow.run();
    harness_narrow.check_accessibility();
    harness_narrow.get_by_label(&i18n::t("preview.action.more")).click();
    harness_narrow.run();
    harness_narrow.check_accessibility();
    harness_narrow.get_by_label(&label).click();
    harness_narrow.run();
    assert!(harness_narrow.state().export_1x());

    // 4. RegionTools 关闭标尺与取色后，预览工具集同步移除并安全回退当前选中工具
    let mut masked = StoredSettings::default();
    masked.region_tools.ruler = false;
    masked.region_tools.eyedropper = false;
    assert!(!tool_mask(&masked.region_tools).contains(&ToolId::Ruler));
    assert!(!tool_mask(&masked.region_tools).contains(&ToolId::Eyedropper));
    harness_narrow.state_mut().editor.select_tool(ToolId::Ruler);
    assert_eq!(harness_narrow.state().editor.tool, ToolId::Ruler);
    harness_narrow.state_mut().sync(&masked);
    assert!(!harness_narrow.state().editor.enabled.contains(&ToolId::Ruler));
    assert!(!harness_narrow.state().editor.enabled.contains(&ToolId::Eyedropper));
    assert_ne!(harness_narrow.state().editor.tool, ToolId::Ruler);
}
