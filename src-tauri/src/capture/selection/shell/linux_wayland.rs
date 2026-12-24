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
        protocols::wp::text_input::zv3::client::{
            zwp_text_input_manager_v3::ZwpTextInputManagerV3,
            zwp_text_input_v3::{ContentHint, ContentPurpose, Event as TextInputEvent, ZwpTextInputV3},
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
    shm::{
        slot::{Buffer, SlotPool},
        Shm, ShmHandler,
    },
};

use crate::capture::buffer::Frame;
use crate::capture::error::CaptureError;
use crate::capture::geometry::MonitorGeom;
use crate::capture::scroll::CaptureAxis;
use crate::capture::selection::composer::{self, Composer};
use crate::capture::selection::{
    AnnotationOptions, EngineOutcome, FeatureFlags, InputEvent, LogicalKey, Scene,
    SelectionAction, SelectionEngine, WorkspaceRequest,
};
use crate::capture::session::QuietAction;

use super::{window_capture_request, RegionOutcome, ShellHooks, WorkspaceOutcome};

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

/// 冻结帧物理像素矩形 → surface 局部坐标（供 `zwp_text_input_v3.set_cursor_rectangle` 定位候选框）。
fn frame_rect_to_surface(
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    frame: (u32, u32),
    surface: (u32, u32),
) -> (i32, i32, i32, i32) {
    let (fw, fh) = frame;
    let (sw, sh) = surface;
    if fw == 0 || fh == 0 || sw == 0 || sh == 0 {
        return (0, 0, 1, 1);
    }
    let sx = (f64::from(x.max(0)) / f64::from(fw) * f64::from(sw)).round() as i32;
    let sy = (f64::from(y.max(0)) / f64::from(fh) * f64::from(sh)).round() as i32;
    let sw_rect = ((f64::from(w.max(1)) / f64::from(fw) * f64::from(sw)).round() as i32).max(1);
    let sh_rect = ((f64::from(h.max(1)) / f64::from(fh) * f64::from(sh)).round() as i32).max(1);
    (
        sx.clamp(0, sw as i32 - 1),
        sy.clamp(0, sh as i32 - 1),
        sw_rect,
        sh_rect,
    )
}

/// evdev Ctrl 组合快捷键映射（与 Windows/macOS/X11 壳保持一致）。
fn evdev_ctrl_shortcut(key: u32, shift: bool) -> Option<LogicalKey> {
    match key {
        44 => Some(if shift {
            LogicalKey::Redo
        } else {
            LogicalKey::Undo
        }),
        21 => Some(LogicalKey::Redo),
        37 => Some(LogicalKey::WindowPicker),
        46 => Some(LogicalKey::CopyAction),
        31 => Some(LogicalKey::SaveAction),
        47 => Some(LogicalKey::PasteAction),
        _ => None,
    }
}

/// Wayland `zwp_text_input_v3` 同步动作（由纯状态机派生，方便单测覆盖）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WaylandTextInputSync {
    None,
    Enable {
        cursor_rect: Option<(i32, i32, i32, i32)>,
    },
    UpdateCursor {
        cursor_rect: Option<(i32, i32, i32, i32)>,
    },
    Disable,
}

/// Wayland `zwp_text_input_v3` 协议状态机（R8）：跟踪焦点、双缓冲 preedit/commit
/// 与 `accepts_text_input()` 门控。合成器不支持该协议时静默回退 `evdev_text`。
#[derive(Debug, Default, PartialEq, Eq)]
struct WaylandTextInputState {
    focused: bool,
    enabled: bool,
    last_cursor_rect: Option<(i32, i32, i32, i32)>,
    pending_commit: Option<String>,
    pending_preedit: Option<String>,
}

impl WaylandTextInputState {
    fn on_enter(&mut self) {
        self.focused = true;
        self.enabled = false;
        self.last_cursor_rect = None;
    }

    /// 焦点离开 surface 时复位状态；返回 true 表示需要发送 `disable() + commit()`。
    fn on_leave(&mut self) -> bool {
        let was_enabled = self.enabled;
        self.focused = false;
        self.enabled = false;
        self.last_cursor_rect = None;
        self.pending_commit = None;
        self.pending_preedit = None;
        was_enabled
    }

    fn on_preedit(&mut self, text: Option<String>) {
        self.pending_preedit = Some(text.unwrap_or_default());
    }

