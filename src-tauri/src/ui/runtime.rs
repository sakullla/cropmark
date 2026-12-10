//! 原生应用主线程事件循环。
//!
//! 一个 `winit` 事件循环驱动多个普通窗口；每个窗口拥有独立的 egui 上下文与
//! wgpu surface，但共享同一个 adapter/device/queue。关闭/唤出由
//! [`WindowManager`] 决定，后台线程通过 [`MainThreadDispatch`] 投递命令。

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::sync::Arc;
use std::time::{Duration, Instant};

use egui::ViewportId;
use winit::application::ApplicationHandler;
use winit::dpi::{LogicalPosition, LogicalSize, PhysicalSize};
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::window::{Window, WindowId, WindowLevel};

use crate::events::AppEvent;
use crate::hotkeys::{self, HotkeyTarget};
use crate::i18n;
use crate::system::menu::{self, MenuCommand, MenuMonitor, MenuState};
use crate::tray;

use super::dispatch::{MainThreadDispatch, NativeEvent, NativeUi, UiCommand, UiDispatcher};
use super::history::HistoryCommand;
use super::manager::{CloseAction, OpenAction, WindowManager};
use super::settings::SettingsCommand;
use super::theme::{Theme, ThemeMode};
use super::toast::{work_area, TOAST_MARGIN};
use super::views::{self, ViewRequest, WindowView};
use super::window::WindowKey;

pub const USAGE: &str = "\
cropmark-native — Cropmark 原生窗口骨架

用法:
  cropmark-native [--window <label>]... [--demo] [--no-windows] [--exit-when-empty]

选项:
  --window <label>      打开指定窗口，可重复：settings、preview、history、guide、
                        scroll、record-control、record-overlay、toast、
                        capture-delay、capture-error、pin-<n>
  --demo                打开设置、历史与使用帮助三个窗口
  --no-windows          启动后不创建窗口（托盘常驻语义）
  --exit-when-empty     最后一个窗口关闭后退出，便于自动化/手工验收
  -h, --help            显示本帮助
";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeOptions {
    /// 启动时依次创建（或唤出）的窗口。
    pub initial_windows: Vec<WindowKey>,
    /// 最后一个窗口销毁后退出；正式常驻应用保持 false。
    pub exit_when_empty: bool,
}

impl Default for NativeOptions {
    fn default() -> Self {
        Self {
            initial_windows: vec![WindowKey::Settings],
            exit_when_empty: false,
        }
    }
}

impl NativeOptions {
    pub fn from_args<I: IntoIterator<Item = String>>(args: I) -> Result<Self, String> {
        let mut options = Self::default();
        let mut args = args.into_iter();
        while let Some(argument) = args.next() {
            match argument.as_str() {
                "--demo" => {
                    options.initial_windows =
                        vec![WindowKey::Settings, WindowKey::History, WindowKey::Guide];
                }
                "--no-windows" => options.initial_windows.clear(),
                "--exit-when-empty" => options.exit_when_empty = true,
                "--window" | "-w" => {
                    let label = args
                        .next()
                        .ok_or_else(|| "`--window` 需要一个 label".to_owned())?;
                    let key = WindowKey::from_label(&label).ok_or_else(|| {
                        format!("未知窗口 label `{label}`；可用值见 `cropmark-native --help`")
                    })?;
                    if !options.initial_windows.contains(&key) {
                        options.initial_windows.push(key);
                    }
                }
                other => return Err(format!("未知参数 `{other}`；使用 `--help` 查看用法")),
            }
        }
        Ok(options)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeError(pub String);

impl fmt::Display for NativeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for NativeError {}

/// 窗口释放方式。抓取隐藏与用户真实关闭必须走不同路径：隐藏保留窗口与
/// 视图状态，只有关闭才按 `WindowSpec` 销毁。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WindowDisposal {
    Hide,
    Destroy,
}

/// 抓取前后隐藏产品窗：始终隐藏复用，不因窗口规格的 `Destroy` 而销毁。
fn disposal_for_capture_hide(_key: WindowKey) -> WindowDisposal {
    WindowDisposal::Hide
}

/// 首次引导只在用户真实关闭帮助窗时算完成；抓取隐藏/取消不写状态。
fn disposal_finishes_onboarding(disposal: WindowDisposal, key: WindowKey) -> bool {
    disposal == WindowDisposal::Destroy && key == WindowKey::Guide
}

/// 启动阶段要打开的窗口与托盘降级反馈。
///
/// 托盘不可用（典型为 Linux 没有 StatusNotifierWatcher）时即使传了
/// `--no-windows` 也不能静默常驻：进程既没有托盘也没有窗口，用户既看不到
/// 状态也没有退出入口。此时必须像 legacy setup 一样打开设置（无托盘提示
/// 与退出入口）并显示一次 toast。`--no-windows` 只在托盘可用时压掉窗口。
#[derive(Debug, Clone, PartialEq, Eq)]
struct StartupPlan {
    /// 依次打开/唤出的窗口；托盘不可用时设置排在最前。
    windows: Vec<WindowKey>,
    /// 是否显示托盘不可用的可见通知（不只是一条日志）。
    tray_feedback: bool,
}

fn startup_plan(tray_available: bool, initial_windows: &[WindowKey]) -> StartupPlan {
    let mut windows = Vec::new();
    if !tray_available {
        windows.push(WindowKey::Settings);
    }
    for key in initial_windows {
        if !windows.contains(key) {
            windows.push(*key);
        }
    }
    StartupPlan {
        windows,
        tray_feedback: !tray_available,
    }
}

impl From<winit::error::EventLoopError> for NativeError {
    fn from(error: winit::error::EventLoopError) -> Self {
        Self(format!("winit event loop: {error}"))
    }
}

/// 原生入口：加载设置、安装 AppCtx/UiHost 并运行主线程事件循环。
pub fn run(options: NativeOptions) -> Result<(), NativeError> {
    let paths = crate::paths::AppPaths::platform();
    // settings-guide 发现：native 入口必须自己安装日志/崩溃记录，不能只依赖
    // legacy Tauri setup。日志目录与 legacy 相同，升级后能继续找到旧记录。
    crate::logging::install_native(&paths.log_dir);
    let stored = crate::settings::load_from_path(&paths.settings_file()).sanitized();
    crate::i18n::set_language(crate::i18n::resolve_setting(&stored.language));

    let event_loop = EventLoop::<NativeEvent>::with_user_event().build()?;
    event_loop.set_control_flow(ControlFlow::Wait);
    let proxy = event_loop.create_proxy();
    let dispatcher = Arc::new(MainThreadDispatch::new(proxy.clone()));
    let context = crate::context::install(paths, stored.clone());
    let _ = crate::context::set_ui(Box::new(NativeUi::new(dispatcher.clone())));

    // 托盘/Dock 动作统一回到主线程；菜单事件来源不同，命令模型相同。
    let menu_proxy = proxy.clone();
    menu::install_handler(Arc::new(move |command| {
        let _ = menu_proxy.send_event(NativeEvent::Menu(command));
    }));

    // R1:单实例闸门先于任何窗口/热键创建。已有实例时转发后直接退出。
    let launch_dispatch = dispatcher.clone();
    let handler = crate::single_instance::settings_handler(move || {
        let _ = launch_dispatch.dispatch(UiCommand::Open(WindowKey::Settings));
    });
    let _primary =
        match crate::single_instance::acquire(crate::single_instance::INSTANCE_ID, handler) {
            Ok(crate::single_instance::Acquire::Primary(primary)) => Some(primary),
            Ok(crate::single_instance::Acquire::Forwarded) => return Ok(()),
            Err(error) => {
                log::warn!("single instance unavailable: {error}");
                None
            }
        };

    // 后台事件总线 → winit 用户事件。线程在事件循环退出后因发送失败自然结束。
    let events = context.events.subscribe();
    let event_proxy = proxy.clone();
    std::thread::Builder::new()
        .name("cropmark-ui-events".into())
        .spawn(move || {
            while let Ok(event) = events.recv() {
                if event_proxy
                    .send_event(NativeEvent::Command(UiCommand::Event(event)))
                    .is_err()
                {
                    break;
                }
            }
        })
        .map_err(|error| NativeError(format!("启动 UI 事件转发线程失败: {error}")))?;

    let mut application = NativeApp::new(proxy, stored, options);
    event_loop.run_app(&mut application)?;
    // 守卫在这里才析构：进程存活期间始终持有单实例锁。
    let _ = _primary;
    Ok(())
}

struct NativeApp {
    proxy: EventLoopProxy<NativeEvent>,
    manager: WindowManager,
    renderers: BTreeMap<WindowKey, WindowRenderer>,
    views: BTreeMap<WindowKey, WindowView>,
    window_keys: HashMap<WindowId, WindowKey>,
    repaint_deadlines: BTreeMap<WindowKey, Instant>,
    gpu: Option<GpuShared>,
    fonts: egui::FontDefinitions,
    settings: crate::settings::StoredSettings,
    theme: Theme,
    system_dark: bool,
    options: NativeOptions,
    resumed: bool,
    tray: Option<tray::NativeTray>,
    next_monitor_check: Instant,
    monitor_signature: String,
}

impl NativeApp {
    fn new(
        proxy: EventLoopProxy<NativeEvent>,
        settings: crate::settings::StoredSettings,
        options: NativeOptions,
    ) -> Self {
        let (fonts, report) = super::fonts::font_definitions();
        for warning in report.warnings {
            log::warn!("{warning}");
        }
        if report.bundled_cjk {
            log::info!("native UI fonts: Inter + bundled Noto Sans SC subset");
        }
        if let Some(path) = report.system_cjk.as_ref() {
            log::info!("native UI system CJK fallback: {}", path.display());
        }
        Self {
            proxy,
            manager: WindowManager::new(),
            renderers: BTreeMap::new(),
            views: BTreeMap::new(),
            window_keys: HashMap::new(),
            repaint_deadlines: BTreeMap::new(),
            gpu: None,
            fonts,
            theme: Theme::from_settings(&settings),
            settings,
            system_dark: false,
            options,
            resumed: false,
            tray: None,
            next_monitor_check: Instant::now(),
            monitor_signature: String::new(),
        }
    }

