//! Wayland layer-shell 选区/工作区壳(ADR-6)。
//!
//! 只在支持 `zwlr_layer_shell_v1` 的合成器(wlroots、KWin 等)上使用:
//! 以 Overlay layer 创建锚定输出左上角的全屏 layer surface,用 SHM 缓冲呈现
//! 现有 `Composer` 位图;指针/键盘事件按 surface 局部坐标缩放回冻结帧物理
//! 像素后交给平台无关引擎。GNOME 等不支持 layer-shell 的会话不会进入本
//! 模块,由会话层走 xdg-desktop-portal 交互截图(见 `platform/linux.rs` 与
//! `native_overlay::portal_interactive_screenshot`)。
//!
//! 与 X11/Win32/macOS 壳保持同一结果契约:`RegionOutcome` 动作沿用会话层
//! 既有路径,窗口选择返回窗口 id。事件循环使用 SCTK 的 calloop 集成,并由
//! 100ms 定时器轮询 `request_shell_close` 的全局关闭标记,保证 stale 会话
//! 不会把旧覆盖层留在屏幕上。

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use smithay_client_toolkit::{
    compositor::{CompositorHandler, CompositorState},
    delegate_compositor, delegate_layer, delegate_output, delegate_pointer, delegate_registry,
    delegate_seat, delegate_shm,
    output::{OutputHandler, OutputState},
    registry::{ProvidesRegistryState, RegistryState},
    registry_handlers,
    reexports::{
        calloop::{self, LoopSignal, timer::{TimeoutAction, Timer}},
        calloop_wayland_source::WaylandSource,
        client::{
            globals::{registry_queue_init, GlobalListContents},
            protocol::{
                wl_keyboard, wl_output, wl_pointer, wl_registry, wl_seat, wl_shm, wl_surface,
            },
            Connection, Dispatch, Proxy, QueueHandle, WEnum,
        },
    },
    seat::{
        pointer::{PointerEvent, PointerEventKind, PointerHandler},
        Capability, SeatHandler, SeatState,
    },
    shell::{
        wlr_layer::{
            Anchor, KeyboardInteractivity, Layer, LayerShell, LayerShellHandler, LayerSurface,
            LayerSurfaceConfigure,
        },
        WaylandSurface,
    },
    shm::{slot::SlotPool, Shm, ShmHandler},
};

use crate::capture::buffer::Frame;
use crate::capture::error::CaptureError;
use crate::capture::geometry::MonitorGeom;
use crate::capture::scroll::CaptureAxis;
use crate::capture::selection::composer::{self, Composer};
use crate::capture::selection::{
    AnnotationOptions, EngineOutcome, FeatureFlags, InputEvent, LogicalKey, SelectionAction,
    SelectionEngine, WorkspaceRequest,
};
use crate::capture::session::QuietAction;

use super::{RegionOutcome, ShellHooks, WorkspaceOutcome};

/// 当前是否有 layer-shell 覆盖层。`request_shell_close` 只在活动会话中生效。
static ACTIVE: AtomicBool = AtomicBool::new(false);
/// 跨线程关闭请求;事件循环定时器每 100ms 轮询一次,避免 stale 会话残留。
static CLOSE_REQUESTED: AtomicBool = AtomicBool::new(false);
const CLOSE_POLL: Duration = Duration::from_millis(100);

struct ActiveGuard;
impl Drop for ActiveGuard {
    fn drop(&mut self) {
        ACTIVE.store(false, Ordering::SeqCst);
    }
}

pub fn shell_is_active() -> bool {
    ACTIVE.load(Ordering::SeqCst)
}

pub fn request_shell_close() {
    if ACTIVE.load(Ordering::SeqCst) {
        CLOSE_REQUESTED.store(true, Ordering::SeqCst);
    }
}

/// 探测 `zwlr_layer_shell_v1`;只建立 registry 连接,不创建覆盖层。
pub fn layer_shell_available() -> bool {
    let Ok(conn) = Connection::connect_to_env() else {
        return false;
    };
    let Ok((globals, _queue)) = registry_queue_init::<Probe>(&conn) else {
        return false;
    };
    globals
        .contents()
        .with_list(|list| list.iter().any(|global| global.interface == "zwlr_layer_shell_v1"))
}

