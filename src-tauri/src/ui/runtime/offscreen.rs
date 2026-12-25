//! 离线 UI 视觉回归绘制路径（`--render-ui`）。
//! 交互式窗口直接渲染到交换链表面；本模块仅在显式导出 UI 样图时分配离屏纹理并回读像素，
//! 无需窗口、托盘或用户数据。
use super::{views, GpuShared, NativeError, Theme, WindowKey, WindowView};
use crate::settings::StoredSettings;
use wgpu::{TextureFormat, TextureUsages};

struct Offscreen {
    texture: wgpu::Texture,
    view: wgpu::TextureView,
    renderer: egui_wgpu::Renderer,
}

fn texture(gpu: &GpuShared, width: u32, height: u32, format: TextureFormat) -> wgpu::Texture {
    gpu.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("cropmark-offscreen"),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: TextureUsages::RENDER_ATTACHMENT
            | TextureUsages::TEXTURE_BINDING
            | TextureUsages::COPY_SRC,
        view_formats: &[],
    })
}

impl Offscreen {
    fn new(gpu: &GpuShared, width: u32, height: u32, srgb: bool) -> Self {
        let format = if srgb {
            TextureFormat::Rgba8UnormSrgb
        } else {
            TextureFormat::Rgba8Unorm
        };
        let texture = texture(gpu, width, height, format);
        Self {
            view: texture.create_view(&Default::default()),
            texture,
            renderer: egui_wgpu::Renderer::new(&gpu.device, format, Default::default()),
        }
    }

    fn draw(
        &mut self,
        gpu: &GpuShared,
        ctx: &egui::Context,
        mut output: egui::FullOutput,
        background: egui::Color32,
    ) {
        let clipped = ctx.tessellate(output.shapes, output.pixels_per_point);
        let screen = egui_wgpu::ScreenDescriptor {
            size_in_pixels: [self.texture.width(), self.texture.height()],
            pixels_per_point: output.pixels_per_point,
        };
        for (id, deltas) in output.textures_delta.set.drain() {
            for delta in deltas {
                self.renderer
                    .update_texture(&gpu.device, &gpu.queue, id, &delta);
            }
        }
        let clear = if self.texture.format().is_srgb() {
            egui::Rgba::from(background)
        } else {
            let [r, g, b, a] = background.to_array().map(|n| f32::from(n) / 255.0);
            egui::Rgba::from_rgba_premultiplied(r, g, b, a)
        };
        let mut encoder = gpu
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("cropmark-ui"),
            });
        let user_command_buffers =
            self.renderer
                .update_buffers(&gpu.device, &gpu.queue, &mut encoder, &clipped, &screen);
        {
            let attachment = Some(wgpu::RenderPassColorAttachment {
                view: &self.view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color {
                        r: clear.r() as f64,
                        g: clear.g() as f64,
                        b: clear.b() as f64,
                        a: clear.a() as f64,
                    }),
                    store: wgpu::StoreOp::Store,
                },
            });
            let pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("cropmark-ui"),
                color_attachments: &[attachment],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            self.renderer
                .render(&mut pass.forget_lifetime(), &clipped, &screen);
        }
        gpu.queue
            .submit(user_command_buffers.into_iter().chain([encoder.finish()]));
        for id in output.textures_delta.free.drain() {
            self.renderer.free_texture(&id);
        }
    }

    fn pixels(&self, gpu: &GpuShared) -> Result<Vec<u8>, NativeError> {
        let size = self.texture.size();
        let row = 4 * size.width;
        let stride = row.next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
        let buffer = gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("cropmark-readback"),
            size: u64::from(stride) * u64::from(size.height),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut encoder = gpu.device.create_command_encoder(&Default::default());
        encoder.copy_texture_to_buffer(
            self.texture.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(stride),
                    rows_per_image: None,
                },
            },
            size,
        );
        gpu.queue.submit([encoder.finish()]);
        let (sender, receiver) = std::sync::mpsc::sync_channel(1);
        buffer
            .slice(..)
            .map_async(wgpu::MapMode::Read, move |result| {
                let _ = sender.send(result);
            });
        gpu.device
            .poll(wgpu::PollType::wait_indefinitely())
            .map_err(|e| NativeError(e.to_string()))?;
        receiver
            .recv()
            .map_err(|e| NativeError(e.to_string()))?
            .map_err(|e| NativeError(e.to_string()))?;
        let mapped = buffer
            .slice(..)
            .get_mapped_range()
            .map_err(|e| NativeError(e.to_string()))?;
        let mut rgba = Vec::with_capacity((row * size.height) as usize);
        for line in mapped.chunks_exact(stride as usize) {
            rgba.extend_from_slice(&line[..row as usize]);
        }
        drop(mapped);
        buffer.unmap();
        Ok(rgba)
    }
}