    /// 当前 native 菜单状态：设置快照 + winit 显示器 + 运行时标志。
    fn menu_state(&mut self, event_loop: &ActiveEventLoop) -> MenuState {
        let previous = menu::state();
        let mut state = MenuState::from_settings(&self.settings);
        let mut monitor_geoms = Vec::new();
        state.monitors = event_loop
            .available_monitors()
            .map(|monitor| {
                let position = monitor.position();
                let size = monitor.size();
                let name = monitor.name().unwrap_or_else(|| "display".to_string());
                monitor_geoms.push(crate::capture::geometry::MonitorGeom::from_physical(
                    name.clone(),
                    position.x,
                    position.y,
                    size.width,
                    size.height,
                    monitor.scale_factor(),
                ));
                MenuMonitor {
                    key: format!(
                        "{}|{}|{}|{}|{}",
                        name, position.x, position.y, size.width, size.height
                    ),
                    width: size.width,
                    height: size.height,
                }
            })
            .collect();
        crate::host::set_native_monitors(monitor_geoms);
        // 录屏/贴图穿透/更新状态在对应任务接入前保持最近一次记录。
        state.recording_active = previous.recording_active;
        state.click_through = previous.click_through;
        state.known_update = previous.known_update;
        menu::set_state(state.clone());
        state
    }

    fn install_tray(&mut self, event_loop: &ActiveEventLoop) {
        let state = self.menu_state(event_loop);
        self.monitor_signature = monitor_signature(&state);
        match tray::install_native_guarded(&state) {
            Ok(tray) => {
                log::info!("native tray installed");
                crate::context::mark_tray_available();
                self.tray = Some(tray);
            }
            Err(error) => self.report_tray_unavailable(error),
        }
    }

    /// 托盘安装或重建失败：进程上下文与设置窗口同步为无托盘状态，
    /// 不再只写日志。应用继续运行，热键与设置内的退出入口保持可用。
    fn report_tray_unavailable(&mut self, error: String) {
        log::warn!("native tray unavailable: {error}");
        crate::context::mark_tray_unavailable();
        if let Some(view) = self
            .views
            .get_mut(&WindowKey::Settings)
            .and_then(WindowView::settings)
        {
            view.set_tray_available(false);
        }
        self.request_redraw(WindowKey::Settings);
    }

    /// 设置窗口初次创建/重新创建时灌入运行时反馈（热键注册失败、无托盘）。
    /// 这些状态来自 [`crate::context`]，窗口晚于注册创建时也不会丢。
    fn seed_settings_feedback(&mut self) {
        let registration = crate::context::hotkey_registration();
        let tray_available = crate::context::tray_available();
        if let Some(view) = self
            .views
            .get_mut(&WindowKey::Settings)
            .and_then(WindowView::settings)
        {
            view.set_hotkey_errors(registration.hotkeys, registration.errors);
            view.set_tray_available(tray_available);
        }
    }

    /// 设置变化后只更新模型（显示器沿用上次结果），避免每次保存都查询显示器。
    fn refresh_tray_from_settings(&mut self) {
        let previous = menu::state();
        let mut state = MenuState::from_settings(&self.settings);
        state.monitors = previous.monitors;
        state.recording_active = previous.recording_active;
        state.click_through = previous.click_through;
        state.known_update = previous.known_update;
        menu::set_state(state.clone());
        let outcome = self.tray.as_ref().map(|tray| tray.refresh(&state));
        if let Some(Err(error)) = outcome {
            self.report_tray_unavailable(error);
        }
    }

    fn apply_hotkeys(&mut self) {
        let proxy = self.proxy.clone();
        let dispatcher: Arc<dyn Fn(HotkeyTarget) + Send + Sync> = Arc::new(move |target| {
            let command = match target {
                HotkeyTarget::Capture(mode) => MenuCommand::Capture {
                    mode,
                    delay: crate::system::menu::DelayChoice::Configured,
                },
                HotkeyTarget::ClipboardPin => MenuCommand::ClipboardPin,
            };
            let _ = proxy.send_event(NativeEvent::Menu(command));
        });
        let errors = hotkeys::apply_to_native(&self.settings.hotkeys, dispatcher);
        // 注册失败进入设置窗口（OS 占用/权限），不再只写日志。
        if let Some(view) = self
            .views
            .get_mut(&WindowKey::Settings)
            .and_then(WindowView::settings)
        {
            view.set_hotkey_errors(self.settings.hotkeys.clone(), errors.clone());
        }
        self.request_redraw(WindowKey::Settings);
    }

    fn product_ui_visible(&self) -> bool {
        [
            WindowKey::Settings,
            WindowKey::History,
            WindowKey::Preview,
            WindowKey::Guide,
            WindowKey::CaptureError,
        ]
        .into_iter()
        .any(|key| {
            self.renderers
                .get(&key)
                .is_some_and(|renderer| renderer.window().is_visible().unwrap_or(false))
        })
    }

    fn sync_activation_policy(&self) {
        if self.product_ui_visible() {
            crate::front::native_promote();
        } else if !crate::capture::native_overlay::shell_is_active() {
            crate::front::native_demote();
        }
    }

    fn open_window(
        &mut self,
        event_loop: &ActiveEventLoop,
        key: WindowKey,
    ) -> Result<(), NativeError> {
        match self.manager.request_open(key) {
            OpenAction::Create(_) => self.create_window(event_loop, key),
            OpenAction::Reveal(_) => {
                self.reveal_window(event_loop, key);
                Ok(())
            }
        }
    }

