//! 托盘/Dock 共用的菜单模型与动作解析。
//!
//! 这里不依赖 Tauri、muda 或 AppKit：legacy 壳把 [`MenuNode`] 渲染成 Tauri
//! 菜单，native 壳渲染成 muda/NSMenu，测试直接断言结构与 id。动作统一落到
//! [`MenuCommand`]，由各自宿主映射到现有采集/设置/退出链路。

use std::sync::{Arc, Mutex, OnceLock};

use crate::hotkeys::{self, CaptureMode, Hotkeys};
use crate::i18n;

pub const TRAY_ID: &str = "cropmark-tray";

/// 托盘"上次区域"直取(R6)的菜单 id。
pub const LAST_REGION_ID: &str = "capture-last-region";

/// R8 托盘「直接区域取字（OCR）」入口的菜单 id。
pub const DIRECT_OCR_ID: &str = "capture-direct-ocr";

/// R8 托盘「打开 Cropmark 主中心」入口的菜单 id。
pub const OPEN_HUB_ID: &str = "open-hub";

/// R1 托盘长截图入口的菜单 id(R9 去门控常开)。
pub const LONG_CAPTURE_ID: &str = "capture-long";

/// R8 托盘「从剪贴板贴图」入口的菜单 id(R9 去门控常开)。
pub const CLIPBOARD_PIN_ID: &str = "pin-from-clipboard";

/// R3 托盘录屏入口的菜单 id(受录屏开关门控)。
pub const RECORDING_ID: &str = "recording";

/// R3 托盘停止录屏并保存的菜单 id(存在活动录制时取代开始项)。
pub const RECORDING_STOP_ID: &str = "recording-stop";

/// R9 托盘「全部显示器」菜单 id。
pub const FULLSCREEN_ALL_ID: &str = "capture-fullscreen-all";

/// R2 托盘「退出贴图穿透」的菜单 id。
pub const EXIT_CLICK_THROUGH_ID: &str = "pin-exit-click-through";

/// R4 托盘「恢复刚关闭的贴图」的菜单 id。
pub const RESTORE_CLOSED_PIN_ID: &str = "pin-restore-closed";

/// R4 托盘「隐藏/显示全部贴图」的菜单 id。
pub const TOGGLE_ALL_PINS_ID: &str = "pin-toggle-all";

/// 托盘「检查更新」的菜单 id。
pub const CHECK_UPDATES_ID: &str = "check-updates";

/// 托盘「下载新版本 {version}」的菜单 id。
pub const DOWNLOAD_UPDATE_ID: &str = "download-update";

/// 一次性延时档位(秒)。
pub const FIXED_DELAY_SECONDS: [u64; 3] = [3, 5, 10];
/// 托盘「最近截图」子菜单展示上限（R8）。
pub const RECENT_CAPTURES_MAX: usize = 5;
const RECENT_COPY_PREFIX: &str = "recent-copy-";
const RECENT_PIN_PREFIX: &str = "recent-pin-";

/// 托盘一次性延时子菜单 id 与档位的解析结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DelayChoice {
    /// 使用设置中的延时(热键同源)。
    Configured,
    /// 本次截取覆盖为指定毫秒数。
    Once(u64),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MenuAction {
    pub mode: CaptureMode,
    pub delay: DelayChoice,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FullscreenMenuChoice {
    Pointer,
    All,
    Monitor(String),
}

/// 菜单项选择后的宿主无关动作。legacy 映射到 `AppHandle`，native 映射到
/// winit 用户事件；无法在 native 壳单独完成的抓取/更新动作在 capture-host
/// 与 updater 接入前只记录日志。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MenuCommand {
    Capture {
        mode: CaptureMode,
        delay: DelayChoice,
    },
    Fullscreen(FullscreenMenuChoice),
    LastRegion,
    DirectOcr,
    RecordingStart,
    RecordingStop,
    OpenHub,
    OpenSettings,
    OpenHistory,
    ClipboardPin,
    CheckUpdates,
    DownloadUpdate,
    ExitClickThrough,
    RestoreClosedPin,
    ToggleAllPins,
    /// 托盘「最近截图」子菜单快速复制指定历史条目（R8）。
    RecentCopy(String),
    /// 托盘「最近截图」子菜单快速贴图指定历史条目（R8）。
    RecentPin(String),
    /// macOS 点击 Dock 图标：前置已有产品窗口，没有则打开设置。
    Reopen,
    Quit,
}