fn sample_frame() -> crate::capture::buffer::Frame {
    let image =
        crate::ui::design::raster_svg(include_str!("../../../assets/icons/preview-sample.svg"), 1);
    crate::capture::buffer::Frame {
        width: image.width(),
        height: image.height(),
        scale: 1.0,
        rgba: image.take(),
    }
}

fn window_sample(
    label: &str,
    [width, height]: [u32; 2],
    scale: f32,
    settings: &StoredSettings,
) -> Result<Vec<u8>, NativeError> {
    use crate::capture::{
        buffer::Frame,
        geometry::PhysicalRect,
        selection::{
            composer::Composer, FeatureFlags, InputEvent, LogicalKey, SelectionEngine,
            WorkspaceMode, WorkspaceRequest, WorkspaceWindow,
        },
    };
    let original = sample_frame();
    let pixels = image::RgbaImage::from_raw(original.width, original.height, original.rgba)
        .expect("sample size");
    let rgba = image::imageops::resize(
        &pixels,
        width,
        height,
        image::imageops::FilterType::Triangle,
    )
    .into_raw();
    let frame = Frame {
        width,
        height,
        scale: f64::from(scale),
        rgba,
    };

    let primary = PhysicalRect {
        x: (width as f32 * 0.14).round() as u32,
        y: (height as f32 * 0.14).round() as u32,
        width: (width as f32 * 0.56).round().max(120.0) as u32,
        height: (height as f32 * 0.56).round().max(90.0) as u32,
    };
    let behind_browser = PhysicalRect {
        x: (width as f32 * 0.22).round() as u32,
        y: (height as f32 * 0.18).round() as u32,
        width: (width as f32 * 0.62).round().max(120.0) as u32,
        height: (height as f32 * 0.60).round().max(90.0) as u32,
    };
    let behind_term = PhysicalRect {
        x: (width as f32 * 0.18).round() as u32,
        y: (height as f32 * 0.22).round() as u32,
        width: (width as f32 * 0.58).round().max(120.0) as u32,
        height: (height as f32 * 0.54).round().max(90.0) as u32,
    };
    let windows = vec![
        WorkspaceWindow {
            id: "sample-vscode".into(),
            app_name: "Visual Studio Code".into(),
            title: "session.rs - Cropmark Window Capture Redesign".into(),
            monitor_id: "display-1".into(),
            monitor_label: "Display 1".into(),
            raw_width: primary.width,
            raw_height: primary.height,
            rect: Some(primary),
        },
        WorkspaceWindow {
            id: "sample-safari".into(),
            app_name: "Safari".into(),
            title: "ScreenCaptureKit Documentation".into(),
            monitor_id: "display-1".into(),
            monitor_label: "Display 1".into(),
            raw_width: behind_browser.width,
            raw_height: behind_browser.height,
            rect: Some(behind_browser),
        },
        WorkspaceWindow {
            id: "sample-terminal".into(),
            app_name: "Terminal".into(),
            title: "cargo test --locked".into(),
            monitor_id: "display-1".into(),
            monitor_label: "Display 1".into(),
            raw_width: behind_term.width,
            raw_height: behind_term.height,
            rect: Some(behind_term),
        },
        WorkspaceWindow {
            id: "sample-slack".into(),
            app_name: "Slack".into(),
            title: "#design-review - Cropmark".into(),
            monitor_id: "display-2".into(),
            monitor_label: "Display 2".into(),
            raw_width: 1440,
            raw_height: 900,
            rect: None,
        },
        WorkspaceWindow {
            id: "sample-figma".into(),
            app_name: "Figma".into(),
            title: "Window Spotlight & Picker Specs".into(),
            monitor_id: "display-2".into(),
            monitor_label: "Display 2".into(),
            raw_width: 1920,
            raw_height: 1080,
            rect: None,
        },
    ];

    let flags = FeatureFlags {
        tools: crate::capture::session::region_tools_from_settings(settings.region_tools),
        ocr_entry: true,
        qr_entry: true,
        pin_entry: true,
        window_shadow: settings.capture.window_shadow,
        allow_window_switch: true,
        ..Default::default()
    };
    let mut engine = SelectionEngine::new(width, height, flags)
        .with_scale(frame.scale)
        .with_workspace(WorkspaceRequest {
            mode: WorkspaceMode::Window,
            windows,
        });
    let overlap_x = (primary.x + primary.width / 2) as i32;
    let overlap_y = (primary.y + primary.height / 2) as i32;
    engine.seed_cursor(overlap_x, overlap_y);
    engine.handle_event(InputEvent::PointerMove {
        x: overlap_x,
        y: overlap_y,
    });
    match label {
        "window-locked" => {
            engine.handle_event(InputEvent::LeftDown {
                x: overlap_x,
                y: overlap_y,
            });
            engine.handle_event(InputEvent::LeftUp {
                x: overlap_x,
                y: overlap_y,
            });
        }
        "window-picker" => {
            engine.handle_event(InputEvent::Key {
                key: LogicalKey::WindowPicker,
                shift: false,
            });
        }
        _ => {}
    }

    let window_overlay = engine
        .window_overlay()
        .ok_or_else(|| NativeError("window sample did not produce a window overlay".into()))?;
    let composer = Composer::new(&frame).map_err(|e| NativeError(format!("{e:?}")))?;
    Ok(composer
        .with_palette(Theme::from_settings(settings).palette(false))
        .compose_window(&engine.scene(), &window_overlay))
}