    fn create_window(
        &mut self,
        event_loop: &ActiveEventLoop,
        key: WindowKey,
    ) -> Result<(), NativeError> {
        let spec = key.spec();
        let mut attributes = Window::default_attributes()
            .with_title(key.title())
            .with_inner_size(LogicalSize::new(spec.initial_size.0, spec.initial_size.1))
            .with_resizable(spec.resizable)
            .with_decorations(spec.decorations)
            .with_transparent(spec.transparent)
            .with_visible(false)
            .with_active(spec.focus_on_create)
            .with_window_level(if spec.always_on_top {
                WindowLevel::AlwaysOnTop
            } else {
                WindowLevel::Normal
            });
        if let Some((width, height)) = spec.min_size {
            attributes = attributes.with_min_inner_size(LogicalSize::new(width, height));
        }
        #[cfg(windows)]
        {
            use winit::platform::windows::WindowAttributesExtWindows;
            attributes = attributes.with_skip_taskbar(spec.skip_taskbar);
        }
        #[cfg(not(windows))]
        {
            // Linux X11/Wayland 与 macOS 的“跳过任务栏/空间”需要平台扩展，
            // 由后续窗口效果任务接入；这里保留规格，不影响窗口创建。
            let _ = spec.skip_taskbar;
        }

        let window = Arc::new(
            event_loop
                .create_window(attributes)
                .map_err(|error| NativeError(format!("创建窗口 {} 失败: {error}", key.label())))?,
        );

        if self.theme.mode == ThemeMode::System {
            if let Some(theme) = window.theme() {
                self.system_dark = theme == winit::window::Theme::Dark;
            }
        }

        let init = RenderInit {
            event_loop,
            proxy: &self.proxy,
            theme: self.theme,
            system_dark: self.system_dark,
            fonts: &self.fonts,
        };
        let renderer = match self.gpu.as_ref() {
            Some(gpu) => WindowRenderer::new(gpu, window.clone(), &init)?,
            None => {
                let (renderer, gpu) = WindowRenderer::create_first(window.clone(), &init)?;
                self.gpu = Some(gpu);
                renderer
            }
        };
        self.renderers.insert(key, renderer);

        self.window_keys.insert(window.id(), key);
        self.views
            .entry(key)
            .or_insert_with(|| WindowView::new(key, &self.settings, self.theme));
        if key == WindowKey::Settings {
            self.seed_settings_feedback();
        }
        self.manager.created(key);
        if key == WindowKey::Toast {
            place_toast_bottom_right(&window, event_loop);
        } else {
            center_on_current_monitor(&window);
        }
        window.set_visible(true);
        crate::host::set_native_window_visible(key, true);
        if spec.focus_on_create {
            window.focus_window();
        }
        window.request_redraw();
        self.sync_activation_policy();
        log::info!("native window created: {}", key.label());
        Ok(())
    }

    fn reveal_window(&mut self, event_loop: &ActiveEventLoop, key: WindowKey) {
        if let Some(renderer) = self.renderers.get(&key) {
            let window = renderer.window();
            window.set_minimized(false);
            window.set_visible(true);
            crate::host::set_native_window_visible(key, true);
            if key.spec().focus_on_create {
                window.focus_window();
            }
            window.request_redraw();
            self.manager.created(key);
            self.sync_activation_policy();
            if key == WindowKey::History {
                if let Some(view) = self
                    .views
                    .get_mut(&WindowKey::History)
                    .and_then(WindowView::history)
                {
                    view.request_reload();
                }
            }
            return;
        }
        // 记录还在但渲染器已丢失（例如创建中途失败）：重建一次。
        self.manager.closed(key);
        if let Err(error) = self.create_window(event_loop, key) {
            log::error!("reveal {} failed: {error}", key.label());
        }
    }

    fn close_window(&mut self, event_loop: &ActiveEventLoop, key: WindowKey) {
        match self.manager.request_close(key) {
            CloseAction::None => {}
            CloseAction::Hide(_) => self.hide_window(key),
            CloseAction::Destroy(_) => self.destroy_window(event_loop, key),
        }
    }

    /// 抓取前隐藏：保留窗口、视图与渲染器，取消/结束抓取后 `Open` 直接唤回。
    /// 不写 onboarding 状态，也不移除任何产品窗状态。
    fn hide_window(&mut self, key: WindowKey) {
        debug_assert_eq!(disposal_for_capture_hide(key), WindowDisposal::Hide);
        let Some(renderer) = self.renderers.get(&key) else {
            return;
        };
        renderer.window().set_visible(false);
        crate::host::set_native_window_visible(key, false);
        self.manager.hidden(key);
        self.repaint_deadlines.remove(&key);
        self.sync_activation_policy();
        log::info!("native window hidden for reuse: {}", key.label());
    }

    fn destroy_window(&mut self, event_loop: &ActiveEventLoop, key: WindowKey) {
        crate::host::set_native_window_visible(key, false);
        self.renderers.remove(&key);
        self.views.remove(&key);
        self.window_keys.retain(|_, value| *value != key);
        self.repaint_deadlines.remove(&key);
        if disposal_finishes_onboarding(WindowDisposal::Destroy, key) {
            self.finish_onboarding();
        }
        self.manager.closed(key);
        self.sync_activation_policy();
        log::info!("native window closed: {}", key.label());
        if self.options.exit_when_empty && self.renderers.is_empty() {
            event_loop.exit();
        }
    }

    fn redraw(&mut self, event_loop: &ActiveEventLoop, key: WindowKey) {
        let Some(gpu) = self.gpu.as_ref() else {
            return;
        };
        let theme = self.theme;
        let system_dark = self.system_dark;
        let settings = self.settings.clone();
        let Some(renderer) = self.renderers.get_mut(&key) else {
            return;
        };
        let view = self
            .views
            .entry(key)
            .or_insert_with(|| WindowView::new(key, &settings, theme));
        let mut outcome = renderer.render(gpu, theme, system_dark, |root| {
            views::window_ui(root, key, view)
        });
        let toast_size = view.toast().and_then(|toast| toast.take_size_request());
        let dirty = view.take_dirty();
        let repaint_delay = outcome.repaint_delay.take();
        let repaint = dirty || outcome.repaint;

        if let Some(request) = outcome.request {
            match request {
                ViewRequest::Open(target) => {
                    if target == key {
                        self.reveal_window(event_loop, target);
                    } else if let Err(error) = self.open_window(event_loop, target) {
                        log::error!("open {} failed: {error}", target.label());
                    }
                }
                ViewRequest::Close(target) => self.close_window(event_loop, target),
                ViewRequest::Quit => event_loop.exit(),
                ViewRequest::ApplyAppearance { mode, accent } => {
                    let mut next = self.settings.clone();
                    next.theme = mode.setting().to_owned();
                    next.accent = accent.setting().to_owned();
                    self.apply_settings(next, true);
                }
                ViewRequest::Settings(commands) => {
                    for command in commands {
                        self.handle_settings_command(event_loop, command);
                    }
                }
                ViewRequest::History(commands) => {
                    self.handle_history_commands(commands);
                }
            }
        }

        // Toast 的三行截断到期后需要展开全文：视图给出目标内尺寸，宿主改变
        // 窗口大小；Resized 到达时再按新的窗口高度重新锚定右下角。
        if let Some(size) = toast_size {
            if let Some(renderer) = self.renderers.get(&key) {
                let _ = renderer
                    .window()
                    .request_inner_size(LogicalSize::new(f64::from(size.x), f64::from(size.y)));
            }
        }

        match repaint_delay {
            Some(delay) if delay.is_zero() => {
                self.repaint_deadlines.remove(&key);
                if let Some(renderer) = self.renderers.get(&key) {
                    renderer.window().request_redraw();
                }
            }
            Some(delay) => {
                let deadline = Instant::now() + delay;
                self.repaint_deadlines
                    .entry(key)
                    .and_modify(|current| *current = (*current).min(deadline))
                    .or_insert(deadline);
            }
            None => {
                self.repaint_deadlines.remove(&key);
            }
        }

        if repaint {
            // 立即重绘时保留本帧登记的 delayed deadline：视图可能只在这一帧
            // 调用一次 `request_repaint_after`（自动隐藏、tooltip 等），删掉会
            // 让事件循环睡过截止时间。下一帧若不再需要，会按 None 自然清除。
            if let Some(renderer) = self.renderers.get(&key) {
                renderer.window().request_redraw();
            }
        } else {
            // 处理请求时可能修改了其它视图（设置保存后同步、帮助热键），
            // 这些视图的 repaint 标记在本帧绘制之后才置位。
            let mut dirty = false;
            for view in self.views.values_mut() {
                dirty |= view.take_dirty();
            }
            if dirty {
                self.request_all_redraw();
            }
        }
    }