struct Probe;
impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for Probe {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

/// surface 局部坐标 → 冻结帧物理像素(最近邻缩放);surface 未配置时返回原点。
fn scale_position_to_frame(
    position: (f64, f64),
    surface: (u32, u32),
    frame: (u32, u32),
) -> (i32, i32) {
    let (sw, sh) = surface;
    let (fw, fh) = frame;
    if sw == 0 || sh == 0 || fw == 0 || fh == 0 {
        return (0, 0);
    }
    let x = (position.0 / sw as f64 * fw as f64).round() as i32;
    let y = (position.1 / sh as f64 * fh as f64).round() as i32;
    (x.clamp(0, fw as i32 - 1), y.clamp(0, fh as i32 - 1))
}

/// 驱动一次 layer-shell 覆盖层会话。`monitor` 仅用于日志;冻结帧尺寸即
/// layer surface 的请求尺寸,合成器可向下钳制,呈现时按最近邻缩放。
pub fn pick_workspace(
    frame: &Frame,
    monitor: &MonitorGeom,
    request: WorkspaceRequest,
    flags: FeatureFlags,
    annotation_options: AnnotationOptions,
    hooks: ShellHooks,
) -> Result<WorkspaceOutcome, CaptureError> {
    let composer = Composer::new(frame)?.with_workspace_fixed(request.mode.is_fixed());
    let (frame_w, frame_h) = composer.size();
    if frame_w == 0 || frame_h == 0 {
        return Err(CaptureError::api("error.capture.buffer_empty"));
    }
    let engine = SelectionEngine::new(frame_w, frame_h, flags)
        .with_scale(frame.scale)
        .with_workspace(request)
        .with_annotation_options(annotation_options);

    let conn = Connection::connect_to_env()
        .map_err(|_| CaptureError::api("error.capture.platform_no_interface"))?;
    let (globals, mut event_queue) = registry_queue_init::<WaylandShell>(&conn)
        .map_err(|_| CaptureError::api("error.capture.platform_no_interface"))?;
    let qh = event_queue.handle();

    let compositor_state = CompositorState::bind(&globals, &qh)
        .map_err(|_| CaptureError::api("error.capture.platform_no_interface"))?;
    let layer_shell = LayerShell::bind(&globals, &qh).map_err(|_| {
        CaptureError::unavailable("error.capture.platform_no_interface")
    })?;
    let shm = Shm::bind(&globals, &qh)
        .map_err(|_| CaptureError::api("error.capture.platform_no_interface"))?;

    let surface = compositor_state.create_surface(&qh);
    let layer = layer_shell.create_layer_surface(
        &qh,
        surface,
        Layer::Overlay,
        Some("cropmark-selection"),
        None,
    );
    layer.set_anchor(Anchor::TOP | Anchor::LEFT);
    layer.set_size(frame_w, frame_h);
    layer.set_exclusive_zone(0);
    layer.set_keyboard_interactivity(KeyboardInteractivity::Exclusive);
    layer.commit();

    let pool = SlotPool::new(
        (frame_w as usize * frame_h as usize * 4).max(4),
        &shm,
    )
    .map_err(|_| CaptureError::api("error.capture.platform_no_interface"))?;

    let mut event_loop: calloop::EventLoop<WaylandShell> = calloop::EventLoop::try_new()
        .map_err(|_| CaptureError::api("error.capture.platform_no_interface"))?;
    let loop_handle = event_loop.handle();
    let signal = event_loop.get_signal();
    WaylandSource::new(conn.clone(), event_queue)
        .insert(loop_handle.clone())
        .map_err(|_| CaptureError::api("error.capture.platform_no_interface"))?;

    let timer = Timer::from_duration(CLOSE_POLL);
    loop_handle
        .insert_source(timer, |_, _, state: &mut WaylandShell| {
            if state.finished.is_none()
                && CLOSE_REQUESTED.swap(false, Ordering::SeqCst)
            {
                state.finish(WorkspaceOutcome::Region(RegionOutcome::Cancelled));
            }
            if state.finished.is_some() {
                TimeoutAction::Drop
            } else {
                TimeoutAction::ToDuration(CLOSE_POLL)
            }
        })
        .map_err(|_| CaptureError::api("error.capture.platform_no_interface"))?;

    let _guard = ActiveGuard;
    ACTIVE.store(true, Ordering::SeqCst);
    CLOSE_REQUESTED.store(false, Ordering::SeqCst);
    if std::env::var_os("CROPMARK_CAPTURE_TIMING").is_some() {
        eprintln!(
            "Cropmark wayland shell: enter {}x{} scale={} monitor={}",
            frame_w, frame_h, frame.scale, monitor.id
        );
    }

    let mut state = WaylandShell {
        registry_state: RegistryState::new(&globals),
        output_state: OutputState::new(&globals, &qh),
        seat_state: SeatState::new(&globals, &qh),
        shm,
        layer,
        pool,
        composer,
        engine,
        scratch: vec![0; frame_w as usize * frame_h as usize * 4],
        frame_size: (frame_w, frame_h),
        surface_size: (frame_w, frame_h),
        configured: false,
        finished: None,
        hooks,
        keyboard: None,
        pointer: None,
        shift: false,
        ctrl: false,
        signal,
    };

    let run = event_loop.run(None, &mut state, |state| {
        if state.finished.is_some() {
            state.signal.stop();
        }
    });
    if let Some(pointer) = state.pointer.take() {
        pointer.release();
    }
    if let Some(keyboard) = state.keyboard.take() {
        keyboard.release();
    }
    run.map_err(|_| CaptureError::api("error.capture.platform_no_interface"))?;
    Ok(state
        .finished
        .unwrap_or(WorkspaceOutcome::Region(RegionOutcome::Cancelled)))
}

struct WaylandShell {
    registry_state: RegistryState,
    output_state: OutputState,
    seat_state: SeatState,
    shm: Shm,
    layer: LayerSurface,
    pool: SlotPool,
    composer: Composer,
    engine: SelectionEngine,
    scratch: Vec<u8>,
    frame_size: (u32, u32),
    surface_size: (u32, u32),
    configured: bool,
    finished: Option<WorkspaceOutcome>,
    hooks: ShellHooks,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    pointer: Option<wl_pointer::WlPointer>,
    shift: bool,
    ctrl: bool,
    signal: LoopSignal,
}

impl WaylandShell {
    fn finish(&mut self, outcome: WorkspaceOutcome) {
        if self.finished.is_none() {
            self.finished = Some(outcome);
            self.signal.stop();
        }
    }

    fn to_frame(&self, position: (f64, f64)) -> (i32, i32) {
        scale_position_to_frame(position, self.surface_size, self.frame_size)
    }

    fn present(&mut self) {
        if !self.configured || self.finished.is_some() {
            return;
        }
        let (sw, sh) = self.surface_size;
        if sw == 0 || sh == 0 {
            return;
        }
        let stride = sw as i32 * 4;
        let (buffer, canvas) = match self.pool.create_buffer(
            sw as i32,
            sh as i32,
            stride,
            wl_shm::Format::Argb8888,
        ) {
            Ok(buffer) => buffer,
            Err(_) => return,
        };
        let scene = self.engine.scene();
        let overlay = self.engine.annotation_overlay();
        if self.engine.workspace_mode().is_window() {
            let windows = self.engine.workspace_windows();
            let hovered = self.engine.workspace_hovered();
            self.composer.compose_into_workspace(
                &scene,
                &overlay,
                windows,
                hovered,
                &mut self.scratch,
            );
        } else {
            self.composer
                .compose_into_with_overlay(&scene, &overlay, &mut self.scratch);
        }
        let (fw, fh) = self.frame_size;
        for y in 0..sh {
            let fy = (u64::from(y) * u64::from(fh) / u64::from(sh).max(1)) as u32;
            for x in 0..sw {
                let fx = (u64::from(x) * u64::from(fw) / u64::from(sw).max(1)) as u32;
                let src = ((fy * fw + fx) * 4) as usize;
                let dst = ((y * sw + x) * 4) as usize;
                if src + 3 < self.scratch.len() && dst + 3 < canvas.len() {
                    // RGBA → Argb8888 小端内存序(BGRA 字节)。
                    canvas[dst] = self.scratch[src + 2];
                    canvas[dst + 1] = self.scratch[src + 1];
                    canvas[dst + 2] = self.scratch[src];
                    canvas[dst + 3] = self.scratch[src + 3];
                }
            }
        }
        self.layer
            .wl_surface()
            .damage_buffer(0, 0, sw as i32, sh as i32);
        let _ = buffer.attach_to(self.layer.wl_surface());
        self.layer.commit();
    }

    fn publish_notice(&mut self) {
        while let Some(message) = self.engine.take_notice() {
            (self.hooks.notify)(&message);
        }
    }

    fn feed(&mut self, event: InputEvent) {
        let outcome = self.engine.handle_event(event);
        self.publish_notice();
        match outcome {
            EngineOutcome::Redraw => self.present(),
            EngineOutcome::WindowSelected(index) => {
                if let Some(window) = self.engine.workspace_windows().get(index) {
                    self.finish(WorkspaceOutcome::Window(window.id.clone()));
                }
            }
            EngineOutcome::Cancelled => {
                self.finish(WorkspaceOutcome::Region(RegionOutcome::Cancelled));
            }
            EngineOutcome::Confirmed(rect) => {
                if self.hold_recording_rect() {
                    self.finish(WorkspaceOutcome::Region(RegionOutcome::Preview(
                        rect,
                        self.engine.annotations().to_vec(),
                    )));
                }
            }
            EngineOutcome::Action(action) => self.dispatch_action(action),
        }
    }

    fn dispatch_action(&mut self, action: SelectionAction) {
        match action {
            SelectionAction::Annotate => {
                if let Some(outcome) = annotate_outcome(&self.engine) {
                    if self.hold_recording_rect() {
                        self.finish(WorkspaceOutcome::Region(outcome));
                    }
                }
            }
            SelectionAction::Cancel => {
                self.finish(WorkspaceOutcome::Region(RegionOutcome::Cancelled));
            }
            SelectionAction::CopyColor => {
                let cursor = self.engine.cursor();
                let pixel = self.composer.sample(cursor.0, cursor.1);
                let hex = composer::hex_readout(pixel);
                let text = format!("{} {}", hex, composer::rgb_readout(pixel));
                (self.hooks.copy_color)(&text, &hex);
            }
            SelectionAction::LongCapture => {
                if let Some(rect) = self.engine.selection() {
                    self.finish(WorkspaceOutcome::Region(RegionOutcome::LongCapture(
                        rect,
                        self.engine.annotations().to_vec(),
                        CaptureAxis::default(),
                    )));
                }
            }
            SelectionAction::Recording => {
                if let Some(outcome) = recording_outcome(&self.engine) {
                    if self.hold_recording_rect() {
                        self.finish(WorkspaceOutcome::Region(outcome));
                    }
                }
            }
            SelectionAction::Ocr => {
                if let Some(outcome) = ocr_outcome(&self.engine) {
                    self.finish(WorkspaceOutcome::Region(outcome));
                }
            }
            SelectionAction::Qr => {
                if let Some(outcome) = qr_outcome(&self.engine) {
                    self.finish(WorkspaceOutcome::Region(outcome));
                }
            }
            SelectionAction::Tool(_)
            | SelectionAction::Mode(_)
            | SelectionAction::Undo
            | SelectionAction::Redo
            | SelectionAction::Delete
            | SelectionAction::More => {}
            quiet => {
                if let (Some(rect), Some(action)) =
                    (self.engine.selection(), quiet_action_for(quiet))
                {
                    self.finish(WorkspaceOutcome::Region(RegionOutcome::Quiet(
                        rect,
                        action,
                        self.engine.annotations().to_vec(),
                    )));
                }
            }
        }
    }

    fn hold_recording_rect(&mut self) -> bool {
        let delay = self.engine.confirm_delay_ms();
        if delay == 0 || !self.engine.flags().recording {
            return true;
        }
        let steps = (delay / 100).max(1);
        for _ in 0..steps {
            self.present();
            std::thread::sleep(Duration::from_millis(100));
        }
        self.present();
        true
    }

    fn on_keycode(&mut self, key: u32, pressed: bool) {
        if key == 42 || key == 54 {
            self.shift = pressed;
            return;
        }
        if key == 29 || key == 97 {
            self.ctrl = pressed;
            return;
        }
        if !pressed {
            return;
        }
        if self.engine.text_edit().is_some() {
            if let Some(ch) = crate::capture::selection::evdev_text(key, self.shift) {
                self.feed(InputEvent::Text(ch.to_string()));
                return;
            }
        }
        let key = if self.ctrl && key == 44 {
            LogicalKey::Undo
        } else if self.ctrl && key == 21 {
            LogicalKey::Redo
        } else {
            let mapped = crate::capture::selection::logical_key_from_evdev(key);
            let Some(mapped) = mapped else {
                return;
            };
            mapped
        };
        self.feed(InputEvent::Key {
            key,
            shift: self.shift,
        });
    }
}

fn annotate_outcome(engine: &SelectionEngine) -> Option<RegionOutcome> {
    engine
        .selection()
        .map(|rect| RegionOutcome::Annotate(rect, engine.annotations().to_vec()))
}

fn ocr_outcome(engine: &SelectionEngine) -> Option<RegionOutcome> {
    engine
        .selection()
        .map(|rect| RegionOutcome::Ocr(rect, engine.annotations().to_vec()))
}

fn qr_outcome(engine: &SelectionEngine) -> Option<RegionOutcome> {
    engine
        .selection()
        .map(|rect| RegionOutcome::Qr(rect, engine.annotations().to_vec()))
}

fn recording_outcome(engine: &SelectionEngine) -> Option<RegionOutcome> {
    engine
        .selection()
        .map(|rect| RegionOutcome::Recording(rect, engine.annotations().to_vec()))
}

fn quiet_action_for(action: SelectionAction) -> Option<QuietAction> {
    match action {
        SelectionAction::Copy => Some(QuietAction::Copy),
        SelectionAction::Save => Some(QuietAction::Save),
        SelectionAction::Pin => Some(QuietAction::Pin),
        _ => None,
    }
}

impl CompositorHandler for WaylandShell {
    fn scale_factor_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: i32,
    ) {
    }

    fn transform_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: wl_output::Transform,
    ) {
    }

    fn frame(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: u32,
    ) {
        self.present();
    }

    fn surface_enter(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: &wl_output::WlOutput,
    ) {
    }

    fn surface_leave(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: &wl_output::WlOutput,
    ) {
    }
}