fn region_sample(
    label: &str,
    [width, height]: [u32; 2],
    scale: f32,
    settings: &StoredSettings,
) -> Result<Vec<u8>, NativeError> {
    use crate::capture::{
        buffer::Frame,
        selection::{
            composer::Composer, AnnotationOptions, AnnotationTool, FeatureFlags, InputEvent,
            SelectionAction, SelectionEngine,
        },
    };
    let original = sample_frame();
    let pixels = image::RgbaImage::from_raw(original.width, original.height, original.rgba)
        .expect("sample size");
    let rgba = image::imageops::resize(
        &pixels,
        width,
        height,
        image::imageops::FilterType::Triangle,
    )
    .into_raw();
    let frame = Frame {
        width,
        height,
        scale: f64::from(scale),
        rgba,
    };
    let flags = FeatureFlags {
        tools: crate::capture::session::region_tools_from_settings(settings.region_tools),
        ocr_entry: settings.region_tools.ocr,
        qr_entry: settings.region_tools.qr,
        toolbar_quick_save: settings.region_tools.quick_save,
        long_capture: label == "region-menu",
        recording: label == "region-menu",
        ..Default::default()
    };
    let mut engine = SelectionEngine::new(width, height, flags)
        .with_scale(frame.scale)
        .with_annotation_options(AnnotationOptions {
            text_input: true,
            ..Default::default()
        });
    let (w, h) = (width as i32, height as i32);
    engine.seed_cursor(w / 3, h / 3);
    if label != "region-pick" {
        engine.handle_event(InputEvent::LeftDown { x: w / 5, y: h / 6 });
        let (x, y) = (w * 4 / 5, h * 2 / 3);
        engine.handle_event(InputEvent::PointerMove { x, y });
        if label != "region-drag" {
            engine.handle_event(InputEvent::LeftUp { x, y });
            if label == "region-style" {
                engine.handle_event(InputEvent::Key {
                    key: crate::capture::selection::LogicalKey::Tool(AnnotationTool::Arrow),
                    shift: false,
                });
            } else if label == "region-menu" {
                let (_, rect) = engine
                    .unified_toolbar()
                    .and_then(|bar| {
                        bar.buttons
                            .into_iter()
                            .find(|(action, _)| *action == SelectionAction::More)
                    })
                    .ok_or_else(|| NativeError("No overflow menu at this size".into()))?;
                let (x, y) = rect.center();
                engine.handle_event(InputEvent::LeftDown { x, y });
                engine.handle_event(InputEvent::LeftUp { x, y });
            }
            engine.handle_event(InputEvent::PointerMove {
                x: w * 3 / 5,
                y: h / 2,
            });
        }
    }
    let composer = Composer::new(&frame).map_err(|e| NativeError(format!("{e:?}")))?;
    Ok(composer
        .with_palette(Theme::from_settings(settings).palette(false))
        .compose_with_overlay(&engine.scene(), &engine.annotation_overlay()))
}