    fn handle_settings_command(&mut self, event_loop: &ActiveEventLoop, command: SettingsCommand) {
        match command {
            SettingsCommand::Save(next) => self.apply_settings(next, true),
            SettingsCommand::Autostart(enabled) => {
                let state = crate::autostart::set_enabled(enabled);
                if let Some(view) = self
                    .views
                    .get_mut(&WindowKey::Settings)
                    .and_then(WindowView::settings)
                {
                    view.set_autostart(state);
                }
                if let Some(renderer) = self.renderers.get(&WindowKey::Settings) {
                    renderer.window().request_redraw();
                }
            }
            SettingsCommand::PruneHistory(limit) => {
                if let Some(context) = crate::context::get() {
                    let dir = context.paths.history_dir();
                    std::thread::spawn(move || {
                        if let Err(error) = crate::history::prune_to_limit(&dir, limit) {
                            log::warn!("history prune failed: {error}");
                        }
                    });
                }
            }
            SettingsCommand::Open(target) => {
                if let Err(error) = self.open_window(event_loop, target) {
                    log::error!("open {} failed: {error}", target.label());
                }
            }
            SettingsCommand::Quit => event_loop.exit(),
        }
    }

    /// 历史窗口动作：磁盘索引由核心模块保证一致，视图只接收最新快照。
    /// 复制/保存等在 UI 线程同步执行；文件很小，且保存对话框本身是模态的。
    fn handle_history_commands(&mut self, commands: Vec<HistoryCommand>) {
        let Some(context) = crate::context::get() else {
            log::warn!("history command skipped: app context is not installed");
            return;
        };
        let dir = context.paths.history_dir();
        for command in commands {
            match command {
                HistoryCommand::Copy { id } => match crate::history::read_entry(&dir, &id) {
                    Ok((_, png)) => match crate::capture::buffer::decode_png(&png) {
                        Ok(frame) => match crate::clipboard::copy_frame_with_png(&frame, &png) {
                            Ok(()) => self.set_history_status("history.copied"),
                            Err(error) => self.set_history_error(error.user_message()),
                        },
                        Err(error) => self.set_history_error(error.user_message()),
                    },
                    Err(error) => self.set_history_error(error),
                },
                HistoryCommand::Save { id } => match crate::history::read_entry(&dir, &id) {
                    Ok((_, png)) => match crate::capture::buffer::decode_png(&png) {
                        Ok(frame) => self.save_history_frame(&frame),
                        Err(error) => self.set_history_error(error.user_message()),
                    },
                    Err(error) => self.set_history_error(error),
                },
                HistoryCommand::Pin { id } => {
                    // native 贴图窗由 pin 任务提供宿主入口；在此之前保持可读错误，
                    // 不把历史条目误报成已贴图。
                    log::warn!("history pin pending native pin window: {id}");
                    self.set_history_error(i18n::t("error.pin.window_create"));
                }
                HistoryCommand::Reedit { id } => {
                    match crate::history::load_entry_frame(&dir, &id) {
                        Ok(frame) => {
                            if let Err(error) = crate::capture::session::adopt_history_frame(
                                &crate::capture::CaptureHost,
                                frame.clone(),
                            ) {
                                self.set_history_error(error.user_message());
                            } else if let Err(error) = crate::host::open_preview_window(&frame) {
                                self.set_history_error(error.user_message());
                            }
                        }
                        Err(error) => self.set_history_error(error),
                    }
                }
                HistoryCommand::SetFavorite { id, favorite } => {
                    match crate::history::set_favorite(&dir, &id, favorite) {
                        Ok(()) => {
                            self.refresh_history(&dir);
                            self.set_history_status(if favorite {
                                "history.favorited"
                            } else {
                                "history.unfavorited"
                            });
                        }
                        Err(error) => self.set_history_error(error),
                    }
                }
                HistoryCommand::SetNote { id, note } => {
                    match crate::history::set_note(&dir, &id, &note) {
                        Ok(()) => {
                            self.refresh_history(&dir);
                            self.set_history_status("history.note_saved");
                        }
                        Err(error) => self.set_history_error(error),
                    }
                }
                HistoryCommand::Delete { id } => match crate::history::delete_entry(&dir, &id) {
                    Ok(()) => self.refresh_history(&dir),
                    Err(error) => self.set_history_error(error),
                },
                HistoryCommand::Clear => match crate::history::clear_entries(&dir) {
                    Ok(()) => self.refresh_history(&dir),
                    Err(error) => self.set_history_error(error),
                },
                HistoryCommand::Undo => match crate::history::undo_pending_delete(&dir) {
                    Ok(_) => self.refresh_history(&dir),
                    Err(error) => self.set_history_error(error),
                },
            }
        }
        self.request_redraw(WindowKey::History);
    }

    fn refresh_history(&mut self, dir: &std::path::Path) {
        if let Some(view) = self
            .views
            .get_mut(&WindowKey::History)
            .and_then(WindowView::history)
        {
            view.apply_payload(crate::history::list_payload(dir));
        }
    }

    fn set_history_status(&mut self, key: &str) {
        if let Some(view) = self
            .views
            .get_mut(&WindowKey::History)
            .and_then(WindowView::history)
        {
            view.set_status_key(key);
        }
    }

    fn set_history_error(&mut self, message: String) {
        if let Some(view) = self
            .views
            .get_mut(&WindowKey::History)
            .and_then(WindowView::history)
        {
            view.set_error(message);
        }
    }

    /// 历史「保存」：同步保存对话框 + PNG 编码写盘，成功后保留窗口与列表。
    fn save_history_frame(&mut self, frame: &crate::capture::buffer::Frame) {
        let name = crate::export::default_capture_file_name("png");
        let Some(path) = rfd::FileDialog::new()
            .add_filter(i18n::t("dialog.images_filter"), &["png"])
            .set_file_name(name)
            .set_title(i18n::t("dialog.save_capture_title"))
            .save_file()
        else {
            return;
        };
        let bytes = match crate::capture::buffer::encode_png(frame) {
            Ok(bytes) => bytes,
            Err(error) => {
                self.set_history_error(error.user_message());
                return;
            }
        };
        match std::fs::write(&path, bytes) {
            Ok(()) => {
                let name = path
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_else(|| i18n::t("dialog.save_capture_title"));
                self.set_history_status_text(i18n::tp("toast.saved", &[("name", &name)]));
            }
            Err(error) => self.set_history_error(i18n::tp(
                "error.capture.save_to_path",
                &[
                    ("path", &path.display().to_string()),
                    ("error", &error.to_string()),
                ],
            )),
        }
    }

    fn set_history_status_text(&mut self, text: String) {
        if let Some(view) = self
            .views
            .get_mut(&WindowKey::History)
            .and_then(WindowView::history)
        {
            view.set_status_text(text, false);
        }
    }

