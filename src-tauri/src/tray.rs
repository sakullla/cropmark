//! 托盘菜单：legacy Tauri 壳与 native 壳共用 [`crate::system::menu`] 的菜单
//! 模型。
//!
//! - legacy 在 `install_guarded` 里用 Tauri 菜单类型渲染模型，行为与 0.3.48
//!   一致；构建失败（Err 或构建期 panic）统一降级，由调用方继续注册热键并
//!   打开设置。
//! - native 在 Windows/macOS 用 `tray-icon` + muda 渲染同一模型，菜单事件经
//!   [`crate::system::menu::dispatch_id`] 回到宿主。
//! - native 在 Linux 用 `crate::system::tray_linux` 的 StatusNotifierItem
//!   服务；winit 事件循环没有 GTK 主循环，libappindicator 后端不可用，D-Bus
//!   托盘也不需要它。菜单结构与动作仍来自同一模型。
//!
//! 不支持的平台能力（例如 Linux 桌面没有 StatusNotifierWatcher）由调用方
//! 记为托盘不可用并继续运行，不影响采集入口。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use tauri::image::Image;
use tauri::menu::{IsMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem, Submenu};
use tauri::tray::{TrayIconBuilder, TrayIconEvent};
use tauri::AppHandle;

use crate::settings;
use crate::system::menu::{
    self, DelayChoice, FullscreenMenuChoice, MenuCommand, MenuNode, MenuState,
};

#[allow(unused_imports)]
pub use crate::system::menu::{
    fullscreen_menu_choice, fullscreen_monitor_id, fullscreen_screen_label,
    fullscreen_uses_submenu, last_region_label, menu_action, recording_item_id,
    recording_item_label, recording_item_visible, unavailable_message, MenuAction,
    CHECK_UPDATES_ID, CLIPBOARD_PIN_ID, DOWNLOAD_UPDATE_ID, EXIT_CLICK_THROUGH_ID,
    FIXED_DELAY_SECONDS, FULLSCREEN_ALL_ID, LAST_REGION_ID, LONG_CAPTURE_ID, RECORDING_ID,
    RECORDING_STOP_ID, TRAY_ID,
};

const MONITOR_MENU_INTERVAL: Duration = Duration::from_secs(2);
static MENU_LAYOUT: Mutex<String> = Mutex::new(String::new());
static WATCHER_STARTED: AtomicBool = AtomicBool::new(false);

#[cfg(test)]
fn exit_click_through_visible(any_click_through: bool) -> bool {
    any_click_through
}

/// R9:旧 lastRegion 开关按常开语义移除,无记录时只禁用菜单项。
#[cfg(test)]
fn last_region_enabled(has_region: bool) -> bool {
    has_region
}

/// 检查更新下载项只跟已知新版本走。
#[cfg(test)]
fn download_update_visible(known_update: bool) -> bool {
    known_update
}

#[cfg(test)]
fn delay_once_label(seconds: u64) -> String {
    crate::system::menu::delay_once_label(seconds)
}

#[cfg(test)]
fn download_update_label(version: &str) -> String {
    crate::system::menu::download_update_label(version)
}

/// R16:托盘安装入口,把构建期 panic 与 `Err` 一视同仁地归一为错误。
pub fn install_guarded(app: &AppHandle) -> Result<(), String> {
    let result = guard_install(|| install(app));
    match &result {
        Ok(()) => log::info!("tray installed"),
        Err(_) => log::warn!("tray unavailable kind=install"),
    }
    result
}

fn guard_install<F>(install: F) -> Result<(), String>
where
    F: FnOnce() -> Result<(), Box<dyn std::error::Error>>,
{
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(install)) {
        Ok(Ok(())) => Ok(()),
        Ok(Err(error)) => Err(error.to_string()),
        Err(payload) => Err(panic_message(payload.as_ref())),
    }
}

fn panic_message(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(message) = payload.downcast_ref::<&'static str>() {
        (*message).to_string()
    } else if let Some(message) = payload.downcast_ref::<String>() {
        message.clone()
    } else {
        "托盘构建过程发生 panic".into()
    }
}