fn sample_thumb(top: [u8; 3], bottom: [u8; 3]) -> crate::capture::buffer::Frame {
    let (width, height) = (160u32, 96u32);
    let mut rgba = Vec::with_capacity((width * height * 4) as usize);
    for y in 0..height {
        let ty = y as f32 / (height - 1) as f32;
        for x in 0..width {
            let tx = x as f32 / (width - 1) as f32;
            let t = (tx * 0.35 + ty * 0.65).clamp(0.0, 1.0);
            let r = (f32::from(top[0]) * (1.0 - t) + f32::from(bottom[0]) * t).round() as u8;
            let g = (f32::from(top[1]) * (1.0 - t) + f32::from(bottom[1]) * t).round() as u8;
            let b = (f32::from(top[2]) * (1.0 - t) + f32::from(bottom[2]) * t).round() as u8;
            rgba.extend_from_slice(&[r, g, b, 255]);
        }
    }
    crate::capture::buffer::Frame {
        width,
        height,
        scale: 1.0,
        rgba,
    }
}

fn sample_history_view(
    ctx: &egui::Context,
    settings: &StoredSettings,
) -> crate::ui::history::HistoryView {
    use crate::history::{HistoryEntryView, HistoryListPayload};
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(1_760_000_000_000);
    let entries = vec![
        HistoryEntryView {
            id: "sample-1".into(),
            created_at: now.saturating_sub(120_000),
            width: 1920,
            height: 1080,
            thumb_missing: false,
            image_missing: false,
            mode: Some("region".into()),
            favorite: true,
            note: "Cropmark UI".into(),
            file_size: Some(248_000),
            ocr_text: None,
            ocr_indexed: true,
        },
        HistoryEntryView {
            id: "sample-2".into(),
            created_at: now.saturating_sub(900_000),
            width: 1440,
            height: 900,
            thumb_missing: false,
            image_missing: false,
            mode: Some("window".into()),
            favorite: false,
            note: "Design review".into(),
            file_size: Some(184_000),
            ocr_text: None,
            ocr_indexed: true,
        },
        HistoryEntryView {
            id: "sample-3".into(),
            created_at: now.saturating_sub(86_400_000),
            width: 2560,
            height: 1440,
            thumb_missing: false,
            image_missing: false,
            mode: Some("fullscreen".into()),
            favorite: false,
            note: String::new(),
            file_size: Some(512_000),
            ocr_text: None,
            ocr_indexed: false,
        },
        HistoryEntryView {
            id: "sample-4".into(),
            created_at: now.saturating_sub(172_800_000),
            width: 880,
            height: 2160,
            thumb_missing: false,
            image_missing: false,
            mode: Some("long".into()),
            favorite: true,
            note: "Long capture".into(),
            file_size: Some(396_000),
            ocr_text: None,
            ocr_indexed: true,
        },
    ];
    let mut view = crate::ui::history::HistoryView::from_payload(
        HistoryListPayload {
            entries,
            notice: None,
            tools_enabled: true,
            pending_undo: None,
        },
        settings.history.limit,
    );
    view.selected = Some("sample-1".into());
    view.inject_sample_thumb(ctx, "sample-1", &sample_frame());
    view.inject_sample_thumb(
        ctx,
        "sample-2",
        &sample_thumb([0x38, 0xBD, 0xF8], [0x63, 0x66, 0xF1]),
    );
    view.inject_sample_thumb(
        ctx,
        "sample-3",
        &sample_thumb([0xF5, 0x9E, 0x0B], [0xFB, 0x71, 0x85]),
    );
    view.inject_sample_thumb(
        ctx,
        "sample-4",
        &sample_thumb([0x10, 0xB9, 0x81], [0x0E, 0xA5, 0xE9]),
    );
    view
}

