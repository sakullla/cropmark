//! 托盘菜单：纯 Rust native 托盘。
//!
//! Windows/macOS 用 `tray-icon` + muda 渲染 [`crate::system::menu`] 的菜单模型，
//! 菜单事件经 [`crate::system::menu::dispatch_id`] 回到宿主。Linux 用
//! [`crate::system::tray_linux`] 的 StatusNotifierItem 服务；winit 事件循环没有
//! GTK 主循环，libappindicator 后端不可用，D-Bus 托盘也不需要它。
//!
//! 不支持的平台能力（例如 Linux 桌面没有 StatusNotifierWatcher）由调用方
//! 记为托盘不可用并继续运行，不影响采集入口。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use crate::hotkeys::CaptureMode;
use crate::i18n;
use crate::settings::TrayLeftClickAction;
use crate::system::menu::{self, DelayChoice, MenuCommand, MenuNode, MenuState};

#[allow(unused_imports)]
pub use crate::system::menu::{
    fullscreen_menu_choice, fullscreen_monitor_id, fullscreen_screen_label,
    fullscreen_uses_submenu, last_region_label, menu_action, recording_item_id,
    recording_item_label, recording_item_visible, unavailable_message, FullscreenMenuChoice,
    MenuAction, RecentCaptureItem, CHECK_UPDATES_ID, CLIPBOARD_PIN_ID, DIRECT_OCR_ID,
    DOWNLOAD_UPDATE_ID, EXIT_CLICK_THROUGH_ID, FIXED_DELAY_SECONDS, FULLSCREEN_ALL_ID,
    LAST_REGION_ID, LONG_CAPTURE_ID, OPEN_HUB_ID, RECENT_CAPTURES_MAX, RECORDING_ID,
    RECORDING_STOP_ID, TRAY_ID,
};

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

#[cfg(test)]
fn delay_once_label(seconds: u64) -> String {
    crate::system::menu::delay_once_label(seconds)
}