fn install(app: &AppHandle) -> Result<(), Box<dyn std::error::Error>> {
    let menu = build_menu(app)?;
    let icon = tray_icon_image()?;
    TrayIconBuilder::with_id(TRAY_ID)
        .icon(icon)
        .icon_as_template(true)
        .menu(&menu)
        .show_menu_on_left_click(true)
        .tooltip("Cropmark")
        .on_menu_event(handle_menu_event)
        .on_tray_icon_event(|tray, event| {
            if matches!(event, TrayIconEvent::Enter { .. }) {
                refresh_menu_if_layout_changed(tray.app_handle());
            }
        })
        .build(app)?;
    ensure_monitor_menu_watcher(app);
    Ok(())
}

fn ensure_monitor_menu_watcher(app: &AppHandle) {
    if WATCHER_STARTED.swap(true, Ordering::SeqCst) {
        return;
    }
    let app = app.clone();
    std::thread::spawn(move || loop {
        std::thread::sleep(MONITOR_MENU_INTERVAL);
        let task = app.clone();
        if app
            .run_on_main_thread(move || refresh_menu_if_layout_changed(&task))
            .is_err()
        {
            break;
        }
    });
}

/// legacy 当前菜单状态；native 由 `ui::runtime` 填充同一结构。
pub(crate) fn menu_state_from_app(app: &AppHandle) -> MenuState {
    let capture = settings::current_capture(app);
    let monitors = crate::capture::session::tauri_monitors(app)
        .iter()
        .map(|monitor| menu::MenuMonitor {
            key: crate::capture::geometry::monitor_key(monitor),
            width: monitor.physical_width,
            height: monitor.physical_height,
        })
        .collect();
    MenuState {
        hotkeys: settings::current_hotkeys(app),
        has_last_region: settings::current_last_region(app).is_some(),
        multi_monitor: capture.multi_monitor,
        monitors,
        long_capture: capture.long_capture,
        recording_enabled: settings::current_recording(app).enabled,
        recording_active: crate::capture::session::recording_active(app),
        click_through: crate::pin::has_click_through(),
        known_update: crate::updates::known_update(app).map(|known| known.version),
    }
}

fn layout_signature(state: &MenuState) -> String {
    state
        .monitors
        .iter()
        .map(|monitor| monitor.key.as_str())
        .collect::<Vec<_>>()
        .join(";")
}

fn remember_layout(signature: &str) {
    *MENU_LAYOUT
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = signature.to_string();
}

/// 显示器数量或分辨率变化后重建全屏子菜单。多屏全屏行为关闭时不改菜单。
pub fn refresh_menu_if_layout_changed(app: &AppHandle) {
    let state = menu_state_from_app(app);
    if !state.multi_monitor {
        return;
    }
    let next = layout_signature(&state);
    let changed = {
        let current = MENU_LAYOUT
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        current.as_str() != next
    };
    if changed {
        refresh_menu(app);
    }
}

/// "上次区域"记录、设置或贴图状态变化后重建托盘菜单。
pub fn refresh_menu(app: &AppHandle) {
    let Some(tray) = app.tray_by_id(TRAY_ID) else {
        return;
    };
    match build_menu(app) {
        Ok(menu) => {
            let _ = tray.set_menu(Some(menu));
        }
        Err(error) => {
            log::warn!("tray menu failed kind=build");
            eprintln!("Cropmark: 无法更新托盘菜单:{error}");
        }
    }
}

fn handle_menu_event(app: &AppHandle, event: MenuEvent) {
    handle_menu_id(app, event.id.as_ref());
}

/// 托盘与 Dock 右键共用同一套 id。
pub(crate) fn handle_menu_id(app: &AppHandle, id: &str) {
    let Some(command) = menu::parse_command(id) else {
        return;
    };
    match command {
        MenuCommand::OpenSettings => {
            let _ = settings::open_settings(app);
        }
        MenuCommand::OpenHistory => {
            let _ = crate::history::open_window(app);
        }
        MenuCommand::LastRegion => crate::dispatch_last_region(app),
        MenuCommand::ExitClickThrough => crate::pin::exit_pin_click_through(app.clone()),
        MenuCommand::ClipboardPin => crate::pin::pin_from_clipboard(app),
        MenuCommand::CheckUpdates => crate::updates::run_manual_check(app),
        MenuCommand::DownloadUpdate => crate::updates::start_update_action(app),
        MenuCommand::RecordingStart => crate::capture::dispatch_recording(app),
        MenuCommand::RecordingStop => crate::capture::stop_recording(app),
        MenuCommand::Quit => app.exit(0),
        MenuCommand::Fullscreen(choice) => {
            let target = match choice {
                FullscreenMenuChoice::Pointer => crate::capture::session::FullscreenTarget::Pointer,
                FullscreenMenuChoice::All => crate::capture::session::FullscreenTarget::All,
                FullscreenMenuChoice::Monitor(key) => {
                    crate::capture::session::FullscreenTarget::Monitor(key)
                }
            };
            crate::dispatch_fullscreen(app, target);
        }
        MenuCommand::Capture { mode, delay } => match delay {
            DelayChoice::Configured => crate::dispatch_capture(app, mode),
            DelayChoice::Once(delay_ms) => crate::dispatch_capture_with_delay(app, mode, delay_ms),
        },
        // Dock 点击在 `front` 里处理；legacy 托盘不会产生该命令。
        MenuCommand::Reopen => {}
    }
}