fn sample(
    ctx: &egui::Context,
    key: WindowKey,
    settings: &StoredSettings,
    label: &str,
) -> WindowView {
    match key {
        WindowKey::Hub => {
            use crate::ui::hub::{HubTab, HubView};
            let tab = match label {
                "hub-settings"
                | "hub-update-available"
                | "hub-update-confirm"
                | "hub-update-downloading"
                | "hub-update-failed" => HubTab::Settings,
                "hub-guide" => HubTab::Guide,
                _ => HubTab::History,
            };
            let mut history = sample_history_view(ctx, settings);
            if label == "hub-list" {
                history.list_view = true;
                history.selected = None;
            }
            let mut hub = HubView::with_history(
                tab,
                settings.clone(),
                crate::autostart::AutostartState {
                    enabled: false,
                    message: None,
                    rejection: None,
                },
                history,
                true,
            );
            if label.starts_with("hub-update-") {
                let release = crate::updates::ReleaseInfo {
                    current: crate::updates::current_version().to_owned(),
                    latest: "0.5.0".into(),
                    url: "https://github.com/sakullla/cropmark/releases/tag/v0.5.0".into(),
                    pub_date: Some("2026-12-20T08:00:00Z".into()),
                    notes: Some(
                        "- 全量 UI/UX 现代化重做\n- 零阻塞异步检查更新与下载进度条\n- 全生命周期内存回收与待机 0% CPU"
                            .into(),
                    ),
                    install_form: crate::updater::InstallForm::WindowsNsis,
                };
                hub.open_settings_section(crate::ui::settings::Section::About);
                match label {
                    "hub-update-available" => {
                        hub.settings
                            .set_update_snapshot(crate::updates::UpdateSnapshot {
                                generation: 1,
                                phase: crate::updates::UpdatePhase::Available(release),
                                relaunch_notice: None,
                            });
                    }
                    "hub-update-confirm" => {
                        hub.settings
                            .set_update_snapshot(crate::updates::UpdateSnapshot {
                                generation: 1,
                                phase: crate::updates::UpdatePhase::Available(release),
                                relaunch_notice: None,
                            });
                        hub.settings.arm_update_install_confirm();
                    }
                    "hub-update-downloading" => {
                        hub.settings
                            .set_update_snapshot(crate::updates::UpdateSnapshot {
                                generation: 2,
                                phase: crate::updates::UpdatePhase::Downloading {
                                    release,
                                    downloaded: 18 * 1024 * 1024 + 400 * 1024,
                                    total: Some(42 * 1024 * 1024),
                                },
                                relaunch_notice: None,
                            });
                    }
                    "hub-update-failed" => {
                        hub.settings
                            .set_update_snapshot(crate::updates::UpdateSnapshot {
                                generation: 3,
                                phase: crate::updates::UpdatePhase::Failed {
                                    kind: crate::updates::FailureKind::Download,
                                    message: crate::i18n::tp(
                                        "updates.download_stalled",
                                        &[("seconds", "30")],
                                    ),
                                    release: Some(release),
                                },
                                relaunch_notice: Some(crate::i18n::t("updates.relaunch_failed")),
                            });
                    }
                    _ => {}
                }
            }
            WindowView::Hub(hub)
        }
        WindowKey::Settings => WindowView::Settings(crate::ui::settings::SettingsView::new(
            settings.clone(),
            crate::autostart::AutostartState {
                enabled: false,
                message: None,
                rejection: None,
            },
        )),
        WindowKey::History => WindowView::History(sample_history_view(ctx, settings)),
        WindowKey::RecordControl => {
            use crate::record::{RecordFormat, RecordingPhase, RecordingStatus};
            let mut view = crate::ui::record::RecordView::new(settings.recording);
            if label == "record-preview" {
                view.sync(None, Vec::new(), false, settings.recording);
                view.set_preview(crate::record::hud::RecordingPreviewInfo {
                    temp_path: String::new(),
                    format: RecordFormat::Mp4,
                    width: 1280,
                    height: 720,
                    duration_ms: 8_400,
                    fps: 30,
                    auto_stopped: false,
                });
                view.set_expanded(true);
            } else {
                view.sync(
                    Some(RecordingStatus {
                        phase: RecordingPhase::Recording,
                        format: RecordFormat::Mp4,
                        frame_count: 360,
                        elapsed_ms: 12000,
                        width: 1280,
                        height: 720,
                        fps: 30,
                        behind: false,
                        auto_stopped: false,
                        error: None,
                        countdown_ms: None,
                    }),
                    Vec::new(),
                    false,
                    settings.recording,
                );
            }
            WindowView::Record(view)
        }
        WindowKey::Preview => {
            let mut view = crate::ui::preview::PreviewView::new(settings);
            view.load(crate::ui::preview::PreviewInput {
                frame: sample_frame(),
                annotations: Vec::new(),
                writeback: None,
                mode: crate::hotkeys::CaptureMode::Region,
                long_capture: false,
                copy_state: 0,
                generation: 1,
            });
            match label {
                "preview-beautify" => {
                    view.export.apply_beautify = true;
                    view.export.beautify.preset = "ocean".into();
                    view.export.beautify.padding = 48;
                    view.export.beautify.radius = 14;
                    view.export.beautify.shadow = true;
                    view.show_beautify();
                }
                "ocr" => {
                    view.ocr.show();
                    view.ocr.set_document(crate::ocr::OcrDocument {
                        spans: vec![],
                        full_text: crate::i18n::t("guide.lead"),
                    });
                }
                "qr" => {
                    view.qr.show();
                    view.qr.set_payload(crate::qr::QrPayload {
                        contents: vec!["Cropmark".into()],
                        codes: vec![crate::qr::QrCode {
                            text: "Cropmark".into(),
                            x: 0,
                            y: 0,
                            width: 0,
                            height: 0,
                        }],
                    });
                }
                _ => {}
            }
            WindowView::Preview(view)
        }
        _ => {
            let mut view = WindowView::new(key, settings, Theme::from_settings(settings));
            match &mut view {
                WindowView::Scroll(scroll) => {
                    scroll.apply_status(Some(crate::capture::scroll::ScrollStatus {
                        state: "running".into(),
                        axis: crate::capture::scroll::CaptureAxis::Vertical,
                        width: 880,
                        height: 2160,
                        appended: 1280,
                        can_undo: true,
                        segment_count: 3,
                    }))
                }
                WindowView::Toast(toast) => {
                    toast.show(
                        crate::i18n::t("toast.copied"),
                        std::time::Instant::now() - std::time::Duration::from_millis(200),
                    );
                }
                WindowView::QuickAccess(qa) => {
                    qa.push(
                        crate::ui::quick_access::QuickAccessItem {
                            frame: sample_frame(),
                            mode: Some(crate::hotkeys::CaptureMode::Region),
                            saved_path: None,
                        },
                        std::time::Instant::now(),
                    );
                }
                WindowView::Delay(delay) => delay.begin(
                    5000,
                    std::time::Instant::now() - std::time::Duration::from_secs(2),
                ),
                WindowView::Error(error) => {
                    error.show(crate::capture::error::CaptureError::permission(
                        "error.capture.no_permission",
                        "",
                    ))
                }
                WindowView::Pin(pin) => {
                    pin.set_frame(sample_frame());
                    if label == "pin-hover" {
                        pin.set_hover_pinned(true);
                    } else if label == "pin-menu" {
                        pin.open_menu();
                    }
                }
                _ => {}
            }
            view
        }
    }
}