/// 托盘「最近截图」子菜单单条摘要（R8）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecentCaptureItem {
    pub id: String,
    pub label: String,
}

/// 一个平台显示器的标识与像素尺寸。`key` 编码进全屏子菜单 id，必须能
/// 原样往返，因此使用十六进制 token 而非裸字符串。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MenuMonitor {
    pub key: String,
    pub width: u32,
    pub height: u32,
}

/// 构建菜单所需的动态状态。legacy 与 native 各自填充后交给同一模型。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MenuState {
    pub hotkeys: Hotkeys,
    pub delay_seconds: u32,
    pub has_last_region: bool,
    pub multi_monitor: bool,
    pub monitors: Vec<MenuMonitor>,
    pub long_capture: bool,
    pub recording_enabled: bool,
    pub recording_active: bool,
    pub click_through: bool,
    pub has_closed_pins: bool,
    pub pin_count: usize,
    pub pins_hidden: bool,
    pub known_update: Option<String>,
    pub tray_left_click: crate::settings::TrayLeftClickAction,
    pub recent_captures: Vec<RecentCaptureItem>,
}

impl MenuState {
    /// 只用持久化设置能确定的部分；运行时状态由宿主补充。
    pub fn from_settings(settings: &crate::settings::StoredSettings) -> Self {
        Self {
            hotkeys: settings.hotkeys.clone(),
            delay_seconds: settings.capture.delay_seconds,
            has_last_region: settings.last_region.is_some(),
            multi_monitor: settings.capture.multi_monitor,
            monitors: Vec::new(),
            long_capture: settings.capture.long_capture,
            recording_enabled: settings.recording.enabled,
            recording_active: false,
            click_through: false,
            has_closed_pins: false,
            pin_count: 0,
            pins_hidden: false,
            known_update: None,
            tray_left_click: settings.tray_left_click,
            recent_captures: Vec::new(),
        }
    }