fn build_menu(app: &AppHandle) -> tauri::Result<Menu<tauri::Wry>> {
    let state = menu_state_from_app(app);
    remember_layout(&layout_signature(&state));
    render_menu(app, &menu::tray_menu(&state))
}

fn render_menu(app: &AppHandle, nodes: &[MenuNode]) -> tauri::Result<Menu<tauri::Wry>> {
    let items = render_nodes(app, nodes)?;
    let refs: Vec<&dyn IsMenuItem<tauri::Wry>> = items.iter().map(|item| item.as_ref()).collect();
    Menu::with_items(app, &refs)
}

fn render_nodes(
    app: &AppHandle,
    nodes: &[MenuNode],
) -> tauri::Result<Vec<Box<dyn IsMenuItem<tauri::Wry>>>> {
    let mut items: Vec<Box<dyn IsMenuItem<tauri::Wry>>> = Vec::new();
    for node in nodes {
        match node {
            MenuNode::Item(entry) => items.push(Box::new(MenuItem::with_id(
                app,
                entry.id.as_str(),
                &entry.label,
                entry.enabled,
                None::<&str>,
            )?)),
            MenuNode::Separator => items.push(Box::new(PredefinedMenuItem::separator(app)?)),
            MenuNode::Submenu(submenu) => {
                let children = render_nodes(app, &submenu.items)?;
                let refs: Vec<&dyn IsMenuItem<tauri::Wry>> =
                    children.iter().map(|item| item.as_ref()).collect();
                items.push(Box::new(Submenu::with_items(
                    app,
                    &submenu.label,
                    submenu.enabled,
                    &refs,
                )?));
            }
        }
    }
    Ok(items)
}

fn tray_icon_image() -> Result<Image<'static>, Box<dyn std::error::Error>> {
    #[cfg(target_os = "macos")]
    let bytes = include_bytes!("../icons/v2/tray-template.png").as_slice();
    #[cfg(not(target_os = "macos"))]
    let bytes = include_bytes!("../icons/v2/32x32.png").as_slice();
    Ok(Image::from_bytes(bytes)?)
}

/// native 托盘。Windows/macOS 的 TrayIcon 是主线程对象，必须由事件循环
/// 所在的线程持有；Linux 的 StatusNotifierItem 服务自带 D-Bus 线程。
#[cfg(not(target_os = "linux"))]
pub struct NativeTray {
    tray: tray_icon::TrayIcon,
}

#[cfg(target_os = "linux")]
pub struct NativeTray {
    tray: crate::system::tray_linux::LinuxTrayHandle,
}

#[cfg(not(target_os = "linux"))]
impl NativeTray {
    /// 用同一份菜单模型重建内容；Linux AppIndicator 菜单不可替换时
    /// tray-icon 会更新底层内容。
    pub fn refresh(&self, state: &MenuState) -> Result<(), String> {
        let menu = native_menu(&menu::tray_menu(state))?;
        self.tray.set_menu(Some(Box::new(menu)));
        Ok(())
    }
}

#[cfg(target_os = "linux")]
impl NativeTray {
    /// 把新状态交给 StatusNotifierItem 服务线程；服务已停止时返回错误。
    pub fn refresh(&self, state: &MenuState) -> Result<(), String> {
        self.tray.refresh(state)
    }
}