fn dimensions(width: u32, height: u32, scale: f32) -> Result<[u32; 2], NativeError> {
    if !(0.5..=4.0).contains(&scale) || width < 280 || height < 62 {
        return Err(NativeError("界面尺寸或缩放无效".into()));
    }
    let pixels = [width, height].map(|n| (n as f32 * scale).round() as u32);
    if pixels.iter().any(|n| *n > 8192) || pixels[0] * pixels[1] > 16_777_216 {
        return Err(NativeError("离屏画布过大".into()));
    }
    Ok(pixels)
}

fn parse_accent(value: &str) -> Option<&'static str> {
    match value {
        "cobalt" => Some("cobalt"),
        "iris" => Some("iris"),
        "amber" => Some("amber"),
        "jade" => Some("jade"),
        "graphite" => Some("graphite"),
        _ => None,
    }
}

fn resolve_render_key(label: &str) -> Option<(WindowKey, bool)> {
    let overlay = matches!(
        label,
        "region"
            | "region-pick"
            | "region-drag"
            | "region-style"
            | "region-menu"
            | "window-hover"
            | "window-locked"
            | "window-picker"
    );
    let key = match label {
        "hub"
        | "hub-history"
        | "hub-list"
        | "hub-settings"
        | "hub-guide"
        | "hub-update-available"
        | "hub-update-confirm"
        | "hub-update-downloading"
        | "hub-update-failed" => WindowKey::Hub,
        "pin" | "pin-hover" | "pin-menu" => WindowKey::Pin(0),
        "preview-beautify" | "ocr" | "qr" => WindowKey::Preview,
        "record-preview" => WindowKey::RecordControl,
        _ if overlay => WindowKey::Preview,
        _ => WindowKey::from_label(label)
            .filter(|key| !matches!(key, WindowKey::RecordOverlay | WindowKey::Pin(_)))?,
    };
    Some((key, overlay))
}