    /// 设置写入的单一入口：更新内存/磁盘、i18n 与主题，并同步所有窗口。
    fn apply_settings(&mut self, next: crate::settings::StoredSettings, persist: bool) {
        let next = next.sanitized();
        let language_changed = next.language != self.settings.language;
        let hotkeys_changed = next.hotkeys != self.settings.hotkeys;
        self.settings = next;

        if let Some(context) = crate::context::get() {
            context.replace_settings(self.settings.clone());
            if persist {
                if let Err(error) =
                    crate::settings::save_to_path(&context.paths.settings_file(), &self.settings)
                {
                    log::warn!("save settings failed: {error}");
                    if let Some(view) = self
                        .views
                        .get_mut(&WindowKey::Settings)
                        .and_then(WindowView::settings)
                    {
                        view.set_error(i18n::tp(
                            "notice.persist_failed",
                            &[("applied", &i18n::t("settings.saved")), ("error", &error)],
                        ));
                    }
                } else if let Some(view) = self
                    .views
                    .get_mut(&WindowKey::Settings)
                    .and_then(WindowView::settings)
                {
                    view.set_saved();
                }
                context.events.emit(AppEvent::SettingsChanged);
            }
        } else if persist {
            log::warn!("save settings skipped: app context is not installed");
        }

        crate::i18n::set_language(crate::i18n::resolve_setting(&self.settings.language));
        self.theme = Theme::from_settings(&self.settings);
        let theme = self.theme;
        for view in self.views.values_mut() {
            view.sync(&self.settings, theme);
        }
        if language_changed {
            self.update_window_titles();
        }
        self.apply_theme_all();
        if hotkeys_changed {
            self.apply_hotkeys();
        }
        self.refresh_tray_from_settings();
    }

    fn update_window_titles(&self) {
        for (key, renderer) in &self.renderers {
            renderer.window().set_title(&key.title());
        }
    }

    fn finish_onboarding(&mut self) {
        if self.settings.onboarding_done {
            return;
        }
        self.settings.onboarding_done = true;
        if let Some(context) = crate::context::get() {
            context.replace_settings(self.settings.clone());
            if let Err(error) =
                crate::settings::save_to_path(&context.paths.settings_file(), &self.settings)
            {
                log::warn!("save onboarding state failed: {error}");
            }
            context.events.emit(AppEvent::SettingsChanged);
        }
    }

    fn apply_theme_all(&mut self) {
        for renderer in self.renderers.values_mut() {
            renderer.apply_theme(self.theme, self.system_dark);
        }
        self.request_all_redraw();
    }

    fn request_all_redraw(&self) {
        for renderer in self.renderers.values() {
            renderer.window().request_redraw();
        }
    }

    fn foremost_product_window(&self) -> Option<WindowKey> {
        [
            WindowKey::Preview,
            WindowKey::Settings,
            WindowKey::History,
            WindowKey::Guide,
            WindowKey::CaptureError,
        ]
        .into_iter()
        .find(|key| {
            self.renderers
                .get(key)
                .is_some_and(|renderer| renderer.window().is_visible().unwrap_or(false))
        })
    }

    fn handle_menu_command(&mut self, event_loop: &ActiveEventLoop, command: MenuCommand) {
        log::debug!("native menu command: {command:?}");
        match command {
            MenuCommand::OpenSettings => {
                let _ = self.open_window(event_loop, WindowKey::Settings);
            }
            MenuCommand::OpenHistory => {
                let _ = self.open_window(event_loop, WindowKey::History);
            }
            MenuCommand::Reopen => {
                if crate::capture::native_overlay::shell_is_active() {
                    return;
                }
                if let Some(key) = self.foremost_product_window() {
                    self.reveal_window(event_loop, key);
                } else {
                    let _ = self.open_window(event_loop, WindowKey::Settings);
                }
            }
            MenuCommand::Quit => event_loop.exit(),
            MenuCommand::Capture { mode, delay } => {
                let delay_ms = match delay {
                    crate::system::menu::DelayChoice::Configured => {
                        self.settings.capture.delay_ms()
                    }
                    crate::system::menu::DelayChoice::Once(delay_ms) => delay_ms,
                };
                crate::capture::dispatch_mode(
                    mode,
                    delay_ms,
                    crate::capture::session::FullscreenTarget::Pointer,
                );
            }
            MenuCommand::LastRegion => {
                crate::capture::begin_last_region_core(
                    crate::capture::CaptureHost,
                    self.settings.capture.delay_ms(),
                );
            }
            MenuCommand::Fullscreen(choice) => {
                let target = match choice {
                    crate::system::menu::FullscreenMenuChoice::Pointer => {
                        crate::capture::session::FullscreenTarget::Pointer
                    }
                    crate::system::menu::FullscreenMenuChoice::All => {
                        crate::capture::session::FullscreenTarget::All
                    }
                    crate::system::menu::FullscreenMenuChoice::Monitor(key) => {
                        crate::capture::session::FullscreenTarget::Monitor(key)
                    }
                };
                crate::capture::dispatch_mode(
                    crate::hotkeys::CaptureMode::Fullscreen,
                    self.settings.capture.delay_ms(),
                    target,
                );
            }
            MenuCommand::RecordingStart => {
                crate::capture::dispatch_recording_core(crate::capture::CaptureHost);
            }
            MenuCommand::RecordingStop => {
                crate::capture::stop_recording_core(crate::capture::CaptureHost);
            }
            MenuCommand::ClipboardPin
            | MenuCommand::CheckUpdates
            | MenuCommand::DownloadUpdate
            | MenuCommand::ExitClickThrough => {}
        }
    }

    fn handle_command(&mut self, event_loop: &ActiveEventLoop, command: UiCommand) {
        match command {
            UiCommand::Open(key) => {
                if let Err(error) = self.open_window(event_loop, key) {
                    log::error!("open {} failed: {error}", key.label());
                }
            }
            UiCommand::Close(key) => self.close_window(event_loop, key),
            UiCommand::Hide(key) => self.hide_window(key),
            UiCommand::Focus(key) => self.reveal_window(event_loop, key),
            UiCommand::Task(task) => {
                task();
                self.pump_feedback_requests(event_loop);
            }
            UiCommand::Event(event) => self.handle_app_event(event_loop, event),
            UiCommand::Quit => event_loop.exit(),
        }
    }

    /// 取走抓取宿主投递的延时/失败窗请求。两者都不带自己的计时线程，
    /// 窗口生命周期完全由主线程状态机管理。
    fn pump_feedback_requests(&mut self, event_loop: &ActiveEventLoop) {
        while let Some(request) = super::delay::take_request() {
            if let Err(error) = self.open_window(event_loop, WindowKey::CaptureDelay) {
                log::error!("open capture-delay failed: {error}");
                continue;
            }
            if let Some(view) = self
                .views
                .get_mut(&WindowKey::CaptureDelay)
                .and_then(WindowView::delay)
            {
                view.begin(request.delay_ms, Instant::now());
            }
            self.request_redraw(WindowKey::CaptureDelay);
        }
        if let Some(error) = super::error::take_request() {
            if let Err(open_error) = self.open_window(event_loop, WindowKey::CaptureError) {
                log::error!("open capture-error failed: {open_error}");
                return;
            }
            if let Some(view) = self
                .views
                .get_mut(&WindowKey::CaptureError)
                .and_then(WindowView::error)
            {
                view.show(error);
            }
            self.request_redraw(WindowKey::CaptureError);
        }
    }

    fn request_redraw(&self, key: WindowKey) {
        if let Some(renderer) = self.renderers.get(&key) {
            renderer.window().request_redraw();
        }
    }

    /// 每次显示提示都按光标当前所在显示器重新锚定工作区右下角。
    fn place_toast(&self, event_loop: &ActiveEventLoop) {
        if let Some(renderer) = self.renderers.get(&WindowKey::Toast) {
            place_toast_bottom_right(renderer.window(), event_loop);
        }
    }