/// 构建 native 托盘；Linux 缺少 StatusNotifierWatcher、Windows/macOS 构建期
/// panic 都统一归一为 `Err` 交给调用方降级。
pub fn install_native_guarded(state: &MenuState) -> Result<NativeTray, String> {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| install_native(state))) {
        Ok(Ok(tray)) => Ok(tray),
        Ok(Err(error)) => Err(error),
        Err(payload) => Err(panic_message(payload.as_ref())),
    }
}

#[cfg(target_os = "linux")]
fn install_native(state: &MenuState) -> Result<NativeTray, String> {
    let tray = crate::system::tray_linux::install(state)?;
    Ok(NativeTray { tray })
}

#[cfg(not(target_os = "linux"))]
fn install_native(state: &MenuState) -> Result<NativeTray, String> {
    ensure_menu_event_bridge();
    let menu = native_menu(&menu::tray_menu(state))?;
    let icon = native_icon()?;
    let tray = tray_icon::TrayIconBuilder::new()
        .with_id(TRAY_ID)
        .with_icon(icon)
        .with_icon_as_template(cfg!(target_os = "macos"))
        .with_tooltip("Cropmark")
        .with_menu(Box::new(menu))
        .with_menu_on_left_click(true)
        .build()
        .map_err(|error| error.to_string())?;
    Ok(NativeTray { tray })
}

#[cfg(not(target_os = "linux"))]
fn ensure_menu_event_bridge() {
    static BRIDGE: AtomicBool = AtomicBool::new(false);
    if BRIDGE.swap(true, Ordering::SeqCst) {
        return;
    }
    tray_icon::menu::MenuEvent::set_event_handler(Some(|event: tray_icon::menu::MenuEvent| {
        menu::dispatch_id(event.id.0.as_str());
    }));
}

#[cfg(not(target_os = "linux"))]
fn native_menu(nodes: &[MenuNode]) -> Result<tray_icon::menu::Menu, String> {
    let items = native_items(nodes)?;
    let refs: Vec<&dyn tray_icon::menu::IsMenuItem> =
        items.iter().map(|item| item.as_ref()).collect();
    tray_icon::menu::Menu::with_items(&refs).map_err(|error| error.to_string())
}

#[cfg(not(target_os = "linux"))]
fn native_items(nodes: &[MenuNode]) -> Result<Vec<Box<dyn tray_icon::menu::IsMenuItem>>, String> {
    let mut items: Vec<Box<dyn tray_icon::menu::IsMenuItem>> = Vec::new();
    for node in nodes {
        match node {
            MenuNode::Item(entry) => items.push(Box::new(tray_icon::menu::MenuItem::with_id(
                entry.id.clone(),
                entry.label.clone(),
                entry.enabled,
                None,
            ))),
            MenuNode::Separator => {
                items.push(Box::new(tray_icon::menu::PredefinedMenuItem::separator()))
            }
            MenuNode::Submenu(submenu) => {
                let children = native_items(&submenu.items)?;
                let refs: Vec<&dyn tray_icon::menu::IsMenuItem> =
                    children.iter().map(|item| item.as_ref()).collect();
                let built = tray_icon::menu::Submenu::with_items(
                    submenu.label.clone(),
                    submenu.enabled,
                    &refs,
                )
                .map_err(|error| error.to_string())?;
                items.push(Box::new(built));
            }
        }
    }
    Ok(items)
}