impl OutputHandler for WaylandShell {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output_state
    }

    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}

    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}

    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
}

impl LayerShellHandler for WaylandShell {
    fn closed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &LayerSurface) {
        self.finish(WorkspaceOutcome::Region(RegionOutcome::Cancelled));
    }

    fn configure(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &LayerSurface,
        configure: LayerSurfaceConfigure,
        _: u32,
    ) {
        let (width, height) = configure.new_size;
        if width > 0 && height > 0 {
            self.surface_size = (width, height);
        }
        self.configured = true;
        self.present();
    }
}

impl SeatHandler for WaylandShell {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seat_state
    }

    fn new_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}

    fn new_capability(
        &mut self,
        _: &Connection,
        qh: &QueueHandle<Self>,
        seat: wl_seat::WlSeat,
        capability: Capability,
    ) {
        if capability == Capability::Keyboard && self.keyboard.is_none() {
            self.keyboard = Some(seat.get_keyboard(qh, ()));
        }
        if capability == Capability::Pointer && self.pointer.is_none() {
            self.pointer = self.seat_state.get_pointer(qh, &seat).ok();
        }
    }

    fn remove_capability(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: wl_seat::WlSeat,
        capability: Capability,
    ) {
        if capability == Capability::Keyboard {
            if let Some(keyboard) = self.keyboard.take() {
                keyboard.release();
            }
        }
        if capability == Capability::Pointer {
            if let Some(pointer) = self.pointer.take() {
                pointer.release();
            }
        }
    }

    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
}