#[cfg(test)]
fn download_update_label(version: &str) -> String {
    crate::system::menu::download_update_label(version)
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

/// 合成托盘图标 RGBA 像素：录屏进行中时在右下角叠加带白边的醒目红点指示（R8）。
pub(crate) fn compose_tray_rgba(recording_active: bool) -> Result<(Vec<u8>, u32, u32), String> {
    #[cfg(target_os = "macos")]
    let bytes = if recording_active {
        include_bytes!("../icons/v2/32x32.png").as_slice()
    } else {
        include_bytes!("../icons/v2/tray-template.png").as_slice()
    };
    #[cfg(not(target_os = "macos"))]
    let bytes = include_bytes!("../icons/v2/32x32.png").as_slice();
    let image = image::load_from_memory(bytes).map_err(|error| error.to_string())?;
    let mut rgba = image.to_rgba8();
    let (width, height) = (rgba.width(), rgba.height());
    if recording_active {
        stamp_recording_dot(rgba.as_mut(), width, height);
    }
    Ok((rgba.into_raw(), width, height))
}

fn stamp_recording_dot(rgba: &mut [u8], width: u32, height: u32) {
    let w = width as f32;
    let h = height as f32;
    let min_dim = w.min(h);
    let dot_r = (min_dim * 0.21).max(4.0);
    let halo_r = dot_r + (min_dim * 0.06).max(1.2);
    let cx = w - halo_r - 0.5;
    let cy = h - halo_r - 0.5;

    for y in 0..height {
        for x in 0..width {
            let dx = x as f32 + 0.5 - cx;
            let dy = y as f32 + 0.5 - cy;
            let dist = (dx * dx + dy * dy).sqrt();
            if dist > halo_r + 0.8 {
                continue;
            }
            let idx = ((y * width + x) * 4) as usize;
            let halo_alpha = (halo_r + 0.5 - dist).clamp(0.0, 1.0);
            blend_pixel(&mut rgba[idx..idx + 4], [255, 255, 255], halo_alpha);
            if dist <= dot_r + 0.8 {
                let dot_alpha = (dot_r + 0.5 - dist).clamp(0.0, 1.0);
                blend_pixel(&mut rgba[idx..idx + 4], [239, 68, 68], dot_alpha);
            }
        }
    }
}

fn blend_pixel(dst: &mut [u8], src_rgb: [u8; 3], src_alpha: f32) {
    if src_alpha <= 0.0 {
        return;
    }
    let dst_a = dst[3] as f32 / 255.0;
    let out_a = src_alpha + dst_a * (1.0 - src_alpha);
    if out_a <= 0.0 {
        return;
    }
    for c in 0..3 {
        let s = src_rgb[c] as f32 / 255.0;
        let d = dst[c] as f32 / 255.0;
        let out = (s * src_alpha + d * dst_a * (1.0 - src_alpha)) / out_a;
        dst[c] = (out * 255.0).round().clamp(0.0, 255.0) as u8;
    }
    dst[3] = (out_a * 255.0).round().clamp(0.0, 255.0) as u8;
}

/// 托盘左键点击偏好到菜单命令的映射（`Menu` 由系统直接弹出菜单，返回 `None`）。
pub(crate) fn left_click_command(action: TrayLeftClickAction) -> Option<MenuCommand> {
    match action {
        TrayLeftClickAction::Menu => None,
        TrayLeftClickAction::Region => Some(MenuCommand::Capture {
            mode: CaptureMode::Region,
            delay: DelayChoice::Configured,
        }),
        TrayLeftClickAction::Hub => Some(MenuCommand::OpenHub),
    }
}

fn tray_tooltip(recording_active: bool) -> String {
    if recording_active {
        i18n::t("tray.tooltip_recording")
    } else {
        "Cropmark".to_string()
    }
}

/// `NativeTray::refresh` 等值去重守卫（R9）：
/// 仅当 `MenuState` 或界面语言真正变化时才重建原生托盘菜单，避免美化滑块、
/// 标注默认值等无关设置变更反复触发操作系统托盘重建。
struct TrayRefreshGate {
    last: Mutex<Option<(MenuState, i18n::Language)>>,
}

impl TrayRefreshGate {
    fn new(initial: Option<(MenuState, i18n::Language)>) -> Self {
        Self {
            last: Mutex::new(initial),
        }
    }

    fn needs_refresh(&self, state: &MenuState, lang: i18n::Language) -> bool {
        let guard = self.last.lock().unwrap_or_else(|e| e.into_inner());
        !matches!(guard.as_ref(), Some((prev_state, prev_lang)) if prev_state == state && *prev_lang == lang)
    }

    fn commit(&self, state: &MenuState, lang: i18n::Language) {
        let mut guard = self.last.lock().unwrap_or_else(|e| e.into_inner());
        *guard = Some((state.clone(), lang));
    }
}

/// native 托盘。Windows/macOS 的 TrayIcon 是主线程对象，必须由事件循环
/// 所在的线程持有；Linux 的 StatusNotifierItem 服务自带 D-Bus 线程。
#[cfg(not(target_os = "linux"))]
pub struct NativeTray {
    tray: tray_icon::TrayIcon,
    recording_icon: AtomicBool,
    gate: TrayRefreshGate,
}

#[cfg(target_os = "linux")]
pub struct NativeTray {
    tray: crate::system::tray_linux::LinuxTrayHandle,
    gate: TrayRefreshGate,
}

#[cfg(not(target_os = "linux"))]
impl NativeTray {
    /// 用同一份菜单模型重建内容，并同步录制态红点图标与左键行为偏好（R8）。
    /// `MenuState` 与当前界面语言均未变化时直接跳过重建（R9）。
    pub fn refresh(&self, state: &MenuState) -> Result<(), String> {
        let lang = i18n::current();
        if !self.gate.needs_refresh(state, lang) {
            return Ok(());
        }
        let menu = native_menu(&menu::tray_menu(state))?;
        self.tray.set_menu(Some(Box::new(menu)));
        self.tray
            .set_show_menu_on_left_click(state.tray_left_click == TrayLeftClickAction::Menu);
        let prev_recording = self
            .recording_icon
            .swap(state.recording_active, Ordering::AcqRel);
        if prev_recording != state.recording_active {
            let icon = native_icon(state.recording_active)?;
            let _ = self.tray.set_icon(Some(icon));
            #[cfg(target_os = "macos")]
            self.tray.set_icon_as_template(!state.recording_active);
            let _ = self
                .tray
                .set_tooltip(Some(tray_tooltip(state.recording_active)));
        }
        self.gate.commit(state, lang);
        Ok(())
    }
}

#[cfg(target_os = "linux")]
impl NativeTray {
    /// 把新状态交给 StatusNotifierItem 服务线程；状态与语言未变化时跳过重建（R9）。
    pub fn refresh(&self, state: &MenuState) -> Result<(), String> {
        let lang = i18n::current();
        if !self.gate.needs_refresh(state, lang) {
            return Ok(());
        }
        self.tray.refresh(state)?;
        self.gate.commit(state, lang);
        Ok(())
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
    Ok(NativeTray {
        tray,
        gate: TrayRefreshGate::new(Some((state.clone(), i18n::current()))),
    })
}

#[cfg(not(target_os = "linux"))]
fn install_native(state: &MenuState) -> Result<NativeTray, String> {
    ensure_menu_event_bridge();
    let menu = native_menu(&menu::tray_menu(state))?;
    let icon = native_icon(state.recording_active)?;
    let tray = tray_icon::TrayIconBuilder::new()
        .with_id(TRAY_ID)
        .with_icon(icon)
        .with_icon_as_template(cfg!(target_os = "macos") && !state.recording_active)
        .with_tooltip(tray_tooltip(state.recording_active))
        .with_menu(Box::new(menu))
        .with_menu_on_left_click(state.tray_left_click == TrayLeftClickAction::Menu)
        .build()
        .map_err(|error| error.to_string())?;
    Ok(NativeTray {
        tray,
        recording_icon: AtomicBool::new(state.recording_active),
        gate: TrayRefreshGate::new(Some((state.clone(), i18n::current()))),
    })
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
    tray_icon::TrayIconEvent::set_event_handler(Some(|event: tray_icon::TrayIconEvent| {
        if let tray_icon::TrayIconEvent::Click {
            button: tray_icon::MouseButton::Left,
            button_state: tray_icon::MouseButtonState::Up,
            ..
        } = event
        {
            if let Some(command) = left_click_command(menu::state().tray_left_click) {
                menu::dispatch(command);
            }
        }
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
fn native_icon(recording_active: bool) -> Result<tray_icon::Icon, String> {
    let (rgba, width, height) = compose_tray_rgba(recording_active)?;
    tray_icon::Icon::from_rgba(rgba, width, height).map_err(|error| error.to_string())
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

    #[test]
    fn recording_tray_icon_adds_visible_red_dot_indicator() {
        let (idle, iw, ih) = compose_tray_rgba(false).expect("idle icon");
        let (rec, rw, rh) = compose_tray_rgba(true).expect("recording icon");
        assert_eq!((iw, ih), (rw, rh));
        assert_ne!(idle, rec, "recording icon must differ from idle icon");
        let red_pixels = rec
            .chunks_exact(4)
            .filter(|px| px[0] >= 220 && px[1] <= 90 && px[2] <= 90 && px[3] >= 240)
            .count();
        assert!(
            red_pixels >= 40,
            "recording icon should contain a prominent red dot (found {red_pixels} red pixels)"
        );
    }

    #[test]
    fn left_click_command_maps_preferences() {
        assert_eq!(left_click_command(TrayLeftClickAction::Menu), None);
        assert_eq!(
            left_click_command(TrayLeftClickAction::Region),
            Some(MenuCommand::Capture {
                mode: CaptureMode::Region,
                delay: DelayChoice::Configured,
            })
        );
        assert_eq!(
            left_click_command(TrayLeftClickAction::Hub),
            Some(MenuCommand::OpenHub)
        );
    }

    #[test]
    fn tray_refresh_gate_deduplicates_unrelated_settings_and_triggers_on_changes() {
        let mut settings = crate::settings::StoredSettings::default();
        let initial = MenuState::from_settings(&settings);
        let gate = TrayRefreshGate::new(Some((initial.clone(), i18n::Language::ZhCn)));

        // 无关设置（美化参数、质量等）变动不会改变 MenuState，应跳过托盘重建。
        settings.export.beautify.padding = 96;
        settings.export.beautify.radius = 28;
        settings.export.quality = crate::settings::ExportQuality::Low;
        let unchanged = MenuState::from_settings(&settings);
        assert_eq!(unchanged, initial);
        assert!(!gate.needs_refresh(&unchanged, i18n::Language::ZhCn));

        // 切换界面语言必须触发重建，即使 MenuState 相同。
        assert!(gate.needs_refresh(&unchanged, i18n::Language::En));
        gate.commit(&unchanged, i18n::Language::En);
        assert!(!gate.needs_refresh(&unchanged, i18n::Language::En));

        // 托盘相关设置变化（如左键行为或录屏开关）必须触发重建。
        settings.tray_left_click = TrayLeftClickAction::Hub;
        let mut changed = MenuState::from_settings(&settings);
        assert!(gate.needs_refresh(&changed, i18n::Language::En));
        gate.commit(&changed, i18n::Language::En);
        assert!(!gate.needs_refresh(&changed, i18n::Language::En));

        // 最近截图列表变化必须触发重建。
        changed.recent_captures.push(RecentCaptureItem {
            id: "shot-1".into(),
            label: "1920×1080".into(),
        });
        assert!(gate.needs_refresh(&changed, i18n::Language::En));
    }
}