    pub fn recording_visible(&self) -> bool {
        recording_item_visible(self.recording_enabled, self.recording_active)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MenuEntry {
    pub id: String,
    pub label: String,
    pub enabled: bool,
}

impl MenuEntry {
    pub fn new(id: impl Into<String>, label: impl Into<String>, enabled: bool) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            enabled,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MenuSubmenu {
    pub label: String,
    pub enabled: bool,
    pub items: Vec<MenuNode>,
}

impl MenuSubmenu {
    pub fn new(label: impl Into<String>, enabled: bool, items: Vec<MenuNode>) -> Self {
        Self {
            label: label.into(),
            enabled,
            items,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MenuNode {
    Item(MenuEntry),
    Submenu(MenuSubmenu),
    Separator,
}

fn item(id: impl Into<String>, label: impl Into<String>, enabled: bool) -> MenuNode {
    MenuNode::Item(MenuEntry::new(id, label, enabled))
}

fn separator() -> MenuNode {
    MenuNode::Separator
}

/// 无记录时菜单项禁用且标签即提示(禁用项无法点击,提示只能靠文案承载)。
pub fn last_region_label(has_region: bool) -> String {
    i18n::t(if has_region {
        "tray.last_region"
    } else {
        "tray.last_region_empty"
    })
}

/// R9:多屏开关开启时全屏是子菜单;关闭时保持单一「全屏」项(只抓指针屏)。
pub fn fullscreen_uses_submenu(multi_monitor: bool) -> bool {
    multi_monitor
}

/// R3:录屏菜单项可见性 = 开关开启,或已有活动录制。
pub fn recording_item_visible(enabled: bool, active: bool) -> bool {
    enabled || active
}

/// R3:录屏菜单项 id:空闲为「录屏」开始项,活动录制为「停止录屏并保存」项。
pub fn recording_item_id(active: bool) -> &'static str {
    if active {
        RECORDING_STOP_ID
    } else {
        RECORDING_ID
    }
}

/// R3:录屏菜单项文案;活动录制时提示停止并进入保存。
pub fn recording_item_label(active: bool) -> String {
    i18n::t(if active {
        "tray.record_stop"
    } else {
        "tray.record"
    })
}

pub(crate) fn download_update_label(version: &str) -> String {
    i18n::tp("updates.tray_download", &[("version", version)])
}

pub(crate) fn delay_once_label(seconds: u64) -> String {
    i18n::tp("tray.delay_once", &[("seconds", &seconds.to_string())])
}

pub fn fullscreen_monitor_id(key: &str) -> String {
    format!("capture-fullscreen-mon-{}", encode_monitor_token(key))
}

pub fn fullscreen_menu_choice(id: &str) -> Option<FullscreenMenuChoice> {
    if id == "capture-fullscreen" {
        return Some(FullscreenMenuChoice::Pointer);
    }
    if id == FULLSCREEN_ALL_ID {
        return Some(FullscreenMenuChoice::All);
    }
    let token = id.strip_prefix("capture-fullscreen-mon-")?;
    Some(FullscreenMenuChoice::Monitor(decode_monitor_token(token)?))
}

pub fn fullscreen_screen_label(index: usize, width: u32, height: u32) -> String {
    i18n::tp(
        "tray.fullscreen_screen",
        &[
            ("index", &(index + 1).to_string()),
            ("width", &width.to_string()),
            ("height", &height.to_string()),
        ],
    )
}

fn encode_monitor_token(key: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(key.len() * 2);
    for byte in key.bytes() {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

fn decode_monitor_token(token: &str) -> Option<String> {
    if token.is_empty() || token.len() % 2 != 0 {
        return None;
    }
    let bytes = token.as_bytes();
    let mut out = Vec::with_capacity(token.len() / 2);
    let mut index = 0;
    while index < bytes.len() {
        let hi = hex_value(bytes[index])?;
        let lo = hex_value(bytes[index + 1])?;
        out.push((hi << 4) | lo);
        index += 2;
    }
    String::from_utf8(out).ok()
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// 截取菜单 id → 动作;"设置"/"退出"等非截取项返回 None。
pub fn menu_action(id: &str) -> Option<MenuAction> {
    let rest = id.strip_prefix("capture-")?;
    let (mode_token, delay_token) = match rest.rsplit_once("-delay-") {
        Some((mode, delay)) => (mode, Some(delay)),
        None => (rest, None),
    };
    let mode = match mode_token {
        "region" => CaptureMode::Region,
        "window" => CaptureMode::Window,
        "fullscreen" => CaptureMode::Fullscreen,
        "long" => CaptureMode::LongCapture,
        _ => return None,
    };
    let delay = match delay_token {
        None | Some("setting") => DelayChoice::Configured,
        Some(token) => DelayChoice::Once(token.parse::<u64>().ok()? * 1000),
    };
    Some(MenuAction { mode, delay })
}

/// 菜单 id → 宿主无关动作。托盘、Dock 与测试共用同一解析。
pub fn parse_command(id: &str) -> Option<MenuCommand> {
    match id {
        OPEN_HUB_ID => return Some(MenuCommand::OpenHub),
        "settings" => return Some(MenuCommand::OpenSettings),
        "history" => return Some(MenuCommand::OpenHistory),
        LAST_REGION_ID => return Some(MenuCommand::LastRegion),
        DIRECT_OCR_ID => return Some(MenuCommand::DirectOcr),
        EXIT_CLICK_THROUGH_ID => return Some(MenuCommand::ExitClickThrough),
        RESTORE_CLOSED_PIN_ID => return Some(MenuCommand::RestoreClosedPin),
        TOGGLE_ALL_PINS_ID => return Some(MenuCommand::ToggleAllPins),
        CLIPBOARD_PIN_ID => return Some(MenuCommand::ClipboardPin),
        CHECK_UPDATES_ID => return Some(MenuCommand::CheckUpdates),
        DOWNLOAD_UPDATE_ID => return Some(MenuCommand::DownloadUpdate),
        RECORDING_ID => return Some(MenuCommand::RecordingStart),
        RECORDING_STOP_ID => return Some(MenuCommand::RecordingStop),
        "quit" => return Some(MenuCommand::Quit),
        _ => {}
    }
    if let Some(id) = id.strip_prefix(RECENT_COPY_PREFIX) {
        if !id.is_empty() {
            return Some(MenuCommand::RecentCopy(id.to_string()));
        }
    }
    if let Some(id) = id.strip_prefix(RECENT_PIN_PREFIX) {
        if !id.is_empty() {
            return Some(MenuCommand::RecentPin(id.to_string()));
        }
    }
    if let Some(choice) = fullscreen_menu_choice(id) {
        return Some(MenuCommand::Fullscreen(choice));
    }
    menu_action(id).map(|action| MenuCommand::Capture {
        mode: action.mode,
        delay: action.delay,
    })
}

/// 托盘主菜单结构（R8 扁平化布局）：高频截屏/取字/录屏、贴图管理与主中心直达，
/// 三端一致展示已绑定快捷键；`recording_visible`、`has_closed_pins`、`pin_count`
/// 与 `click_through` 等动态项按当前状态出现/消失；菜单 id 是重建后的唯一分发依据。
pub fn tray_menu(state: &MenuState) -> Vec<MenuNode> {
    let hotkeys = &state.hotkeys;
    let mut items = vec![
        item(
            "capture-region",
            hotkeys::menu_item_title(&i18n::t("tray.region"), &hotkeys.region),
            true,
        ),
        item(
            "capture-window",
            hotkeys::menu_item_title(&i18n::t("tray.window"), &hotkeys.window),
            true,
        ),
    ];
    if fullscreen_uses_submenu(state.multi_monitor) {
        items.push(fullscreen_submenu(state));
    } else {
        items.push(item(
            "capture-fullscreen",
            hotkeys::menu_item_title(&i18n::t("tray.fullscreen"), &hotkeys.fullscreen),
            true,
        ));
    }
    items.push(item(
        LAST_REGION_ID,
        hotkeys::menu_item_title(
            &last_region_label(state.has_last_region),
            hotkeys.repeat_last_region(),
        ),
        state.has_last_region,
    ));
    items.push(item(
        DIRECT_OCR_ID,
        hotkeys::menu_item_title(&i18n::t("tray.direct_ocr"), hotkeys.direct_ocr()),
        true,
    ));
    if state.long_capture {
        items.push(item(
            LONG_CAPTURE_ID,
            hotkeys::menu_item_title(&i18n::t("tray.long_capture"), hotkeys.long_capture()),
            true,
        ));
    }
    if state.recording_visible() {
        items.push(item(
            recording_item_id(state.recording_active),
            hotkeys::menu_item_title(
                &recording_item_label(state.recording_active),
                hotkeys.recording(),
            ),
            true,
        ));
    }
    items.push(delay_submenu(state));
    if let Some(recent) = recent_submenu(state) {
        items.push(recent);
    }

    items.push(separator());
    items.push(item(
        CLIPBOARD_PIN_ID,
        hotkeys::menu_item_title(&i18n::t("tray.pin_from_clipboard"), &hotkeys.pin_clipboard),
        true,
    ));
    if state.has_closed_pins {
        items.push(item(
            RESTORE_CLOSED_PIN_ID,
            i18n::t("tray.restore_closed_pin"),
            true,
        ));
    }
    if state.pin_count > 0 {
        items.push(item(
            TOGGLE_ALL_PINS_ID,
            hotkeys::menu_item_title(
                &i18n::t(if state.pins_hidden {
                    "tray.show_all_pins"
                } else {
                    "tray.hide_all_pins"
                }),
                hotkeys.toggle_pins(),
            ),
            true,
        ));
    }
    if state.click_through {
        items.push(item(
            EXIT_CLICK_THROUGH_ID,
            i18n::t("tray.exit_click_through"),
            true,
        ));
    }

    items.push(separator());
    items.push(item(OPEN_HUB_ID, i18n::t("tray.open_hub"), true));
    items.push(item("history", i18n::t("tray.history"), true));
    items.push(item("settings", i18n::t("tray.settings"), true));
    items.push(item(CHECK_UPDATES_ID, i18n::t("updates.tray_check"), true));
    if let Some(version) = state.known_update.as_deref() {
        items.push(item(
            DOWNLOAD_UPDATE_ID,
            download_update_label(version),
            true,
        ));
    }
    items.push(separator());
    items.push(item("quit", i18n::t("tray.quit"), true));
    items
}

/// macOS Dock 右键菜单（R8 对齐三端托盘高频入口与快捷键文案）：退出交给系统菜单，不重复放入。
pub fn dock_menu(state: &MenuState) -> Vec<MenuNode> {
    let hotkeys = &state.hotkeys;
    let mut items = vec![
        item(
            "capture-region",
            hotkeys::menu_item_title(&i18n::t("tray.region"), &hotkeys.region),
            true,
        ),
        item(
            "capture-window",
            hotkeys::menu_item_title(&i18n::t("tray.window"), &hotkeys.window),
            true,
        ),
    ];
    if fullscreen_uses_submenu(state.multi_monitor) {
        items.push(fullscreen_submenu(state));
    } else {
        items.push(item(
            "capture-fullscreen",
            hotkeys::menu_item_title(&i18n::t("tray.fullscreen"), &hotkeys.fullscreen),
            true,
        ));
    }
    items.push(item(
        LAST_REGION_ID,
        hotkeys::menu_item_title(
            &last_region_label(state.has_last_region),
            hotkeys.repeat_last_region(),
        ),
        state.has_last_region,
    ));
    items.push(item(
        DIRECT_OCR_ID,
        hotkeys::menu_item_title(&i18n::t("tray.direct_ocr"), hotkeys.direct_ocr()),
        true,
    ));
    if state.long_capture {
        items.push(item(
            LONG_CAPTURE_ID,
            hotkeys::menu_item_title(&i18n::t("tray.long_capture"), hotkeys.long_capture()),
            true,
        ));
    }
    if state.recording_visible() {
        items.push(item(
            recording_item_id(state.recording_active),
            hotkeys::menu_item_title(
                &recording_item_label(state.recording_active),
                hotkeys.recording(),
            ),
            true,
        ));
    }
    items.push(delay_submenu(state));
    if let Some(recent) = recent_submenu(state) {
        items.push(recent);
    }
    items.push(separator());
    items.push(item(
        CLIPBOARD_PIN_ID,
        hotkeys::menu_item_title(&i18n::t("tray.pin_from_clipboard"), &hotkeys.pin_clipboard),
        true,
    ));
    if state.has_closed_pins {
        items.push(item(
            RESTORE_CLOSED_PIN_ID,
            i18n::t("tray.restore_closed_pin"),
            true,
        ));
    }
    if state.pin_count > 0 {
        items.push(item(
            TOGGLE_ALL_PINS_ID,
            hotkeys::menu_item_title(
                &i18n::t(if state.pins_hidden {
                    "tray.show_all_pins"
                } else {
                    "tray.hide_all_pins"
                }),
                hotkeys.toggle_pins(),
            ),
            true,
        ));
    }
    if state.click_through {
        items.push(item(
            EXIT_CLICK_THROUGH_ID,
            i18n::t("tray.exit_click_through"),
            true,
        ));
    }
    items.push(separator());
    items.push(item(OPEN_HUB_ID, i18n::t("tray.open_hub"), true));
    items.push(item("history", i18n::t("tray.history"), true));
    items.push(item("settings", i18n::t("tray.settings"), true));
    items.push(item(CHECK_UPDATES_ID, i18n::t("updates.tray_check"), true));
    if let Some(version) = state.known_update.as_deref() {
        items.push(item(
            DOWNLOAD_UPDATE_ID,
            download_update_label(version),
            true,
        ));
    }
    items
}

fn fullscreen_submenu(state: &MenuState) -> MenuNode {
    let hotkeys = &state.hotkeys;
    let mut items = vec![item(
        "capture-fullscreen",
        hotkeys::menu_item_title(&i18n::t("tray.fullscreen_pointer"), &hotkeys.fullscreen),
        true,
    )];
    for (index, monitor) in state.monitors.iter().enumerate() {
        items.push(item(
            fullscreen_monitor_id(&monitor.key),
            fullscreen_screen_label(index, monitor.width, monitor.height),
            true,
        ));
    }
    items.push(item(
        FULLSCREEN_ALL_ID,
        i18n::t("tray.fullscreen_all"),
        true,
    ));
    MenuNode::Submenu(MenuSubmenu::new(i18n::t("tray.fullscreen"), true, items))
}

fn delay_seconds_choices(configured: u32) -> Vec<u64> {
    let mut choices = Vec::with_capacity(FIXED_DELAY_SECONDS.len() + 1);
    let configured = u64::from(configured);
    if configured > 0 && !FIXED_DELAY_SECONDS.contains(&configured) {
        choices.push(configured);
    }
    choices.extend(FIXED_DELAY_SECONDS);
    choices
}

fn delay_mode_submenu(mode_token: &str, label: String, seconds: &[u64]) -> MenuNode {
    let items = seconds
        .iter()
        .map(|&s| {
            item(
                format!("capture-{mode_token}-delay-{s}"),
                delay_once_label(s),
                true,
            )
        })
        .collect();
    MenuNode::Submenu(MenuSubmenu::new(label, true, items))
}

fn delay_submenu(state: &MenuState) -> MenuNode {
    let seconds = delay_seconds_choices(state.delay_seconds);
    let mut items = vec![
        delay_mode_submenu("region", i18n::t("tray.region"), &seconds),
        delay_mode_submenu("window", i18n::t("tray.window"), &seconds),
        delay_mode_submenu("fullscreen", i18n::t("tray.fullscreen"), &seconds),
    ];
    if state.long_capture {
        items.push(delay_mode_submenu(
            "long",
            i18n::t("tray.long_capture"),
            &seconds,
        ));
    }
    MenuNode::Submenu(MenuSubmenu::new(i18n::t("tray.delay"), true, items))
}

fn recent_submenu(state: &MenuState) -> Option<MenuNode> {
    if state.recent_captures.is_empty() {
        return None;
    }
    let slice = &state.recent_captures[..state.recent_captures.len().min(RECENT_CAPTURES_MAX)];
    let mut items: Vec<MenuNode> = slice
        .iter()
        .map(|entry| {
            item(
                format!("{RECENT_COPY_PREFIX}{}", entry.id),
                entry.label.clone(),
                true,
            )
        })
        .collect();
    items.push(separator());
    let pin_items: Vec<MenuNode> = slice
        .iter()
        .map(|entry| {
            item(
                format!("{RECENT_PIN_PREFIX}{}", entry.id),
                entry.label.clone(),
                true,
            )
        })
        .collect();
    items.push(MenuNode::Submenu(MenuSubmenu::new(
        i18n::t("tray.recent_pin_submenu"),
        true,
        pin_items,
    )));
    Some(MenuNode::Submenu(MenuSubmenu::new(
        i18n::t("tray.recent"),
        true,
        items,
    )))
}

/// R16:托盘构建失败时的用户可见提示。
pub fn unavailable_message() -> String {
    i18n::t("tray.unavailable")
}

type Handler = Arc<dyn Fn(MenuCommand) + Send + Sync + 'static>;

static HANDLER: OnceLock<Mutex<Option<Handler>>> = OnceLock::new();
static STATE: OnceLock<Mutex<Option<MenuState>>> = OnceLock::new();

fn handler_slot() -> &'static Mutex<Option<Handler>> {
    HANDLER.get_or_init(|| Mutex::new(None))
}

fn state_slot() -> &'static Mutex<Option<MenuState>> {
    STATE.get_or_init(|| Mutex::new(None))
}

/// 安装当前宿主的动作处理器；重复调用覆盖旧处理器。
pub fn install_handler(handler: Handler) -> bool {
    *handler_slot()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(handler);
    true
}

/// 记录当前菜单状态，供 Dock（点击时现建菜单）与托盘重建读取。
pub fn set_state(state: MenuState) {
    *state_slot()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(state);
}

/// 最近一次记录的菜单状态；原生壳启动早期可能尚未安装。
pub fn state() -> MenuState {
    state_slot()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
        .unwrap_or_default()
}

/// 分发宿主无关动作；未安装处理器时只记日志。
pub fn dispatch(command: MenuCommand) {
    let handler = handler_slot()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone();
    match handler {
        Some(handler) => handler(command),
        None => log::warn!("menu action ignored: no handler installed ({command:?})"),
    }
}

/// 按菜单 id 分发；未知 id 返回 false。
pub fn dispatch_id(id: &str) -> bool {
    match parse_command(id) {
        Some(command) => {
            dispatch(command);
            true
        }
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(nodes: &[MenuNode]) -> Vec<String> {
        nodes
            .iter()
            .map(|node| match node {
                MenuNode::Item(entry) => entry.id.clone(),
                MenuNode::Submenu(submenu) => submenu.label.clone(),
                MenuNode::Separator => "---".to_string(),
            })
            .collect()
    }

    fn find<'a>(nodes: &'a [MenuNode], id: &str) -> Option<&'a MenuEntry> {
        for node in nodes {
            match node {
                MenuNode::Item(entry) if entry.id == id => return Some(entry),
                MenuNode::Submenu(submenu) => {
                    if let Some(found) = find(&submenu.items, id) {
                        return Some(found);
                    }
                }
                _ => {}
            }
        }
        None
    }

    #[test]
    fn tray_menu_is_flattened_for_high_frequency_entries_and_hub() {
        let state = MenuState::default();
        let menu = tray_menu(&state);
        assert_eq!(
            ids(&menu),
            vec![
                "capture-region".to_string(),
                "capture-window".to_string(),
                "capture-fullscreen".to_string(),
                LAST_REGION_ID.to_string(),
                DIRECT_OCR_ID.to_string(),
                i18n::t("tray.delay"),
                "---".to_string(),
                CLIPBOARD_PIN_ID.to_string(),
                "---".to_string(),
                OPEN_HUB_ID.to_string(),
                "history".to_string(),
                "settings".to_string(),
                CHECK_UPDATES_ID.to_string(),
                "---".to_string(),
                "quit".to_string(),
            ]
        );
        // 顶层高频入口直接展示快捷键提示。
        let region = find(&menu, "capture-region").unwrap();
        assert!(region.label.contains('\t'), "region shortcut hint missing: {}", region.label);
        assert!(find(&menu, "quit").is_some_and(|entry| entry.enabled));
    }

    #[test]
    fn no_region_record_disables_last_region_with_hint() {
        let state = MenuState::default();
        let menu = tray_menu(&state);
        let entry = find(&menu, LAST_REGION_ID).unwrap();
        assert!(!entry.enabled);
        assert!(entry.label.contains("暂无记录"));
    }

    #[test]
    fn multi_monitor_turns_fullscreen_into_a_submenu() {
        let state = MenuState {
            multi_monitor: true,
            monitors: vec![
                MenuMonitor {
                    key: "left".into(),
                    width: 1920,
                    height: 1080,
                },
                MenuMonitor {
                    key: "right".into(),
                    width: 2560,
                    height: 1440,
                },
            ],
            ..MenuState::default()
        };
        let menu = tray_menu(&state);
        let fullscreen = menu
            .iter()
            .find_map(|node| match node {
                MenuNode::Submenu(submenu) if submenu.label == i18n::t("tray.fullscreen") => {
                    Some(submenu)
                }
                _ => None,
            })
            .expect("fullscreen submenu");
        assert_eq!(fullscreen.items.len(), 4);
        assert_eq!(ids(&fullscreen.items)[1], fullscreen_monitor_id("left"));
        assert_eq!(
            fullscreen_menu_choice(&fullscreen_monitor_id("right")),
            Some(FullscreenMenuChoice::Monitor("right".into()))
        );
    }

    #[test]
    fn recording_and_click_through_items_follow_runtime_state() {
        let idle = MenuState {
            recording_enabled: true,
            ..MenuState::default()
        };
        let menu = tray_menu(&idle);
        assert!(find(&menu, RECORDING_ID).is_some());
        assert!(find(&menu, RECORDING_STOP_ID).is_none());

        let active = MenuState {
            recording_enabled: false,
            recording_active: true,
            click_through: true,
            known_update: Some("0.3.49".into()),
            ..MenuState::default()
        };
        let menu = tray_menu(&active);
        assert!(find(&menu, RECORDING_STOP_ID).is_some());
        assert!(find(&menu, DOWNLOAD_UPDATE_ID)
            .unwrap()
            .label
            .contains("0.3.49"));
        assert!(find(&menu, EXIT_CLICK_THROUGH_ID).is_some());
    }

    #[test]
    fn long_capture_item_follows_setting() {
        let state = MenuState {
            long_capture: true,
            ..MenuState::default()
        };
        assert!(find(&tray_menu(&state), LONG_CAPTURE_ID).is_some());
        assert!(find(&tray_menu(&MenuState::default()), LONG_CAPTURE_ID).is_none());
    }

    #[test]
    fn dock_menu_aligns_with_tray_and_keeps_quit_on_the_system_menu() {
        let menu = dock_menu(&MenuState::default());
        let ids = ids(&menu);
        assert!(!ids.contains(&"quit".to_string()));
        assert!(ids.contains(&DIRECT_OCR_ID.to_string()));
        assert!(ids.contains(&OPEN_HUB_ID.to_string()));
        assert!(ids.contains(&"settings".to_string()));
        assert!(ids.contains(&"history".to_string()));
        assert!(ids.contains(&CHECK_UPDATES_ID.to_string()));
    }

    #[test]
    fn dock_optional_entries_follow_state() {
        let state = MenuState {
            multi_monitor: true,
            long_capture: true,
            has_last_region: true,
            recording_enabled: true,
            recording_active: true,
            click_through: true,
            known_update: Some("0.6.0".into()),
            ..MenuState::default()
        };
        let menu = dock_menu(&state);
        assert!(find(&menu, LONG_CAPTURE_ID).is_some());
        assert!(find(&menu, RECORDING_STOP_ID).is_some());
        assert!(find(&menu, EXIT_CLICK_THROUGH_ID).is_some());
        assert!(find(&menu, DOWNLOAD_UPDATE_ID)
            .unwrap()
            .label
            .contains("0.6.0"));
        let capture_fullscreen = find(&menu, "capture-fullscreen");
        assert!(
            capture_fullscreen.is_some(),
            "pointer entry lives in submenu"
        );
    }

    #[test]
    fn delay_submenu_exposes_region_window_fullscreen_and_recent_captures() {
        let state = MenuState {
            delay_seconds: 7,
            long_capture: true,
            recent_captures: (0..7)
                .map(|i| RecentCaptureItem {
                    id: format!("id-{i}"),
                    label: format!("Shot {i}"),
                })
                .collect(),
            ..MenuState::default()
        };
        let menu = tray_menu(&state);
        assert!(find(&menu, "capture-region-delay-3").is_some());
        assert!(find(&menu, "capture-region-delay-7").is_some());
        assert!(find(&menu, "capture-window-delay-5").is_some());
        assert!(find(&menu, "capture-fullscreen-delay-10").is_some());
        assert!(find(&menu, "capture-long-delay-3").is_some());

        // 最近截图最多展示 5 条，同时提供一键复制与贴图子菜单。
        assert!(find(&menu, "recent-copy-id-0").is_some());
        assert!(find(&menu, "recent-copy-id-4").is_some());
        assert!(find(&menu, "recent-copy-id-5").is_none());
        assert!(find(&menu, "recent-pin-id-0").is_some());
        assert_eq!(
            parse_command("recent-copy-id-0"),
            Some(MenuCommand::RecentCopy("id-0".into()))
        );
        assert_eq!(
            parse_command("recent-pin-id-0"),
            Some(MenuCommand::RecentPin("id-0".into()))
        );
    }

    #[test]
    fn parse_command_maps_tray_and_dock_ids() {
        assert_eq!(parse_command(OPEN_HUB_ID), Some(MenuCommand::OpenHub));
        assert_eq!(parse_command(DIRECT_OCR_ID), Some(MenuCommand::DirectOcr));
        assert_eq!(parse_command("settings"), Some(MenuCommand::OpenSettings));
        assert_eq!(parse_command("history"), Some(MenuCommand::OpenHistory));
        assert_eq!(parse_command("quit"), Some(MenuCommand::Quit));
        assert_eq!(
            parse_command(RECORDING_STOP_ID),
            Some(MenuCommand::RecordingStop)
        );
        assert_eq!(
            parse_command("capture-region-delay-5"),
            Some(MenuCommand::Capture {
                mode: CaptureMode::Region,
                delay: DelayChoice::Once(5000)
            })
        );
        assert_eq!(
            parse_command(FULLSCREEN_ALL_ID),
            Some(MenuCommand::Fullscreen(FullscreenMenuChoice::All))
        );
        assert_eq!(parse_command("capture-unknown"), None);
    }

    #[test]
    fn dispatch_scopes_to_installed_handler() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink = seen.clone();
        install_handler(Arc::new(move |command| {
            sink.lock().unwrap().push(command);
        }));
        assert!(dispatch_id("settings"));
        assert!(!dispatch_id("not-a-real-id"));
        assert_eq!(*seen.lock().unwrap(), vec![MenuCommand::OpenSettings]);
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
    fn pin_recovery_and_toggle_all_items_follow_state_and_parse() {
        let state = MenuState {
            has_closed_pins: true,
            pin_count: 2,
            pins_hidden: false,
            ..MenuState::default()
        };
        let menu = tray_menu(&state);
        assert!(find(&menu, RESTORE_CLOSED_PIN_ID).is_some());
        assert_eq!(
            find(&menu, TOGGLE_ALL_PINS_ID).map(|entry| entry.label.as_str()),
            Some(i18n::t("tray.hide_all_pins").as_str())
        );

        let hidden_state = MenuState {
            pin_count: 2,
            pins_hidden: true,
            ..MenuState::default()
        };
        let hidden_menu = tray_menu(&hidden_state);
        assert!(find(&hidden_menu, RESTORE_CLOSED_PIN_ID).is_none());
        assert_eq!(
            find(&hidden_menu, TOGGLE_ALL_PINS_ID).map(|entry| entry.label.as_str()),
            Some(i18n::t("tray.show_all_pins").as_str())
        );

        assert_eq!(
            parse_command(RESTORE_CLOSED_PIN_ID),
            Some(MenuCommand::RestoreClosedPin)
        );
        assert_eq!(
            parse_command(TOGGLE_ALL_PINS_ID),
            Some(MenuCommand::ToggleAllPins)
        );
    }
}