    fn handle_app_event(&mut self, event_loop: &ActiveEventLoop, event: AppEvent) {
        match event {
            AppEvent::OpenSettings => {
                let _ = self.open_window(event_loop, WindowKey::Settings);
            }
            AppEvent::OpenHistory => {
                let _ = self.open_window(event_loop, WindowKey::History);
            }
            AppEvent::OpenGuide => {
                let _ = self.open_window(event_loop, WindowKey::Guide);
            }
            AppEvent::Toast(message) => {
                let message = message.trim();
                if message.is_empty() {
                    return;
                }
                if let Err(error) = self.open_window(event_loop, WindowKey::Toast) {
                    log::error!("open toast failed: {error}");
                    return;
                }
                if let Some(view) = self
                    .views
                    .get_mut(&WindowKey::Toast)
                    .and_then(WindowView::toast)
                {
                    view.show(message, Instant::now());
                }
                self.place_toast(event_loop);
                self.request_redraw(WindowKey::Toast);
            }
            AppEvent::ThemeChanged | AppEvent::SettingsChanged | AppEvent::LanguageChanged => {
                self.reload_settings();
            }
            AppEvent::CaptureRequested => {
                // 抓取调度在 capture-host 任务接入；原生壳只保证事件不会丢失。
                log::debug!("capture requested before capture-host migration");
            }
            AppEvent::Quit => event_loop.exit(),
        }
    }

    fn reload_settings(&mut self) {
        let Some(context) = crate::context::get() else {
            return;
        };
        let settings = context.settings();
        self.apply_settings(settings, false);
    }
}

impl ApplicationHandler<NativeEvent> for NativeApp {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.resumed {
            return;
        }
        self.resumed = true;
        #[cfg(target_os = "macos")]
        crate::dock::install_native();
        self.install_tray(event_loop);
        self.apply_hotkeys();
        crate::front::native_demote();
        // 托盘不可用的反馈先于空窗口早退：无托盘时必须留下设置入口与可见
        // 通知，`--no-windows` 不能把这些一并压掉。
        let plan = startup_plan(self.tray.is_some(), &self.options.initial_windows);
        if plan.tray_feedback {
            // 设置页常驻提示之外，再显示一次可见通知（不是只有日志）。
            self.handle_app_event(event_loop, AppEvent::Toast(tray::unavailable_message()));
        }
        if plan.windows.is_empty() {
            log::info!("native shell started without windows; waiting for UI events");
            return;
        }
        let mut failures = 0;
        for key in plan.windows {
            if let Err(error) = self.open_window(event_loop, key) {
                failures += 1;
                eprintln!("Cropmark: 无法打开窗口 {}: {error}", key.label());
                log::error!("open initial window {} failed: {error}", key.label());
            }
        }
        // 首次未完成引导时自动打开一次帮助；关闭后由 finish_onboarding 记录。
        if crate::settings::should_auto_open_onboarding(self.settings.onboarding_done)
            && !self.manager.is_open(WindowKey::Guide)
        {
            if let Err(error) = self.open_window(event_loop, WindowKey::Guide) {
                log::warn!("open onboarding guide failed: {error}");
            }
        }
        if failures > 0 && self.renderers.is_empty() {
            event_loop.exit();
        }
    }

    fn window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        window_id: WindowId,
        event: WindowEvent,
    ) {
        let Some(key) = self.window_keys.get(&window_id).copied() else {
            return;
        };

        if let Some(renderer) = self.renderers.get_mut(&key) {
            let response = renderer.on_window_event(&event);
            if response.repaint {
                renderer.window().request_redraw();
            }
        }

        match event {
            WindowEvent::CloseRequested => self.close_window(event_loop, key),
            WindowEvent::Focused(true) if key == WindowKey::History => {
                if let Some(view) = self
                    .views
                    .get_mut(&WindowKey::History)
                    .and_then(WindowView::history)
                {
                    view.request_reload();
                }
                self.request_redraw(WindowKey::History);
            }
            WindowEvent::RedrawRequested => self.redraw(event_loop, key),
            WindowEvent::Resized(size) => {
                if let Some(gpu) = self.gpu.as_ref() {
                    if let Some(renderer) = self.renderers.get_mut(&key) {
                        renderer.resize(gpu, size);
                        renderer.window().request_redraw();
                    }
                }
                // 展开全文会改变窗口高度；保持底边不动重新贴回工作区右下。
                if key == WindowKey::Toast {
                    self.place_toast(event_loop);
                }
            }
            WindowEvent::ScaleFactorChanged { .. } => {
                if let Some(renderer) = self.renderers.get(&key) {
                    renderer.window().request_redraw();
                }
                if key == WindowKey::Toast {
                    self.place_toast(event_loop);
                }
            }
            WindowEvent::ThemeChanged(theme) => {
                if self.theme.mode == ThemeMode::System {
                    self.system_dark = theme == winit::window::Theme::Dark;
                    self.apply_theme_all();
                }
            }
            WindowEvent::Destroyed => {
                crate::host::set_native_window_visible(key, false);
                self.renderers.remove(&key);
                self.views.remove(&key);
                self.window_keys.retain(|_, value| *value != key);
                self.repaint_deadlines.remove(&key);
                if disposal_finishes_onboarding(WindowDisposal::Destroy, key) {
                    self.finish_onboarding();
                }
                self.manager.closed(key);
                self.sync_activation_policy();
                if self.options.exit_when_empty && self.renderers.is_empty() {
                    event_loop.exit();
                }
            }
            _ => {}
        }
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: NativeEvent) {
        match event {
            NativeEvent::Command(command) => self.handle_command(event_loop, command),
            NativeEvent::Menu(command) => self.handle_menu_command(event_loop, command),
            NativeEvent::AccessKit(event) => {
                let Some(key) = self.window_keys.get(&event.window_id).copied() else {
                    return;
                };
                if let egui_winit::accesskit_winit::WindowEvent::ActionRequested(request) =
                    event.window_event
                {
                    if let Some(renderer) = self.renderers.get_mut(&key) {
                        renderer.on_accesskit_action_request(request);
                    }
                }
                if let Some(renderer) = self.renderers.get(&key) {
                    renderer.window().request_redraw();
                }
            }
            NativeEvent::RedrawAll => self.request_all_redraw(),
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        // 事件循环醒来时的兜底：宿主也可能通过 `run_on_ui` 以外的路径投递。
        self.pump_feedback_requests(event_loop);
        let now = Instant::now();
        if now >= self.next_monitor_check {
            self.next_monitor_check = now + Duration::from_secs(2);
            if self.settings.capture.multi_monitor {
                let state = self.menu_state(event_loop);
                let next = monitor_signature(&state);
                if next != self.monitor_signature {
                    self.monitor_signature = next;
                    let outcome = self.tray.as_ref().map(|tray| tray.refresh(&state));
                    if let Some(Err(error)) = outcome {
                        self.report_tray_unavailable(error);
                    }
                }
            }
        }
        let mut due = Vec::new();
        self.repaint_deadlines.retain(|key, deadline| {
            if *deadline <= now {
                due.push(*key);
                false
            } else {
                true
            }
        });
        for key in due {
            if let Some(renderer) = self.renderers.get(&key) {
                renderer.window().request_redraw();
            }
        }
        let next = self
            .repaint_deadlines
            .values()
            .min()
            .copied()
            .map(|deadline| {
                if self.settings.capture.multi_monitor {
                    deadline.min(self.next_monitor_check)
                } else {
                    deadline
                }
            })
            .or_else(|| {
                self.settings
                    .capture
                    .multi_monitor
                    .then_some(self.next_monitor_check)
            });
        event_loop.set_control_flow(match next {
            Some(deadline) => ControlFlow::WaitUntil(deadline),
            None => ControlFlow::Wait,
        });
    }

    fn exiting(&mut self, _event_loop: &ActiveEventLoop) {
        hotkeys::unregister_active();
        self.tray = None;
        for key in self.manager.close_all() {
            log::info!("native window released at exit: {}", key.label());
        }
        self.renderers.clear();
        self.views.clear();
        self.window_keys.clear();
        self.repaint_deadlines.clear();
    }
}

/// 共享的 wgpu 设备。多个窗口各有一个 surface/renderer，设备只创建一次。
struct GpuShared {
    instance: wgpu::Instance,
    adapter: wgpu::Adapter,
    device: wgpu::Device,
    queue: wgpu::Queue,
    max_texture_side: usize,
}