impl PointerHandler for WaylandShell {
    fn pointer_frame(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_pointer::WlPointer,
        events: &[PointerEvent],
    ) {
        for event in events {
            if &event.surface != self.layer.wl_surface() {
                continue;
            }
            let point = self.to_frame(event.position);
            match event.kind {
                PointerEventKind::Enter { .. } => {
                    self.feed(InputEvent::PointerMove {
                        x: point.0,
                        y: point.1,
                    });
                }
                PointerEventKind::Leave { .. } => {}
                PointerEventKind::Motion { .. } => {
                    self.feed(InputEvent::PointerMove {
                        x: point.0,
                        y: point.1,
                    });
                }
                PointerEventKind::Press { button, .. } => match button {
                    0x110 => self.feed(InputEvent::LeftDown {
                        x: point.0,
                        y: point.1,
                    }),
                    0x111 => self.feed(InputEvent::RightDown {
                        x: point.0,
                        y: point.1,
                    }),
                    _ => {}
                },
                PointerEventKind::Release { button, .. } => {
                    if button == 0x110 {
                        self.feed(InputEvent::LeftUp {
                            x: point.0,
                            y: point.1,
                        });
                    }
                }
                PointerEventKind::Axis { vertical, .. } => {
                    let delta = if vertical.value120 != 0 {
                        -vertical.value120.signum()
                    } else if vertical.absolute.abs() > 0.01 {
                        -vertical.absolute.signum() as i32
                    } else {
                        0
                    };
                    if delta != 0 {
                        self.feed(InputEvent::Wheel { delta });
                    }
                }
            }
        }
    }
}