    fn on_commit(&mut self, text: Option<String>) {
        self.pending_commit = text.filter(|s| !s.is_empty());
    }

    /// 按 `zwp_text_input_v3.done` 语义将双缓冲事件转为引擎 `InputEvent`。
    fn on_done(&mut self) -> Vec<InputEvent> {
        let commit = self.pending_commit.take();
        let preedit = self.pending_preedit.take();
        if !self.focused {
            return Vec::new();
        }
        let mut events = Vec::new();
        if let Some(text) = commit {
            events.push(InputEvent::Text(text));
        }
        if let Some(pre) = preedit {
            events.push(InputEvent::Composition(pre));
        } else if events.is_empty() {
            events.push(InputEvent::Composition(String::new()));
        }
        events
    }

    /// 依 `accepts_text_input` 与光标矩形推导下一步 Wayland 协议提交动作。
    fn plan_sync(
        &mut self,
        accepts_text_input: bool,
        cursor_rect: Option<(i32, i32, i32, i32)>,
    ) -> WaylandTextInputSync {
        if !self.focused {
            return WaylandTextInputSync::None;
        }
        if accepts_text_input {
            if !self.enabled {
                self.enabled = true;
                self.last_cursor_rect = cursor_rect;
                return WaylandTextInputSync::Enable { cursor_rect };
            }
            if cursor_rect != self.last_cursor_rect {
                self.last_cursor_rect = cursor_rect;
                return WaylandTextInputSync::UpdateCursor { cursor_rect };
            }
            WaylandTextInputSync::None
        } else if self.enabled {
            self.enabled = false;
            self.last_cursor_rect = None;
            WaylandTextInputSync::Disable
        } else {
            WaylandTextInputSync::None
        }
    }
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
    // R8: 可选绑定 zwp_text_input_manager_v3 支持中文 IME；合成器不支持时静默回退 evdev_text。
    let text_input_manager = globals
        .bind::<ZwpTextInputManagerV3, _, _>(&qh, 1..=1, ())
        .ok();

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
        present_bgra: Vec::new(),
        present_surface_size: (0, 0),
        shm_buffer: None,
        force_full_present: true,
        last_scene: None,
        frame_size: (frame_w, frame_h),
        surface_size: (frame_w, frame_h),
        configured: false,
        finished: None,
        hooks,
        keyboard: None,
        pointer: None,
        text_input_manager,
        text_input: None,
        text_input_state: WaylandTextInputState::default(),
        shift: false,
        ctrl: false,
        alt: false,
        signal,
    };

    let run = event_loop.run(None, &mut state, |state| {
        if state.finished.is_some() {
            state.signal.stop();
        }
    });
    if let Some(text_input) = state.text_input.take() {
        text_input.destroy();
    }
    if let Some(manager) = state.text_input_manager.take() {
        manager.destroy();
    }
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
    present_bgra: Vec<u8>,
    present_surface_size: (u32, u32),
    shm_buffer: Option<Buffer>,
    force_full_present: bool,
    last_scene: Option<Scene>,
    frame_size: (u32, u32),
    surface_size: (u32, u32),
    configured: bool,
    finished: Option<WorkspaceOutcome>,
    hooks: ShellHooks,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    pointer: Option<wl_pointer::WlPointer>,
    text_input_manager: Option<ZwpTextInputManagerV3>,
    text_input: Option<ZwpTextInputV3>,
    text_input_state: WaylandTextInputState,
    shift: bool,
    ctrl: bool,
    alt: bool,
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
        let Some(expected_bgra) = (sw as usize)
            .checked_mul(sh as usize)
            .and_then(|pixels| pixels.checked_mul(4))
        else {
            return;
        };

        if self.present_surface_size != (sw, sh) || self.present_bgra.len() != expected_bgra {
            self.present_bgra.resize(expected_bgra, 0);
            self.present_surface_size = (sw, sh);
            self.shm_buffer = None;
            self.force_full_present = true;
        }

        let scene = self.engine.scene();
        let overlay = self.engine.annotation_overlay();
        let frame_dirty = if let Some(window_overlay) = self.engine.window_overlay() {
            self.composer.compose_into_dirty_window(
                &scene,
                &window_overlay,
                &mut self.scratch,
                self.last_scene.as_ref(),
            )
        } else {
            self.composer.compose_into_dirty(
                &scene,
                &overlay,
                &mut self.scratch,
                self.last_scene.as_ref(),
            )
        };
        self.last_scene = Some(scene);

        let surface_dirty = composer::plan_surface_dirty_rect(
            frame_dirty,
            self.frame_size,
            (sw, sh),
            self.force_full_present,
        );
        if surface_dirty.is_empty() {
            return;
        }

        composer::pack_rgba_to_argb8888_rect(
            &self.scratch,
            self.frame_size,
            &mut self.present_bgra,
            (sw, sh),
            surface_dirty,
        );

        let stride = sw as i32 * 4;
        // R9: 优先复用已由合成器释放的上一帧 wl_shm 缓冲（仅复制脏矩形像素）；
        // 缓冲仍在被合成器占用时向 SlotPool 申请新缓冲并写入完整持久化 BGRA 帧。
        let reused = if self.force_full_present {
            false
        } else if let Some(canvas) = self
            .shm_buffer
            .as_ref()
            .and_then(|buffer| buffer.canvas(&mut self.pool))
        {
            composer::copy_surface_rect(&self.present_bgra, canvas, (sw, sh), surface_dirty);
            true
        } else {
            false
        };

        if reused {
            let Some(buffer) = self.shm_buffer.as_ref() else {
                return;
            };
            if buffer.attach_to(self.layer.wl_surface()).is_err() {
                self.shm_buffer = None;
                self.force_full_present = true;
                return;
            }
        } else {
            let (buffer, canvas) = match self.pool.create_buffer(
                sw as i32,
                sh as i32,
                stride,
                wl_shm::Format::Argb8888,
            ) {
                Ok(buffer) => buffer,
                Err(_) => {
                    self.shm_buffer = None;
                    self.force_full_present = true;
                    return;
                }
            };
            if canvas.len() < expected_bgra {
                self.shm_buffer = None;
                self.force_full_present = true;
                return;
            }
            canvas[..expected_bgra].copy_from_slice(&self.present_bgra);
            if buffer.attach_to(self.layer.wl_surface()).is_err() {
                self.shm_buffer = None;
                self.force_full_present = true;
                return;
            }
            self.shm_buffer = Some(buffer);
        }

        self.force_full_present = false;
        self.layer.wl_surface().damage_buffer(
            surface_dirty.x,
            surface_dirty.y,
            surface_dirty.width,
            surface_dirty.height,
        );
        self.layer.commit();
    }

    fn publish_notice(&mut self) {
        while let Some(message) = self.engine.take_notice() {
            (self.hooks.notify)(&message);
        }
    }

    fn sync_text_input(&mut self) {
        let accepts = self.engine.accepts_text_input();
        let cursor_rect = accepts.then(|| {
            let (x, y) = self.engine.text_caret().unwrap_or((0, 0));
            let h = self.engine.active_text_line_height().ceil().max(1.0) as i32;
            frame_rect_to_surface(x, y, 1, h, self.frame_size, self.surface_size)
        });
        let action = self.text_input_state.plan_sync(accepts, cursor_rect);
        let Some(text_input) = self.text_input.as_ref() else {
            return;
        };
        match action {
            WaylandTextInputSync::None => {}
            WaylandTextInputSync::Enable { cursor_rect } => {
                text_input.enable();
                text_input.set_content_type(ContentHint::None, ContentPurpose::Normal);
                if let Some((x, y, w, h)) = cursor_rect {
                    text_input.set_cursor_rectangle(x, y, w, h);
                }
                text_input.commit();
            }
            WaylandTextInputSync::UpdateCursor { cursor_rect } => {
                if let Some((x, y, w, h)) = cursor_rect {
                    text_input.set_cursor_rectangle(x, y, w, h);
                    text_input.commit();
                }
            }
            WaylandTextInputSync::Disable => {
                text_input.disable();
                text_input.commit();
            }
        }
    }

    fn feed(&mut self, event: InputEvent) {
        if matches!(
            event,
            InputEvent::Key {
                key: LogicalKey::PasteAction,
                ..
            }
        ) && self.engine.accepts_text_input()
        {
            let composing = self
                .engine
                .preedit_text()
                .is_some_and(|preedit| !preedit.is_empty());
            if !composing {
                if let Some(text) = (self.hooks.read_clipboard_text)() {
                    if !text.is_empty() {
                        self.feed(InputEvent::Text(text));
                    }
                }
            }
            return;
        }
        let outcome = self.engine.handle_event(event);
        self.publish_notice();
        if let Some(enabled) = self.engine.take_window_shadow_change() {
            (self.hooks.set_window_shadow)(enabled);
        }
        if self.engine.take_pending_windows_load() {
            let windows = (self.hooks.load_windows)();
            self.engine.set_workspace_windows(windows);
        }
        self.sync_text_input();
        match outcome {
            EngineOutcome::Redraw => self.present(),
            EngineOutcome::WindowSelected(index) => {
                if let Some(request) = window_capture_request(&mut self.engine, index) {
                    self.finish(WorkspaceOutcome::Window(request));
                }
            }
            EngineOutcome::Cancelled => {
                self.finish(WorkspaceOutcome::Region(RegionOutcome::Cancelled));
            }
            EngineOutcome::Confirmed(rect) => {
                self.finish(WorkspaceOutcome::Region(RegionOutcome::Preview(
                    rect,
                    self.engine.annotations().to_vec(),
                )));
            }
            EngineOutcome::Action(action) => self.dispatch_action(action),
        }
    }

    fn dispatch_action(&mut self, action: SelectionAction) {
        match action {
            SelectionAction::Annotate => {
                if let Some(outcome) = annotate_outcome(&self.engine) {
                    self.finish(WorkspaceOutcome::Region(outcome));
                }
            }
            SelectionAction::Cancel => {
                self.finish(WorkspaceOutcome::Region(RegionOutcome::Cancelled));
            }
            SelectionAction::CopyColor => {
                let cursor = self.engine.cursor();
                if self.engine.ruler_active() {
                    if let Some(readout) = self.composer.ruler_readout(
                        cursor,
                        self.engine.ruler_line(),
                        self.engine.scale(),
                    ) {
                        (self.hooks.copy_color)(&readout, &readout);
                    }
                    return;
                }
                let pixel = self.composer.sample(cursor.0, cursor.1);
                let formatted = composer::format_color(pixel, self.engine.color_format());
                (self.hooks.copy_color)(&formatted, &formatted);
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
                    self.finish(WorkspaceOutcome::Region(outcome));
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

    fn sync_modifiers(&mut self) {
        self.feed(InputEvent::ModifiersChanged {
            shift: self.shift,
            ctrl: self.ctrl,
            alt: self.alt,
        });
    }

    fn on_keycode(&mut self, key: u32, pressed: bool) {
        if key == 42 || key == 54 {
            self.shift = pressed;
            self.sync_modifiers();
            return;
        }
        if key == 29 || key == 97 {
            self.ctrl = pressed;
            self.sync_modifiers();
            return;
        }
        if key == 56 || key == 100 {
            self.alt = pressed;
            self.sync_modifiers();
            return;
        }
        if !pressed {
            return;
        }
        if self.ctrl {
            if let Some(shortcut) = evdev_ctrl_shortcut(key, self.shift) {
                self.feed(InputEvent::Key {
                    key: shortcut,
                    shift: self.shift,
                });
                return;
            }
        }
        if self.engine.accepts_text_input() {
            if self.ctrl || self.alt {
                return;
            }
            let composing = self
                .engine
                .preedit_text()
                .is_some_and(|preedit| !preedit.is_empty());
            if composing {
                if key == 1 {
                    self.feed(InputEvent::Key {
                        key: LogicalKey::Escape,
                        shift: self.shift,
                    });
                }
                return;
            }
            if let Some(ch) = crate::capture::selection::evdev_text(key, self.shift) {
                self.feed(InputEvent::Text(ch.to_string()));
                return;
            }
            if let Some(mapped) = crate::capture::selection::logical_key_from_evdev(key) {
                if matches!(
                    mapped,
                    LogicalKey::Escape
                        | LogicalKey::Enter
                        | LogicalKey::Delete
                        | LogicalKey::Home
                        | LogicalKey::End
                        | LogicalKey::ArrowUp
                        | LogicalKey::ArrowDown
                        | LogicalKey::ArrowLeft
                        | LogicalKey::ArrowRight
                        | LogicalKey::Tab
                ) {
                    self.feed(InputEvent::Key {
                        key: mapped,
                        shift: self.shift,
                    });
                }
            }
            return;
        }
        let Some(mapped) = crate::capture::selection::logical_key_from_evdev(key) else {
            return;
        };
        if (self.ctrl || self.alt)
            && matches!(
                mapped,
                LogicalKey::Tool(_)
                    | LogicalKey::Mode(_)
                    | LogicalKey::CopyColor
                    | LogicalKey::CycleColorFormat
                    | LogicalKey::ToggleRuler
                    | LogicalKey::ToggleEyedropper
                    | LogicalKey::HistoryPrev
                    | LogicalKey::HistoryNext
                    | LogicalKey::Space
            )
        {
            return;
        }
        self.feed(InputEvent::Key {
            key: mapped,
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
        SelectionAction::QuickSave => Some(QuietAction::QuickSave),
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
        if width > 0 && height > 0 && self.surface_size != (width, height) {
            self.surface_size = (width, height);
            self.force_full_present = true;
            self.shm_buffer = None;
        }
        self.configured = true;
        self.present();
    }
}

impl SeatHandler for WaylandShell {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seat_state
    }

    fn new_seat(&mut self, _: &Connection, qh: &QueueHandle<Self>, seat: wl_seat::WlSeat) {
        if self.text_input.is_none() {
            if let Some(manager) = self.text_input_manager.as_ref() {
                self.text_input = Some(manager.get_text_input(&seat, qh, ()));
            }
        }
    }

    fn new_capability(
        &mut self,
        _: &Connection,
        qh: &QueueHandle<Self>,
        seat: wl_seat::WlSeat,
        capability: Capability,
    ) {
        if capability == Capability::Keyboard && self.keyboard.is_none() {
            self.keyboard = Some(seat.get_keyboard(qh, ()));
            if self.text_input.is_none() {
                if let Some(manager) = self.text_input_manager.as_ref() {
                    self.text_input = Some(manager.get_text_input(&seat, qh, ()));
                }
            }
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

    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {
        if let Some(text_input) = self.text_input.take() {
            text_input.destroy();
        }
        self.text_input_state.on_leave();
    }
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
                state.alt = mods_depressed & 8 != 0;
                state.sync_modifiers();
            }
            wl_keyboard::Event::Leave { .. } => {
                state.finish(WorkspaceOutcome::Region(RegionOutcome::Cancelled));
            }
            _ => {}
        }
    }
}

impl Dispatch<ZwpTextInputManagerV3, ()> for WaylandShell {
    fn event(
        _: &mut Self,
        _: &ZwpTextInputManagerV3,
        _: <ZwpTextInputManagerV3 as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ZwpTextInputV3, ()> for WaylandShell {
    fn event(
        state: &mut Self,
        text_input: &ZwpTextInputV3,
        event: <ZwpTextInputV3 as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            TextInputEvent::Enter { surface } => {
                if &surface == state.layer.wl_surface() {
                    state.text_input_state.on_enter();
                    state.sync_text_input();
                }
            }
            TextInputEvent::Leave { surface } => {
                if &surface == state.layer.wl_surface() {
                    if state.text_input_state.on_leave() {
                        text_input.disable();
                        text_input.commit();
                    }
                    if state
                        .engine
                        .preedit_text()
                        .is_some_and(|preedit| !preedit.is_empty())
                    {
                        state.feed(InputEvent::Composition(String::new()));
                    }
                }
            }
            TextInputEvent::PreeditString { text, .. } => {
                state.text_input_state.on_preedit(text);
            }
            TextInputEvent::CommitString { text } => {
                state.text_input_state.on_commit(text);
            }
            TextInputEvent::Done { .. } => {
                for ev in state.text_input_state.on_done() {
                    state.feed(ev);
                }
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
            crate::capture::selection::logical_key_from_evdev(15),
            Some(LogicalKey::Tab)
        );
        assert_eq!(
            crate::capture::selection::logical_key_from_evdev(28),
            Some(LogicalKey::Enter)
        );
        assert_eq!(
            crate::capture::selection::logical_key_from_evdev(57),
            Some(LogicalKey::Space)
        );
        assert_eq!(
            crate::capture::selection::logical_key_from_evdev(30),
            Some(LogicalKey::Tool(crate::capture::selection::AnnotationTool::Arrow))
        );
        assert_eq!(
            crate::capture::selection::logical_key_from_evdev(33),
            Some(LogicalKey::CycleColorFormat)
        );
        assert_eq!(
            crate::capture::selection::logical_key_from_evdev(102),
            Some(LogicalKey::Home)
        );
        assert_eq!(
            crate::capture::selection::logical_key_from_evdev(107),
            Some(LogicalKey::End)
        );
        assert!(crate::capture::selection::logical_key_from_evdev(0).is_none());
        assert_eq!(evdev_ctrl_shortcut(37, false), Some(LogicalKey::WindowPicker));
        assert_eq!(evdev_ctrl_shortcut(46, false), Some(LogicalKey::CopyAction));
        assert_eq!(evdev_ctrl_shortcut(31, false), Some(LogicalKey::SaveAction));
        assert_eq!(evdev_ctrl_shortcut(47, false), Some(LogicalKey::PasteAction));
        assert_eq!(evdev_ctrl_shortcut(44, false), Some(LogicalKey::Undo));
        assert_eq!(evdev_ctrl_shortcut(44, true), Some(LogicalKey::Redo));
        assert_eq!(evdev_ctrl_shortcut(21, false), Some(LogicalKey::Redo));
        assert_eq!(evdev_ctrl_shortcut(30, false), None);
    }

    #[test]
    fn wayland_text_input_state_transitions_and_double_buffer_events() {
        let mut ti = WaylandTextInputState::default();
        // 未进入 surface 前不下发 enable/disable。
        assert_eq!(ti.plan_sync(true, Some((10, 20, 1, 16))), WaylandTextInputSync::None);

        ti.on_enter();
        assert_eq!(
            ti.plan_sync(true, Some((10, 20, 1, 16))),
            WaylandTextInputSync::Enable {
                cursor_rect: Some((10, 20, 1, 16)),
            }
        );
        // 光标未动时不重复提交。
        assert_eq!(ti.plan_sync(true, Some((10, 20, 1, 16))), WaylandTextInputSync::None);
        // 光标移动触发 UpdateCursor。
        assert_eq!(
            ti.plan_sync(true, Some((24, 20, 1, 16))),
            WaylandTextInputSync::UpdateCursor {
                cursor_rect: Some((24, 20, 1, 16)),
            }
        );

        // PreeditString + Done -> Composition("nihao")
        ti.on_preedit(Some("nihao".into()));
        assert_eq!(ti.on_done(), vec![InputEvent::Composition("nihao".into())]);

        // CommitString + Done -> 仅 Text("你好")，不误发额外空组合事件。
        ti.on_commit(Some("你好".into()));
        assert_eq!(ti.on_done(), vec![InputEvent::Text("你好".into())]);

        // 同一 Done 批次内先 PreeditString 后 CommitString（连续拼音分段上屏并保留剩余音节）：
        // 双缓冲字段互相独立，均在 done 中按先提交后更新组合的顺序输出。
        ti.on_preedit(Some("hao".into()));
        ti.on_commit(Some("你".into()));
        assert_eq!(
            ti.on_done(),
            vec![
                InputEvent::Text("你".into()),
                InputEvent::Composition("hao".into()),
            ]
        );

        // 同一 Done 批次内先 CommitString 后 PreeditString：语义一致。
        ti.on_commit(Some("好".into()));
        ti.on_preedit(Some("ma".into()));
        assert_eq!(
            ti.on_done(),
            vec![
                InputEvent::Text("好".into()),
                InputEvent::Composition("ma".into()),
            ]
        );

        // 空 Done 批次（合成器取消预编辑）-> 发出空组合以清空旧 preedit。
        assert_eq!(ti.on_done(), vec![InputEvent::Composition(String::new())]);

        // 退出文本输入态 -> Disable
        assert_eq!(ti.plan_sync(false, None), WaylandTextInputSync::Disable);
        assert_eq!(ti.plan_sync(false, None), WaylandTextInputSync::None);

        // 重新启用并离开 surface -> on_leave 返回 true 提示发送 disable。
        assert_eq!(
            ti.plan_sync(true, Some((8, 8, 1, 16))),
            WaylandTextInputSync::Enable {
                cursor_rect: Some((8, 8, 1, 16)),
            }
        );
        assert!(ti.on_leave());
        assert!(!ti.on_leave());
    }

    #[test]
    fn frame_cursor_rect_scales_back_to_surface_coordinates() {
        assert_eq!(
            frame_rect_to_surface(200, 100, 2, 40, (400, 200), (200, 100)),
            (100, 50, 1, 20)
        );
        assert_eq!(frame_rect_to_surface(10, 10, 1, 10, (0, 0), (100, 100)), (0, 0, 1, 1));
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
