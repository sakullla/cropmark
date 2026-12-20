//! 所有窗口共用的离屏绘制路径。交互时仅在 GPU 内合成与呈现，
//! 只有显式导出 UI 样图时才读取像素，无需窗口、托盘或用户数据。
use super::{views, GpuShared, NativeError, Theme, WindowKey, WindowView};
use crate::settings::StoredSettings;
use wgpu::{TextureFormat, TextureUsages};

pub(super) struct Offscreen {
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
    pub(super) fn new(gpu: &GpuShared, width: u32, height: u32, srgb: bool) -> Self {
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

    pub(super) fn resize(&mut self, gpu: &GpuShared, width: u32, height: u32) {
        self.texture = texture(gpu, width, height, self.texture.format());
        self.view = self.texture.create_view(&Default::default());
    }

    pub(super) fn draw(
        &mut self,
        gpu: &GpuShared,
        ctx: &egui::Context,
        mut output: egui::FullOutput,
        background: egui::Color32,
        present: Option<(&wgpu::util::TextureBlitter, &wgpu::TextureView)>,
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
        if let Some((blitter, target)) = present {
            blitter.copy(&gpu.device, &mut encoder, &self.view, target);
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

fn sample(key: WindowKey, settings: &StoredSettings, label: &str) -> WindowView {
    match key {
        WindowKey::Settings => WindowView::Settings(crate::ui::settings::SettingsView::new(
            settings.clone(),
            crate::autostart::AutostartState {
                enabled: false,
                message: None,
                rejection: None,
            },
        )),
        WindowKey::History => WindowView::History(crate::ui::history::HistoryView::from_payload(
            crate::history::HistoryListPayload {
                entries: vec![],
                notice: None,
                tools_enabled: true,
                pending_undo: None,
            },
            settings.history.limit,
        )),
        WindowKey::RecordControl => {
            use crate::record::{RecordFormat, RecordingPhase, RecordingStatus};
            let mut view = crate::ui::record::RecordView::new(settings.recording);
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
                    if label == "pin-menu" {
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

/// 独立的 UI 验收入口，不进入 winit 事件循环，不加载真实截图、历史或配置。
pub fn render_ui(args: &[String]) -> Result<(), NativeError> {
    let usage = || NativeError(super::USAGE.to_owned());
    let [label, path, options @ ..] = args else {
        return Err(usage());
    };
    let region = matches!(
        label.as_str(),
        "region" | "region-pick" | "region-drag" | "region-style" | "region-menu"
    );
    let key = match label.as_str() {
        "pin" | "pin-menu" => WindowKey::Pin(0),
        "ocr" | "qr" => WindowKey::Preview,
        _ if region => WindowKey::Preview,
        _ => WindowKey::from_label(label)
            .filter(|key| !matches!(key, WindowKey::RecordOverlay | WindowKey::Pin(_)))
            .ok_or_else(usage)?,
    };
    let (w, h) = if region {
        (1200.0, 675.0)
    } else if matches!(key, WindowKey::Pin(_)) {
        (640.0, 360.0)
    } else {
        key.spec().initial_size
    };
    let (mut width, mut height, mut scale) = (w as u32, h as u32, 1.0);
    let mut settings = StoredSettings {
        theme: "light".into(),
        language: "zh-CN".into(),
        ..Default::default()
    };
    let mut section = crate::ui::settings::Section::Capture;
    for pair in options.chunks(2) {
        let [name, value] = pair else {
            return Err(usage());
        };
        match name.as_str() {
            "--theme" if matches!(value.as_str(), "light" | "dark") => {
                settings.theme.clone_from(value)
            }
            "--language" if matches!(value.as_str(), "zh-CN" | "en") => {
                settings.language.clone_from(value)
            }
            "--section" if key == WindowKey::Settings => {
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
        WindowKey::CaptureDelay => (280, 88),
        _ => (320, 96),
    };
    if width < min.0 || height < min.1 {
        return Err(usage());
    }
    let [pw, ph] = dimensions(width, height, scale)?;
    crate::i18n::set_language(crate::i18n::resolve_setting(&settings.language));
    if region {
        return write_png(
            path,
            pw,
            ph,
            &region_sample(label, [pw, ph], scale, &settings)?,
        );
    }
    let theme = Theme::from_settings(&settings);
    let ctx = egui::Context::default();
    ctx.set_fonts(crate::ui::fonts::font_definitions().0);
    theme.apply(&ctx, false);
    let mut view = sample(key, &settings, label);
    if let WindowView::Settings(settings) = &mut view {
        settings.section = section;
    }
    let gpu = GpuShared::new(wgpu::Instance::default(), None)?;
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
        target.draw(&gpu, &ctx, output, theme.palette(false).bg, None);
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
}