impl GpuShared {
    fn new(
        instance: wgpu::Instance,
        surface: &wgpu::Surface<'static>,
    ) -> Result<Self, NativeError> {
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::LowPower,
            compatible_surface: Some(surface),
            ..Default::default()
        }))
        .map_err(|error| NativeError(format!("没有可用的 GPU adapter: {error}")))?;
        let (device, queue) =
            pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default()))
                .map_err(|error| NativeError(format!("创建 wgpu 设备失败: {error}")))?;
        let max_texture_side = device.limits().max_texture_dimension_2d as usize;
        Ok(Self {
            instance,
            adapter,
            device,
            queue,
            max_texture_side,
        })
    }
}

struct WindowRenderer {
    window: Arc<Window>,
    context: egui::Context,
    input: egui_winit::State,
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    renderer: egui_wgpu::Renderer,
}

struct RenderOutcome {
    request: Option<ViewRequest>,
    repaint: bool,
    repaint_delay: Option<Duration>,
}

struct RenderInit<'a> {
    event_loop: &'a ActiveEventLoop,
    proxy: &'a EventLoopProxy<NativeEvent>,
    theme: Theme,
    system_dark: bool,
    fonts: &'a egui::FontDefinitions,
}

impl WindowRenderer {
    fn create_first(
        window: Arc<Window>,
        init: &RenderInit<'_>,
    ) -> Result<(Self, GpuShared), NativeError> {
        let instance = wgpu::Instance::default();
        let surface = create_surface(&instance, &window)?;
        let gpu = GpuShared::new(instance, &surface)?;
        let renderer = Self::build(&gpu, surface, window, init)?;
        Ok((renderer, gpu))
    }

    fn new(
        gpu: &GpuShared,
        window: Arc<Window>,
        init: &RenderInit<'_>,
    ) -> Result<Self, NativeError> {
        let surface = create_surface(&gpu.instance, &window)?;
        Self::build(gpu, surface, window, init)
    }

    fn build(
        gpu: &GpuShared,
        surface: wgpu::Surface<'static>,
        window: Arc<Window>,
        init: &RenderInit<'_>,
    ) -> Result<Self, NativeError> {
        let size = window.inner_size();
        let mut config = surface
            .get_default_config(&gpu.adapter, size.width.max(1), size.height.max(1))
            .ok_or_else(|| NativeError("窗口 surface 不支持任何格式".into()))?;
        config.present_mode = wgpu::PresentMode::Fifo;
        config.desired_maximum_frame_latency = 2;
        config.alpha_mode = wgpu::CompositeAlphaMode::Auto;
        surface.configure(&gpu.device, &config);

        let context = egui::Context::default();
        context.enable_accesskit();
        context.set_fonts(init.fonts.clone());
        init.theme.apply(&context, init.system_dark);

        let mut input = egui_winit::State::new(
            context.clone(),
            ViewportId::ROOT,
            &*window,
            Some(window.scale_factor() as f32),
            window.theme(),
            Some(gpu.max_texture_side),
        );
        input.init_accesskit(init.event_loop, &window, init.proxy.clone());

        let renderer = egui_wgpu::Renderer::new(
            &gpu.device,
            config.format,
            egui_wgpu::RendererOptions::default(),
        );

        Ok(Self {
            window,
            context,
            input,
            surface,
            config,
            renderer,
        })
    }

    fn window(&self) -> &Arc<Window> {
        &self.window
    }

    fn apply_theme(&self, theme: Theme, system_dark: bool) {
        theme.apply(&self.context, system_dark);
    }

    fn on_window_event(&mut self, event: &WindowEvent) -> egui_winit::EventResponse {
        self.input.on_window_event(&self.window, event)
    }

    fn on_accesskit_action_request(&mut self, request: egui::accesskit::ActionRequest) {
        self.input.on_accesskit_action_request(request);
    }

    fn resize(&mut self, gpu: &GpuShared, size: PhysicalSize<u32>) {
        if size.width == 0 || size.height == 0 {
            return;
        }
        if self.config.width == size.width && self.config.height == size.height {
            return;
        }
        self.config.width = size.width;
        self.config.height = size.height;
        self.surface.configure(&gpu.device, &self.config);
    }

    fn render(
        &mut self,
        gpu: &GpuShared,
        theme: Theme,
        system_dark: bool,
        mut draw: impl FnMut(&mut egui::Ui) -> Option<ViewRequest>,
    ) -> RenderOutcome {
        let raw_input = self.input.take_egui_input(&self.window);
        let mut request = None;
        let full_output = self.context.run_ui(raw_input, |root| {
            request = draw(root);
        });
        let egui::FullOutput {
            platform_output,
            mut textures_delta,
            shapes,
            pixels_per_point,
            viewport_output,
            ..
        } = full_output;
        let repaint_delay = viewport_output
            .get(&ViewportId::ROOT)
            .map(|output| output.repaint_delay)
            .filter(|delay| *delay < Duration::MAX);
        self.input
            .handle_platform_output(&self.window, platform_output);
        let clipped = self.context.tessellate(shapes, pixels_per_point);
        let screen = egui_wgpu::ScreenDescriptor {
            size_in_pixels: [self.config.width, self.config.height],
            pixels_per_point,
        };
        for (id, deltas) in textures_delta.set.drain() {
            for delta in deltas {
                self.renderer
                    .update_texture(&gpu.device, &gpu.queue, id, &delta);
            }
        }

        let palette = theme.palette(system_dark);
        let clear = egui::Rgba::from(palette.bg);
        let frame = match self.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(frame)
            | wgpu::CurrentSurfaceTexture::Suboptimal(frame) => frame,
            wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => {
                self.surface.configure(&gpu.device, &self.config);
                return RenderOutcome {
                    request,
                    repaint: true,
                    repaint_delay,
                };
            }
            wgpu::CurrentSurfaceTexture::Timeout
            | wgpu::CurrentSurfaceTexture::Occluded
            | wgpu::CurrentSurfaceTexture::Validation => {
                return RenderOutcome {
                    request,
                    repaint: false,
                    repaint_delay,
                };
            }
        };
        let view = frame
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());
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
                view: &view,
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
        gpu.queue.present(frame);
        for id in textures_delta.free.drain() {
            self.renderer.free_texture(&id);
        }

        RenderOutcome {
            request,
            repaint: self.context.has_requested_repaint(),
            repaint_delay,
        }
    }
}

/// `raw-window-handle` 为 `Arc<Window>` 同时实现 window 与 display handle，
/// `create_surface` 会把 Arc 的所有权收进 surface，因此返回 `'static` surface；
/// surface 与 `Arc<Window>` 一起存于 `WindowRenderer`，窗口销毁前先 drop。
fn create_surface(
    instance: &wgpu::Instance,
    window: &Arc<Window>,
) -> Result<wgpu::Surface<'static>, NativeError> {
    instance
        .create_surface(window.clone())
        .map_err(|error| NativeError(format!("创建 wgpu surface 失败: {error}")))
}

fn center_on_current_monitor(window: &Window) {
    let Some(monitor) = window.current_monitor() else {
        return;
    };
    let scale = monitor.scale_factor();
    let monitor_position = monitor.position().to_logical::<f64>(scale);
    let monitor_size = monitor.size().to_logical::<f64>(scale);
    let window_size = window.outer_size().to_logical::<f64>(scale);
    let (x, y) = centered_origin(
        (monitor_position.x, monitor_position.y),
        (monitor_size.width, monitor_size.height),
        (window_size.width, window_size.height),
    );
    window.set_outer_position(LogicalPosition::new(x, y));
}

/// Toast 固定在工作区右下角，使用与旧实现相同的 32px 留白。
///
/// 工作区按光标所在显示器查询：macOS Dock、Windows 任务栏、X11 面板
/// 不会盖住提示；多显示器下跟随光标，与 legacy `monitor.work_area()` 一致。
fn place_toast_bottom_right(window: &Window, event_loop: &ActiveEventLoop) {
    let Some(area) = work_area::cursor_work_area(window, event_loop) else {
        return;
    };
    let scale = window.scale_factor();
    let window_size = window.outer_size().to_logical::<f64>(scale);
    let (x, y) = bottom_right_origin(
        area.position,
        area.size,
        (window_size.width, window_size.height),
        TOAST_MARGIN as f64,
    );
    window.set_outer_position(LogicalPosition::new(x, y));
}