impl Dispatch<wl_keyboard::WlKeyboard, ()> for WaylandShell {
    fn event(
        state: &mut Self,
        _: &wl_keyboard::WlKeyboard,
        event: wl_keyboard::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_keyboard::Event::Key { key, state: key_state, .. } => {
                if let WEnum::Value(key_state) = key_state {
                    state.on_keycode(key, key_state == wl_keyboard::KeyState::Pressed);
                }
            }
            wl_keyboard::Event::Modifiers {
                mods_depressed, ..
            } => {
                state.shift = mods_depressed & 1 != 0;
                state.ctrl = mods_depressed & 4 != 0;
            }
            wl_keyboard::Event::Leave { .. } => {
                state.finish(WorkspaceOutcome::Region(RegionOutcome::Cancelled));
            }
            _ => {}
        }
    }
}

impl ShmHandler for WaylandShell {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

impl ProvidesRegistryState for WaylandShell {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry_state
    }

    registry_handlers![OutputState, SeatState];
}

delegate_compositor!(WaylandShell);
delegate_output!(WaylandShell);
delegate_shm!(WaylandShell);
delegate_seat!(WaylandShell);
delegate_pointer!(WaylandShell);
delegate_layer!(WaylandShell);
delegate_registry!(WaylandShell);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn evdev_keycodes_cover_selection_and_annotation_shortcuts() {
        assert_eq!(
            crate::capture::selection::logical_key_from_evdev(1),
            Some(LogicalKey::Escape)
        );
        assert_eq!(
            crate::capture::selection::logical_key_from_evdev(28),
            Some(LogicalKey::Enter)
        );
        assert_eq!(
            crate::capture::selection::logical_key_from_evdev(30),
            Some(LogicalKey::Tool(crate::capture::selection::AnnotationTool::Arrow))
        );
        assert!(crate::capture::selection::logical_key_from_evdev(0).is_none());
    }

    #[test]
    fn surface_positions_scale_back_to_frame_pixels() {
        let frame = (100u32, 50u32);
        assert_eq!(scale_position_to_frame((0.0, 0.0), (200, 100), frame), (0, 0));
        assert_eq!(
            scale_position_to_frame((100.0, 50.0), (200, 100), frame),
            (50, 25)
        );
        // 右/下边界与超出 surface 的位置都钳进帧内。
        assert_eq!(
            scale_position_to_frame((199.0, 99.0), (200, 100), frame),
            (99, 49)
        );
        assert_eq!(
            scale_position_to_frame((-5.0, 200.0), (200, 100), frame),
            (0, 49)
        );
        // 未配置 surface 时返回原点,不产生除零。
        assert_eq!(scale_position_to_frame((10.0, 10.0), (0, 0), frame), (0, 0));
    }
}