#[cfg(not(target_os = "linux"))]
fn native_icon() -> Result<tray_icon::Icon, String> {
    #[cfg(target_os = "macos")]
    let bytes = include_bytes!("../icons/v2/tray-template.png").as_slice();
    #[cfg(not(target_os = "macos"))]
    let bytes = include_bytes!("../icons/v2/32x32.png").as_slice();
    let image = image::load_from_memory(bytes).map_err(|error| error.to_string())?;
    let rgba = image.to_rgba8();
    let (width, height) = (rgba.width(), rgba.height());
    tray_icon::Icon::from_rgba(rgba.into_raw(), width, height).map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hotkeys::CaptureMode;
    use crate::system::menu::MenuState;

    fn action(mode: CaptureMode, delay: DelayChoice) -> MenuAction {
        MenuAction { mode, delay }
    }

    #[test]
    fn main_items_use_configured_delay() {
        assert_eq!(
            menu_action("capture-region"),
            Some(action(CaptureMode::Region, DelayChoice::Configured))
        );
        assert_eq!(
            menu_action("capture-window"),
            Some(action(CaptureMode::Window, DelayChoice::Configured))
        );
        assert_eq!(
            menu_action("capture-fullscreen"),
            Some(action(CaptureMode::Fullscreen, DelayChoice::Configured))
        );
    }

    #[test]
    fn fixed_delay_items_map_to_seconds() {
        for seconds in FIXED_DELAY_SECONDS {
            for (mode, token) in [
                (CaptureMode::Region, "region"),
                (CaptureMode::Window, "window"),
                (CaptureMode::Fullscreen, "fullscreen"),
            ] {
                let id = format!("capture-{token}-delay-{seconds}");
                assert_eq!(
                    menu_action(&id),
                    Some(action(mode, DelayChoice::Once(seconds * 1000))),
                    "{id}"
                );
            }
        }
    }

    #[test]
    fn configured_delay_items_use_configured_choice() {
        assert_eq!(
            menu_action("capture-region-delay-setting"),
            Some(action(CaptureMode::Region, DelayChoice::Configured))
        );
        assert_eq!(
            menu_action("capture-fullscreen-delay-setting"),
            Some(action(CaptureMode::Fullscreen, DelayChoice::Configured))
        );
    }

    #[test]
    fn tray_delay_menu_uses_region_once_ids() {
        for seconds in FIXED_DELAY_SECONDS {
            assert_eq!(
                menu_action(&format!("capture-region-delay-{seconds}")),
                Some(action(
                    CaptureMode::Region,
                    DelayChoice::Once(seconds * 1000)
                )),
            );
        }
    }

    #[test]
    fn non_capture_and_malformed_ids_are_ignored() {
        assert_eq!(menu_action("settings"), None);
        assert_eq!(menu_action("quit"), None);
        assert_eq!(menu_action("capture-delay"), None);
        assert_eq!(menu_action("capture-unknown-delay-3"), None);
        assert_eq!(menu_action("capture-region-delay-x"), None);
        assert_eq!(menu_action("capture-region-delay-"), None);
    }

    #[test]
    fn delay_once_label_is_just_the_duration() {
        assert_eq!(delay_once_label(3), "3 秒");
        assert_eq!(delay_once_label(5), "5 秒");
        assert_eq!(delay_once_label(10), "10 秒");
    }

    #[test]
    fn last_region_label_hints_when_no_record() {
        assert_eq!(last_region_label(true), "上次区域");
        assert_eq!(last_region_label(false), "上次区域（暂无记录）");
        assert!(last_region_label(false).contains("暂无记录"));
    }

    #[test]
    fn last_region_item_requires_a_record_only() {
        assert!(last_region_enabled(true));
        assert!(!last_region_enabled(false));
    }

    #[test]
    fn long_capture_entry_maps_to_long_capture_mode() {
        assert_eq!(
            menu_action(LONG_CAPTURE_ID),
            Some(action(CaptureMode::LongCapture, DelayChoice::Configured))
        );
        assert_eq!(
            menu_action("capture-long-delay-3"),
            Some(action(CaptureMode::LongCapture, DelayChoice::Once(3000)))
        );
    }

    #[test]
    fn clipboard_pin_id_is_not_parsed_as_a_capture_mode() {
        assert_eq!(menu_action(CLIPBOARD_PIN_ID), None);
    }

    #[test]
    fn recording_entry_visibility_follows_switch_and_activity() {
        assert!(!recording_item_visible(false, false));
        assert!(recording_item_visible(true, false));
        assert!(recording_item_visible(false, true));
        assert!(recording_item_visible(true, true));
    }

    #[test]
    fn recording_entry_switches_between_start_and_stop() {
        assert_eq!(recording_item_id(false), RECORDING_ID);
        assert_eq!(recording_item_id(true), RECORDING_STOP_ID);
        assert_eq!(recording_item_label(false), "录屏");
        assert_eq!(recording_item_label(true), "停止录屏并保存");
        assert_ne!(recording_item_label(false), recording_item_label(true));
    }

    #[test]
    fn recording_ids_are_not_parsed_as_capture_modes() {
        assert_eq!(menu_action(RECORDING_ID), None);
        assert_eq!(menu_action(RECORDING_STOP_ID), None);
        assert_eq!(menu_action("recording-delay-3"), None);
    }

    #[test]
    fn fullscreen_submenu_follows_the_toggle() {
        assert!(fullscreen_uses_submenu(true));
        assert!(!fullscreen_uses_submenu(false));
    }

    #[test]
    fn fullscreen_menu_ids_round_trip_monitor_keys() {
        assert_eq!(
            fullscreen_menu_choice("capture-fullscreen"),
            Some(FullscreenMenuChoice::Pointer)
        );
        assert_eq!(
            fullscreen_menu_choice(FULLSCREEN_ALL_ID),
            Some(FullscreenMenuChoice::All)
        );
        let key = r"\\.\DISPLAY1|0|0|1920|1080";
        let id = fullscreen_monitor_id(key);
        assert_eq!(
            fullscreen_menu_choice(&id),
            Some(FullscreenMenuChoice::Monitor(key.to_string()))
        );
        assert_eq!(menu_action(FULLSCREEN_ALL_ID), None);
        assert_eq!(menu_action(&id), None);
        assert_eq!(fullscreen_menu_choice("capture-fullscreen-mon-zz"), None);
    }

    #[test]
    fn fullscreen_screen_label_includes_index_and_pixels() {
        let label = fullscreen_screen_label(0, 1920, 1080);
        assert!(label.contains('1'));
        assert!(label.contains("1920"));
        assert!(label.contains("1080"));
    }

    #[test]
    fn exit_click_through_only_when_a_pin_is_click_through() {
        assert!(exit_click_through_visible(true));
        assert!(!exit_click_through_visible(false));
    }

    #[test]
    fn exit_click_through_id_is_not_parsed_as_a_capture_mode() {
        assert_eq!(menu_action(EXIT_CLICK_THROUGH_ID), None);
    }

    #[test]
    fn update_items_only_appear_when_expected() {
        assert!(download_update_visible(true));
        assert!(!download_update_visible(false));
    }

    #[test]
    fn update_item_ids_are_not_parsed_as_capture_modes() {
        assert_eq!(menu_action(CHECK_UPDATES_ID), None);
        assert_eq!(menu_action(DOWNLOAD_UPDATE_ID), None);
    }

    #[test]
    fn download_update_label_carries_the_version() {
        let label = download_update_label("0.3.37");
        assert!(label.contains("0.3.37"), "{label}");
        assert_ne!(label, download_update_label("0.3.38"));
    }

    #[test]
    fn last_region_id_is_not_parsed_as_a_capture_mode() {
        assert_eq!(menu_action(LAST_REGION_ID), None);
        assert_eq!(menu_action("capture-last-region-delay-3"), None);
    }

    #[test]
    fn unavailable_message_explains_hotkeys_and_exit_path() {
        let message = unavailable_message();
        assert!(message.contains("托盘"));
        assert!(message.contains("热键"));
        assert!(message.contains("退出"));
        assert!(!message.contains("错误"));
    }

    #[test]
    fn guard_install_passes_success_and_normalizes_errors() {
        assert!(guard_install(|| Ok(())).is_ok());
        assert_eq!(
            guard_install(|| Err("缺少 AppIndicator".into())),
            Err("缺少 AppIndicator".to_string())
        );
    }

    #[test]
    fn guard_install_treats_panics_as_unavailable_like_errors() {
        assert_eq!(
            guard_install(|| panic!("Failed to load appindicator3")),
            Err("Failed to load appindicator3".to_string())
        );
        assert_eq!(
            guard_install(|| std::panic::panic_any(String::from("动态库加载失败"))),
            Err("动态库加载失败".to_string())
        );
        assert_eq!(
            guard_install(|| std::panic::panic_any(42_u8)),
            Err("托盘构建过程发生 panic".to_string())
        );
    }

    #[test]
    fn menu_state_from_settings_keeps_capture_flags() {
        let mut settings = crate::settings::StoredSettings::default();
        settings.capture.long_capture = true;
        settings.capture.multi_monitor = false;
        settings.recording.enabled = true;
        settings.last_region = Some(crate::settings::LastRegion {
            x: 0,
            y: 0,
            width: 100,
            height: 100,
        });
        let state = MenuState::from_settings(&settings);
        assert!(state.long_capture);
        assert!(!state.multi_monitor);
        assert!(state.recording_enabled);
        assert!(state.has_last_region);
    }
}