/// 右下角锚点（逻辑坐标）。负坐标显示器同样适用，窗口不会被推到工作区外。
fn monitor_signature(state: &MenuState) -> String {
    state
        .monitors
        .iter()
        .map(|monitor| monitor.key.as_str())
        .collect::<Vec<_>>()
        .join(";")
}

pub fn bottom_right_origin(
    monitor_position: (f64, f64),
    monitor_size: (f64, f64),
    window_size: (f64, f64),
    margin: f64,
) -> (f64, f64) {
    let x = monitor_position.0 + (monitor_size.0 - window_size.0 - margin).max(margin);
    let y = monitor_position.1 + (monitor_size.1 - window_size.1 - margin).max(margin);
    (x.round(), y.round())
}

/// 把窗口居中到指定显示器（逻辑坐标）。负坐标显示器同样适用。
pub fn centered_origin(
    monitor_position: (f64, f64),
    monitor_size: (f64, f64),
    window_size: (f64, f64),
) -> (f64, f64) {
    let x = monitor_position.0 + (monitor_size.0 - window_size.0).max(0.0) / 2.0;
    let y = monitor_position.1 + (monitor_size.1 - window_size.1).max(0.0) / 2.0;
    (x.round(), y.round())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn honors_repeated_window_args_and_demo() {
        let options = NativeOptions::from_args([
            "--window".to_string(),
            "history".to_string(),
            "--window".to_string(),
            "pin-2".to_string(),
            "--exit-when-empty".to_string(),
        ])
        .unwrap();
        assert_eq!(
            options.initial_windows,
            vec![WindowKey::Settings, WindowKey::History, WindowKey::Pin(2)]
        );
        assert!(options.exit_when_empty);

        let demo = NativeOptions::from_args(["--demo".to_string()]).unwrap();
        assert_eq!(
            demo.initial_windows,
            vec![WindowKey::Settings, WindowKey::History, WindowKey::Guide]
        );
    }

    #[test]
    fn rejects_unknown_window_and_argument() {
        assert!(NativeOptions::from_args(["--window".to_string(), "nope".to_string()]).is_err());
        assert!(NativeOptions::from_args(["--wat".to_string()]).is_err());
        assert!(NativeOptions::from_args(["--window".to_string()]).is_err());
    }

    #[test]
    fn no_windows_wins_when_last() {
        let options =
            NativeOptions::from_args(["--demo".to_string(), "--no-windows".to_string()]).unwrap();
        assert!(options.initial_windows.is_empty());
    }

    #[test]
    fn tray_unavailable_opens_feedback_even_with_no_windows() {
        let options = NativeOptions::from_args(["--no-windows".to_string()]).unwrap();
        assert!(options.initial_windows.is_empty());

        // 无托盘 + --no-windows：必须打开设置（退出入口）并显示可见通知，
        // 不能没有任何窗口/反馈就常驻。
        let unavailable = startup_plan(false, &options.initial_windows);
        assert!(unavailable.tray_feedback);
        assert_eq!(unavailable.windows, vec![WindowKey::Settings]);

        // 托盘正常时 --no-windows 仍然完全不建窗口。
        let idle = startup_plan(true, &options.initial_windows);
        assert!(!idle.tray_feedback);
        assert!(idle.windows.is_empty());
    }

    #[test]
    fn tray_unavailable_keeps_requested_windows_without_duplicates() {
        let options = NativeOptions::from_args([
            "--window".to_string(),
            "settings".to_string(),
            "--window".to_string(),
            "history".to_string(),
        ])
        .unwrap();
        let plan = startup_plan(false, &options.initial_windows);
        assert!(plan.tray_feedback);
        // 设置已由降级路径排在最前，随后才是指定窗口，且不重复。
        assert_eq!(plan.windows, vec![WindowKey::Settings, WindowKey::History]);
    }

    #[test]
    fn centering_handles_fractional_and_negative_monitors() {
        assert_eq!(
            centered_origin((0.0, 0.0), (1920.0, 1080.0), (960.0, 640.0)),
            (480.0, 220.0)
        );
        assert_eq!(
            centered_origin((-1920.0, 120.0), (1920.0, 1080.0), (1000.0, 700.0)),
            (-1460.0, 310.0)
        );
        assert_eq!(
            centered_origin((0.0, 0.0), (800.0, 600.0), (1000.0, 900.0)),
            (0.0, 0.0)
        );
    }

    #[test]
    fn toast_anchor_uses_bottom_right_margin() {
        assert_eq!(
            bottom_right_origin((0.0, 0.0), (1920.0, 1080.0), (320.0, 62.0), 32.0),
            (1568.0, 986.0)
        );
        // 负坐标显示器与过小的屏幕都不把窗口推到工作区外。
        assert_eq!(
            bottom_right_origin((-1920.0, 120.0), (1920.0, 1080.0), (320.0, 62.0), 32.0),
            (-352.0, 1106.0)
        );
        assert_eq!(
            bottom_right_origin((0.0, 0.0), (200.0, 50.0), (320.0, 62.0), 32.0),
            (32.0, 32.0)
        );
    }

    #[test]
    fn toast_anchor_uses_work_area_not_full_monitor() {
        // macOS 底部 Dock：工作区高 1008，提示底边应停在 1008 - 62 - 32。
        assert_eq!(
            bottom_right_origin((0.0, 0.0), (1920.0, 1008.0), (320.0, 62.0), 32.0),
            (1568.0, 914.0)
        );
        // 副屏顶部菜单栏：工作区从 y=25 开始，不是从 0 开始。
        assert_eq!(
            bottom_right_origin((-1920.0, 25.0), (1920.0, 1055.0), (320.0, 62.0), 32.0),
            (-352.0, 986.0)
        );
        // 展开全文后的高窗口仍保持底边贴住工作区。
        assert_eq!(
            bottom_right_origin((0.0, 0.0), (1920.0, 1008.0), (320.0, 180.0), 32.0),
            (1568.0, 796.0)
        );
    }

    #[test]
    fn capture_hide_keeps_windows_and_does_not_finish_onboarding() {
        // 抓取隐藏必须走 Hide，与窗口规格的 Destroy 关闭语义分离。
        for key in [
            WindowKey::Settings,
            WindowKey::Preview,
            WindowKey::History,
            WindowKey::Guide,
        ] {
            let disposal = disposal_for_capture_hide(key);
            assert_eq!(disposal, WindowDisposal::Hide);
            assert!(
                !disposal_finishes_onboarding(disposal, key),
                "capture hide must not finish onboarding for {key:?}"
            );
        }
        // 用户真实关闭帮助窗仍按规格销毁并记录引导完成；隐藏永远不记录。
        assert_eq!(
            WindowKey::Guide.spec().close_behavior,
            crate::ui::window::CloseBehavior::Destroy
        );
        assert!(disposal_finishes_onboarding(
            WindowDisposal::Destroy,
            WindowKey::Guide
        ));
        assert!(!disposal_finishes_onboarding(
            WindowDisposal::Hide,
            WindowKey::Guide
        ));
        assert!(!disposal_finishes_onboarding(
            WindowDisposal::Destroy,
            WindowKey::Preview
        ));
    }

    #[test]
    fn capture_hidden_product_window_reveals_instead_of_recreating() {
        let mut manager = WindowManager::new();
        assert_eq!(
            manager.request_open(WindowKey::Guide),
            OpenAction::Create(WindowKey::Guide)
        );
        // hide_window 只标记隐藏并保留记录，不进入关闭/销毁流程。
        manager.hidden(WindowKey::Guide);
        assert!(manager.is_open(WindowKey::Guide));
        assert_eq!(
            manager.request_open(WindowKey::Guide),
            OpenAction::Reveal(WindowKey::Guide)
        );
    }
}