/// 独立的 UI 验收入口，不进入 winit 事件循环，不加载真实截图、历史或配置。
pub fn render_ui(args: &[String]) -> Result<(), NativeError> {
    let usage = || NativeError(super::USAGE.to_owned());
    let [label, path, options @ ..] = args else {
        return Err(usage());
    };
    let (key, region) = resolve_render_key(label).ok_or_else(usage)?;
    let (w, h) = if region {
        (1200.0, 675.0)
    } else if matches!(key, WindowKey::Pin(_)) {
        (640.0, 360.0)
    } else if label == "record-preview" {
        (420.0, 360.0)
    } else {
        key.spec().initial_size
    };
    let (mut width, mut height, mut scale) = (w as u32, h as u32, 1.0);
    let mut settings = StoredSettings {
        theme: "light".into(),
        language: "zh-CN".into(),
        ..Default::default()
    };
    let mut section = if label.starts_with("hub-update-") {
        crate::ui::settings::Section::About
    } else {
        crate::ui::settings::Section::Capture
    };
    for pair in options.chunks(2) {
        let [name, value] = pair else {
            return Err(usage());
        };
        match name.as_str() {
            "--theme" if matches!(value.as_str(), "light" | "dark") => {
                settings.theme.clone_from(value)
            }
            "--accent" => {
                let accent = parse_accent(value).ok_or_else(usage)?;
                settings.accent = accent.to_owned();
            }
            "--language" if matches!(value.as_str(), "zh-CN" | "en") => {
                settings.language.clone_from(value)
            }
            "--section" if matches!(key, WindowKey::Settings | WindowKey::Hub) => {
                use crate::ui::settings::Section;
                section = match value.as_str() {
                    "capture" => Section::Capture,
                    "shortcuts" => Section::Shortcuts,
                    "recording" => Section::Recording,
                    "history" => Section::History,
                    "export" => Section::Export,
                    "general" => Section::General,
                    "about" => Section::About,
                    _ => return Err(usage()),
                };
            }
            "--scale" => scale = value.parse().map_err(|_| usage())?,
            "--size" => {
                let (w, h) = value.split_once('x').ok_or_else(usage)?;
                width = w.parse().map_err(|_| usage())?;
                height = h.parse().map_err(|_| usage())?;
            }
            _ => return Err(usage()),
        }
    }
    let min = match key {
        WindowKey::Toast => (320, 62),
        WindowKey::QuickAccess => (308, 168),
        WindowKey::CaptureDelay => (280, 88),
        _ => (320, 96),
    };
    if width < min.0 || height < min.1 {
        return Err(usage());
    }
    let [pw, ph] = dimensions(width, height, scale)?;
    crate::i18n::set_language(crate::i18n::resolve_setting(&settings.language));
    if region {
        let rgba = if label.starts_with("window-") {
            window_sample(label, [pw, ph], scale, &settings)?
        } else {
            region_sample(label, [pw, ph], scale, &settings)?
        };
        return write_png(path, pw, ph, &rgba);
    }
    let theme = Theme::from_settings(&settings);
    let ctx = egui::Context::default();
    ctx.set_fonts(crate::ui::fonts::font_definitions().0);
    theme.apply(&ctx, false);
    let mut view = sample(&ctx, key, &settings, label);
    match &mut view {
        WindowView::Settings(settings) => settings.section = section,
        WindowView::Hub(hub) => hub.settings.section = section,
        _ => {}
    }
    let gpu = GpuShared::new_headless()?;
    if pw.max(ph) as usize > gpu.max_texture_side {
        return Err(NativeError("超过设备纹理上限".into()));
    }
    let mut target = Offscreen::new(&gpu, pw, ph, false);
    // 首帧用来测量字体和面板，后续帧稳定自适应布局。
    for pass in 0..3 {
        let mut input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(width as f32, height as f32),
            )),
            time: Some(pass as f64 * 0.2),
            ..Default::default()
        };
        input
            .viewports
            .get_mut(&egui::ViewportId::ROOT)
            .unwrap()
            .native_pixels_per_point = Some(scale);
        let output = ctx.run_ui(input, |root| {
            let _ = views::window_ui(root, key, &mut view);
        });
        let clear = if key.spec().transparent {
            egui::Color32::TRANSPARENT
        } else {
            theme.palette(false).bg
        };
        target.draw(&gpu, &ctx, output, clear);
    }
    write_png(path, pw, ph, &target.pixels(&gpu)?)
}
fn write_png(path: &str, pw: u32, ph: u32, rgba: &[u8]) -> Result<(), NativeError> {
    let mut file =
        std::fs::File::create_new(path).map_err(|e| NativeError(format!("{path}: {e}")))?;
    image::write_buffer_with_format(
        &mut file,
        rgba,
        pw,
        ph,
        image::ExtendedColorType::Rgba8,
        image::ImageFormat::Png,
    )
    .map_err(|e| NativeError(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn dimensions_validate_scale_and_pixel_budget() {
        assert_eq!(dimensions(701, 501, 1.5).unwrap(), [1052, 752]);
        assert!(dimensions(960, 640, f32::NAN).is_err());
        assert!(dimensions(8192, 8192, 1.0).is_err());
        assert!(dimensions(u32::MAX, 640, 2.0).is_err());
    }

    #[test]
    fn render_ui_supports_accents_hub_and_new_visual_labels() {
        for accent in ["cobalt", "iris", "amber", "jade", "graphite"] {
            assert_eq!(parse_accent(accent), Some(accent));
        }
        assert_eq!(parse_accent("invalid"), None);
        assert_eq!(resolve_render_key("hub"), Some((WindowKey::Hub, false)));
        assert_eq!(
            resolve_render_key("hub-list"),
            Some((WindowKey::Hub, false))
        );
        assert_eq!(
            resolve_render_key("hub-history"),
            Some((WindowKey::Hub, false))
        );
        assert_eq!(
            resolve_render_key("hub-settings"),
            Some((WindowKey::Hub, false))
        );
        assert_eq!(
            resolve_render_key("hub-guide"),
            Some((WindowKey::Hub, false))
        );
        for update_label in [
            "hub-update-available",
            "hub-update-confirm",
            "hub-update-downloading",
            "hub-update-failed",
        ] {
            assert_eq!(
                resolve_render_key(update_label),
                Some((WindowKey::Hub, false))
            );
        }
        assert_eq!(
            resolve_render_key("preview-beautify"),
            Some((WindowKey::Preview, false))
        );
        assert_eq!(
            resolve_render_key("pin-hover"),
            Some((WindowKey::Pin(0), false))
        );
        assert_eq!(
            resolve_render_key("record-control"),
            Some((WindowKey::RecordControl, false))
        );
        assert_eq!(
            WindowKey::RecordControl.spec().initial_size,
            (
                crate::ui::record::CONTROL_WIDTH,
                crate::ui::record::RECORDING_COMPACT_HEIGHT,
            )
        );
        {
            let ctx = egui::Context::default();
            let settings = StoredSettings::default();
            if let WindowView::Record(record) =
                sample(&ctx, WindowKey::RecordControl, &settings, "record-control")
            {
                assert!(
                    record.desired_height() <= WindowKey::RecordControl.spec().initial_size.1,
                    "record-control sample height {} must fit initial_size {:?}",
                    record.desired_height(),
                    WindowKey::RecordControl.spec().initial_size
                );
            } else {
                panic!("record-control sample must produce WindowView::Record");
            }
        }
        assert_eq!(
            resolve_render_key("record-preview"),
            Some((WindowKey::RecordControl, false))
        );
        let mut window_frames = Vec::new();
        for window_label in ["window-hover", "window-locked", "window-picker"] {
            assert_eq!(
                resolve_render_key(window_label),
                Some((WindowKey::Preview, true))
            );
            let rgba = window_sample(window_label, [640, 360], 1.0, &StoredSettings::default())
                .expect("window sample renders");
            assert_eq!(rgba.len(), 640 * 360 * 4);
            window_frames.push(rgba);
        }
        assert_ne!(window_frames[0], window_frames[1]);
        assert_ne!(window_frames[0], window_frames[2]);
        assert_ne!(window_frames[1], window_frames[2]);

        let mut region_frames = Vec::new();
        for region_label in [
            "region",
            "region-pick",
            "region-drag",
            "region-style",
            "region-menu",
        ] {
            assert_eq!(
                resolve_render_key(region_label),
                Some((WindowKey::Preview, true))
            );
            let rgba = region_sample(region_label, [640, 360], 1.0, &StoredSettings::default())
                .unwrap_or_else(|err| panic!("{region_label} sample failed: {err}"));
            assert_eq!(rgba.len(), 640 * 360 * 4);
            region_frames.push(rgba);
        }
        assert_ne!(region_frames[0], region_frames[1]);
        assert_ne!(region_frames[0], region_frames[3]);
    }
}
