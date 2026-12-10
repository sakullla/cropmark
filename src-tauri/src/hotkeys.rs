//! 全局热键（R6）。
//!
//! 保留 0.3.48 的解析/校验/冲突文案，注册层从 `tauri-plugin-global-shortcut`
//! 换成独立的 `global-hotkey`：四个槽位（区域/窗口/全屏/剪贴板贴图）、符号键
//! 按物理键码注册、注销后重注册，注册失败回写设置页错误。
//!
//! 事件接收线程只做一次：读取 `GlobalHotKeyEvent`，按 id 找到动作后调用当前
//! 宿主安装的分发器。legacy 分发器使用 `AppHandle`，native 分发器投递
//! winit 用户事件。

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;

use global_hotkey::hotkey::{Code, HotKey, Modifiers};
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};
use serde::{Deserialize, Serialize};
use tauri::Manager;

use crate::i18n;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CaptureMode {
    Region,
    Window,
    Fullscreen,
    /// R1 手动滚动长截图:入口在托盘与选区壳(设置开关控制),无全局快捷键。
    LongCapture,
    /// R3 录屏:入口在托盘与选区壳(设置录屏开关控制),无全局快捷键。
    Recording,
}

impl CaptureMode {
    /// 可绑定全局快捷键的模式集合(R1 长截图与 R3 录屏无热键,不在此列)。
    pub const ALL: [CaptureMode; 3] = [Self::Region, Self::Window, Self::Fullscreen];
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Hotkeys {
    pub region: String,
    pub window: String,
    pub fullscreen: String,
    /// R8 剪贴板贴图全局快捷键:可选绑定,默认空串(未绑定),不参与冲突检查。
    #[serde(default)]
    pub pin_clipboard: String,
}

impl Default for Hotkeys {
    fn default() -> Self {
        Self {
            region: "Alt+Shift+A".to_string(),
            window: "Alt+Shift+W".to_string(),
            fullscreen: "Alt+Shift+S".to_string(),
            pin_clipboard: String::new(),
        }
    }
}

impl Hotkeys {
    pub fn get(&self, mode: CaptureMode) -> &str {
        match mode {
            CaptureMode::Region => &self.region,
            CaptureMode::Window => &self.window,
            CaptureMode::Fullscreen => &self.fullscreen,
            CaptureMode::LongCapture | CaptureMode::Recording => "",
        }
    }

    pub fn set(&mut self, mode: CaptureMode, value: String) {
        match mode {
            CaptureMode::Region => self.region = value,
            CaptureMode::Window => self.window = value,
            CaptureMode::Fullscreen => self.fullscreen = value,
            CaptureMode::LongCapture | CaptureMode::Recording => {}
        }
    }

    /// R8:剪贴板贴图热键(空串表示未绑定)。
    pub fn pin_clipboard(&self) -> &str {
        &self.pin_clipboard
    }

    pub fn set_pin_clipboard(&mut self, value: String) {
        self.pin_clipboard = value.trim().to_string();
    }
}

/// 热键计划与错误的动作目标:三种采集模式 + R8 剪贴板贴图(可选)。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HotkeyTarget {
    Capture(CaptureMode),
    ClipboardPin,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HotkeyErrors {
    pub region: Option<String>,
    pub window: Option<String>,
    pub fullscreen: Option<String>,
    /// R8:仅在已绑定但无法注册时出现(未绑定不报错)。
    pub pin_clipboard: Option<String>,
}

impl HotkeyErrors {
    pub fn set(&mut self, target: HotkeyTarget, message: Option<String>) {
        match target {
            HotkeyTarget::Capture(CaptureMode::Region) => self.region = message,
            HotkeyTarget::Capture(CaptureMode::Window) => self.window = message,
            HotkeyTarget::Capture(CaptureMode::Fullscreen) => self.fullscreen = message,
            HotkeyTarget::Capture(CaptureMode::LongCapture)
            | HotkeyTarget::Capture(CaptureMode::Recording) => {}
            HotkeyTarget::ClipboardPin => self.pin_clipboard = message,
        }
    }

    /// 存储的是词条键(见 `plan_bindings`):按当前语言解析为展示文案,
    /// 语言切换后已解析文案不会残留旧语言。
    pub fn localized(&self) -> Self {
        Self {
            region: self.region.as_deref().map(i18n::t),
            window: self.window.as_deref().map(i18n::t),
            fullscreen: self.fullscreen.as_deref().map(i18n::t),
            pin_clipboard: self.pin_clipboard.as_deref().map(i18n::t),
        }
    }

    pub fn failed_count(&self) -> usize {
        [
            self.region.is_some(),
            self.window.is_some(),
            self.fullscreen.is_some(),
            self.pin_clipboard.is_some(),
        ]
        .iter()
        .filter(|failed| **failed)
        .count()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ParsedHotkey {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub meta: bool,
    pub key: String,
}

impl ParsedHotkey {
    pub fn has_modifier(&self) -> bool {
        self.ctrl || self.alt || self.shift || self.meta
    }

    pub fn to_display(&self) -> String {
        let mut parts = Vec::new();
        if self.ctrl {
            parts.push("Ctrl");
        }
        if self.alt {
            parts.push("Alt");
        }
        if self.shift {
            parts.push("Shift");
        }
        if self.meta {
            parts.push("Super");
        }
        parts.push(self.key.as_str());
        parts.join("+")
    }

    /// 转换为 `global-hotkey` 的物理键码。符号键按其 US 布局物理位置映射，
    /// 因此 `[`、`]` 等键在非 US 布局上仍能触发同一物理按键。
    pub fn to_hotkey(&self) -> Option<HotKey> {
        let key = code_for_key(&self.key)?;
        let mods = modifiers_for(self);
        Some(HotKey::new(Some(mods), key))
    }
}

fn modifiers_for(parsed: &ParsedHotkey) -> Modifiers {
    let mut mods = Modifiers::empty();
    if parsed.ctrl {
        mods |= Modifiers::CONTROL;
    }
    if parsed.alt {
        mods |= Modifiers::ALT;
    }
    if parsed.shift {
        mods |= Modifiers::SHIFT;
    }
    if parsed.meta {
        mods |= Modifiers::SUPER;
    }
    mods
}

fn code_for_key(key: &str) -> Option<Code> {
    let code = match key {
        "[" => Code::BracketLeft,
        "]" => Code::BracketRight,
        ";" => Code::Semicolon,
        "'" => Code::Quote,
        "," => Code::Comma,
        "." => Code::Period,
        "/" => Code::Slash,
        "\\" => Code::Backslash,
        "-" => Code::Minus,
        "=" => Code::Equal,
        "`" => Code::Backquote,
        "Space" => Code::Space,
        "PrintScreen" => Code::PrintScreen,
        "Esc" => Code::Escape,
        "Up" => Code::ArrowUp,
        "Down" => Code::ArrowDown,
        "Left" => Code::ArrowLeft,
        "Right" => Code::ArrowRight,
        other if other.len() == 1 && other.chars().all(|ch| ch.is_ascii_alphabetic()) => {
            format!("Key{}", other.to_ascii_uppercase()).parse().ok()?
        }
        other if other.len() == 1 && other.chars().all(|ch| ch.is_ascii_digit()) => {
            format!("Digit{other}").parse().ok()?
        }
        other => other.parse().ok()?,
    };
    Some(code)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedBinding {
    pub target: HotkeyTarget,
    pub display: String,
    pub hotkey: Option<HotKey>,
    pub error: Option<String>,
}

pub fn parse_hotkey(input: &str) -> Result<ParsedHotkey, String> {
    let tokens: Vec<&str> = input
        .split('+')
        .map(str::trim)
        .filter(|token| !token.is_empty())
        .collect();
    if tokens.is_empty() {
        return Err("error.hotkey.invalid".to_string());
    }

    let mut parsed = ParsedHotkey {
        ctrl: false,
        alt: false,
        shift: false,
        meta: false,
        key: String::new(),
    };

    for token in tokens {
        match normalize_token(token) {
            Token::Ctrl => parsed.ctrl = true,
            Token::Alt => parsed.alt = true,
            Token::Shift => parsed.shift = true,
            Token::Meta => parsed.meta = true,
            Token::Key(key) => {
                if !parsed.key.is_empty() {
                    return Err("error.hotkey.invalid".to_string());
                }
                parsed.key = key;
            }
        }
    }

    if parsed.key.is_empty() {
        return Err("error.hotkey.invalid".to_string());
    }
    Ok(parsed)
}

pub fn is_system_screenshot(hotkey: &ParsedHotkey) -> bool {
    if hotkey.key.eq_ignore_ascii_case("PrintScreen") {
        return true;
    }
    if hotkey.meta && hotkey.shift && hotkey.key.eq_ignore_ascii_case("S") && !hotkey.alt {
        return true;
    }
    hotkey.meta && hotkey.shift && matches!(hotkey.key.as_str(), "3" | "4" | "5")
}

pub fn plan_bindings(hotkeys: &Hotkeys) -> Vec<PlannedBinding> {
    let mut seen: HashMap<ParsedHotkey, HotkeyTarget> = HashMap::new();
    let mut planned = Vec::new();

    for mode in CaptureMode::ALL {
        planned.push(plan_binding(
            HotkeyTarget::Capture(mode),
            hotkeys.get(mode),
            &mut seen,
        ));
    }
    // R8:剪贴板贴图热键默认未绑定;空值既不注册也不产生错误提示。
    if !hotkeys.pin_clipboard.trim().is_empty() {
        planned.push(plan_binding(
            HotkeyTarget::ClipboardPin,
            hotkeys.pin_clipboard(),
            &mut seen,
        ));
    }

    planned
}

fn plan_binding(
    target: HotkeyTarget,
    raw: &str,
    seen: &mut HashMap<ParsedHotkey, HotkeyTarget>,
) -> PlannedBinding {
    let raw = raw.trim();
    let display = if raw.is_empty() {
        String::new()
    } else {
        parse_hotkey(raw)
            .map(|parsed| parsed.to_display())
            .unwrap_or_else(|_| raw.to_string())
    };

    match parse_hotkey(raw) {
        Ok(parsed) if is_system_screenshot(&parsed) => PlannedBinding {
            target,
            display,
            hotkey: None,
            error: Some("error.hotkey.system".to_string()),
        },
        Ok(parsed) if !parsed.has_modifier() => PlannedBinding {
            target,
            display,
            hotkey: None,
            error: Some(modifier_error_key().to_string()),
        },
        Ok(parsed) => {
            if seen.contains_key(&parsed) {
                return PlannedBinding {
                    target,
                    display,
                    hotkey: None,
                    error: Some("error.hotkey.conflict".to_string()),
                };
            }
            let hotkey = parsed.to_hotkey();
            if hotkey.is_none() {
                return PlannedBinding {
                    target,
                    display,
                    hotkey: None,
                    error: Some("error.hotkey.invalid".to_string()),
                };
            }
            seen.insert(parsed, target);
            PlannedBinding {
                target,
                display,
                hotkey,
                error: None,
            }
        }
        Err(error) => PlannedBinding {
            target,
            display,
            hotkey: None,
            error: Some(error),
        },
    }
}

pub fn finalize_plan(
    plan: Vec<PlannedBinding>,
    mut register: impl FnMut(HotKey) -> Result<(), String>,
) -> HotkeyErrors {
    let mut errors = HotkeyErrors::default();
    for item in plan {
        if let Some(error) = item.error {
            errors.set(item.target, Some(error));
            continue;
        }
        let Some(hotkey) = item.hotkey else {
            continue;
        };
        if register(hotkey).is_err() {
            errors.set(item.target, Some("error.hotkey.register".to_string()));
        }
    }
    errors
}

type Dispatcher = Arc<dyn Fn(HotkeyTarget) + Send + Sync + 'static>;

static MANAGER: Mutex<Option<GlobalHotKeyManager>> = Mutex::new(None);
static ACTIVE: Mutex<Vec<HotKey>> = Mutex::new(Vec::new());
static TARGETS: Mutex<Vec<(u32, HotkeyTarget)>> = Mutex::new(Vec::new());
static DISPATCHER: Mutex<Option<Dispatcher>> = Mutex::new(None);
static LISTENER_STARTED: AtomicBool = AtomicBool::new(false);

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// 注册/重注册全部槽位。先注销上一轮热键，再按计划注册；失败项写入错误表。
pub fn apply_with(hotkeys: &Hotkeys, dispatcher: Dispatcher) -> HotkeyErrors {
    *lock(&DISPATCHER) = Some(dispatcher);
    ensure_listener();

    let plan = plan_bindings(hotkeys);
    let manager_ready = {
        let mut slot = lock(&MANAGER);
        if slot.is_none() {
            match GlobalHotKeyManager::new() {
                Ok(manager) => *slot = Some(manager),
                Err(error) => log::warn!("global hotkey manager unavailable: {error}"),
            }
        }
        slot.is_some()
    };
    if !manager_ready {
        return finalize_plan(plan, |_| {
            Err("global hotkey manager unavailable".to_string())
        });
    }

    let manager_slot = lock(&MANAGER);
    let manager = manager_slot.as_ref().expect("manager checked above");
    let previous = std::mem::take(&mut *lock(&ACTIVE));
    if !previous.is_empty() {
        if let Err(error) = manager.unregister_all(&previous) {
            log::warn!("global hotkey unregister failed: {error}");
        }
    }

    let mut registered = Vec::new();
    let errors = finalize_plan(plan, |hotkey| {
        manager
            .register(hotkey)
            .map_err(|error| error.to_string())?;
        registered.push(hotkey);
        Ok(())
    });

    let mut targets = Vec::new();
    for hotkey in &registered {
        if let Some(target) = target_for_hotkey(hotkeys, hotkey) {
            targets.push((hotkey.id(), target));
        }
    }
    *lock(&ACTIVE) = registered;
    *lock(&TARGETS) = targets;
    errors
}

fn ensure_listener() {
    if LISTENER_STARTED.swap(true, Ordering::SeqCst) {
        return;
    }
    let spawned = thread::Builder::new()
        .name("cropmark-hotkeys".into())
        .spawn(|| {
            let receiver = GlobalHotKeyEvent::receiver();
            while let Ok(event) = receiver.recv() {
                if event.state != HotKeyState::Pressed {
                    continue;
                }
                let target = lock(&TARGETS)
                    .iter()
                    .find(|(id, _)| *id == event.id)
                    .map(|(_, target)| *target);
                let dispatcher = lock(&DISPATCHER).clone();
                if let (Some(target), Some(dispatcher)) = (target, dispatcher) {
                    dispatcher(target);
                }
            }
        });
    if let Err(error) = spawned {
        log::warn!("global hotkey listener unavailable: {error}");
    }
}

/// legacy Tauri 壳：注册后把按下事件映射回现有采集/贴图入口。
pub fn apply_to_app(app: &tauri::AppHandle, hotkeys: &Hotkeys) -> HotkeyErrors {
    let dispatch_app = app.clone();
    let dispatcher: Dispatcher = Arc::new(move |target| dispatch_target(&dispatch_app, target));
    let errors = apply_with(hotkeys, dispatcher);

    if let Some(state) = app.try_state::<crate::settings::SessionState>() {
        *lock_settings(&state.hotkeys) = hotkeys.clone();
        *lock_settings(&state.hotkey_errors) = errors.clone();
    }
    log::info!("hotkeys applied failed={}", errors.failed_count());
    errors
}

/// native 壳：注册结果写入进程上下文，原生设置窗口据此显示可见失败项。
/// 没有 `SessionState`（纯 winit 宿主），legacy 路径保持不变。
pub fn apply_to_native(hotkeys: &Hotkeys, dispatcher: Dispatcher) -> HotkeyErrors {
    let errors = apply_with(hotkeys, dispatcher);
    crate::context::set_hotkey_registration(hotkeys.clone(), errors.clone());
    log::info!("native hotkeys applied failed={}", errors.failed_count());
    errors
}

fn lock_settings<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// 快捷键按下后的动作分发:R8 剪贴板贴图走开关感知入口(关闭时静默失效),
/// 其余仍走既有采集链路。
fn dispatch_target(app: &tauri::AppHandle, target: HotkeyTarget) {
    match target {
        HotkeyTarget::Capture(mode) => crate::dispatch_capture(app, mode),
        HotkeyTarget::ClipboardPin => crate::pin::pin_from_clipboard(app),
    }
}

fn target_for_hotkey(hotkeys: &Hotkeys, hotkey: &HotKey) -> Option<HotkeyTarget> {
    for mode in CaptureMode::ALL {
        if parse_hotkey(hotkeys.get(mode))
            .ok()
            .and_then(|parsed| parsed.to_hotkey())
            .as_ref()
            == Some(hotkey)
        {
            return Some(HotkeyTarget::Capture(mode));
        }
    }
    if parse_hotkey(hotkeys.pin_clipboard())
        .ok()
        .and_then(|parsed| parsed.to_hotkey())
        .as_ref()
        == Some(hotkey)
    {
        return Some(HotkeyTarget::ClipboardPin);
    }
    None
}

/// 退出时释放全部注册；失败只记日志。
pub fn unregister_active() {
    let slot = lock(&MANAGER);
    let Some(manager) = slot.as_ref() else {
        return;
    };
    let previous = std::mem::take(&mut *lock(&ACTIVE));
    if !previous.is_empty() {
        if let Err(error) = manager.unregister_all(&previous) {
            log::warn!("global hotkey unregister on exit failed: {error}");
        }
    }
    lock(&TARGETS).clear();
}

enum Token {
    Ctrl,
    Alt,
    Shift,
    Meta,
    Key(String),
}

fn normalize_token(token: &str) -> Token {
    match token.to_ascii_uppercase().as_str() {
        "CTRL" | "CONTROL" => Token::Ctrl,
        "ALT" | "OPTION" => Token::Alt,
        "SHIFT" => Token::Shift,
        "SUPER" | "META" | "CMD" | "COMMAND" | "WIN" | "WINDOWS" => Token::Meta,
        other => Token::Key(normalize_key(other)),
    }
}

fn normalize_key(token: &str) -> String {
    let upper = token.to_ascii_uppercase();
    if let Some(letter) = upper.strip_prefix("KEY") {
        if letter.len() == 1 && letter.chars().all(|ch| ch.is_ascii_alphabetic()) {
            return letter.to_string();
        }
    }
    if let Some(digit) = upper.strip_prefix("DIGIT") {
        if digit.len() == 1 && digit.chars().all(|ch| ch.is_ascii_digit()) {
            return digit.to_string();
        }
    }
    match upper.as_str() {
        "PRINTSCREEN" | "PRTSC" | "PRTSCN" => "PrintScreen".to_string(),
        "ESC" | "ESCAPE" => "Esc".to_string(),
        "ARROWUP" | "UP" => "Up".to_string(),
        "ARROWDOWN" | "DOWN" => "Down".to_string(),
        "ARROWLEFT" | "LEFT" => "Left".to_string(),
        "ARROWRIGHT" | "RIGHT" => "Right".to_string(),
        " " | "SPACE" | "SPACEBAR" => "Space".to_string(),
        other if other.len() == 1 => other.to_string(),
        other => title_case_key(other),
    }
}

fn title_case_key(token: &str) -> String {
    let mut chars = token.chars();
    match chars.next() {
        Some(first) => first.to_string() + &chars.as_str().to_ascii_lowercase(),
        None => String::new(),
    }
}

/// 无修饰键时的错误词条。macOS 用 Control / Option / Command,其它平台保持 Ctrl / Alt / Super。
fn modifier_error_key() -> &'static str {
    #[cfg(target_os = "macos")]
    {
        "error.hotkey.modifier_macos"
    }
    #[cfg(not(target_os = "macos"))]
    {
        "error.hotkey.modifier"
    }
}

/// 菜单右侧的热键。符号顺序与 Apple 一致:⌃ ⌥ ⇧ ⌘,然后是主键。
pub fn menu_shortcut(hotkey: &str) -> Option<String> {
    let parsed = parse_hotkey(hotkey).ok()?;
    let mut symbols = String::new();
    if parsed.ctrl {
        symbols.push('\u{2303}');
    }
    if parsed.alt {
        symbols.push('\u{2325}');
    }
    if parsed.shift {
        symbols.push('\u{21e7}');
    }
    if parsed.meta {
        symbols.push('\u{2318}');
    }
    symbols.push_str(&parsed.key);
    Some(symbols)
}

/// macOS 托盘项用制表符把热键顶到右侧,不注册菜单快捷键,避免和全局热键触发两次。
pub fn menu_item_title(title: &str, shortcut: &str) -> String {
    #[cfg(target_os = "macos")]
    if let Some(shown) = menu_shortcut(shortcut) {
        return format!("{title}\t{shown}");
    }
    title.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menu_shortcut_uses_macos_symbols_in_apple_order() {
        assert_eq!(menu_shortcut("Alt+Shift+A").as_deref(), Some("⌥⇧A"));
        assert_eq!(menu_shortcut("alt+shift+w").as_deref(), Some("⌥⇧W"));
        assert_eq!(
            menu_shortcut("Ctrl+Alt+Shift+Super+P").as_deref(),
            Some("⌃⌥⇧⌘P")
        );
        assert_eq!(menu_shortcut("Command+C").as_deref(), Some("⌘C"));
        assert_eq!(menu_shortcut(""), None);
        assert_eq!(menu_shortcut("   "), None);
        assert_eq!(menu_shortcut("Ctrl+Alt"), None);
    }

    #[test]
    fn menu_item_title_shows_shortcut_only_on_macos() {
        let title = menu_item_title("区域", "Alt+Shift+A");
        #[cfg(target_os = "macos")]
        assert_eq!(title, "区域\t⌥⇧A");
        #[cfg(not(target_os = "macos"))]
        assert_eq!(title, "区域");
        assert_eq!(menu_item_title("贴图", ""), "贴图");
    }

    #[test]
    fn modifier_error_names_keys_for_the_host_platform() {
        let text = i18n::t(modifier_error_key());
        assert!(text.contains("全局热键"), "{text}");
        #[cfg(target_os = "macos")]
        assert!(
            text.contains("Command") && text.contains("Option"),
            "{text}"
        );
        #[cfg(not(target_os = "macos"))]
        assert!(text.contains("Ctrl") && text.contains("Super"), "{text}");
    }

    #[test]
    fn defaults_are_alt_shift_aws() {
        let hotkeys = Hotkeys::default();
        assert_eq!(hotkeys.region, "Alt+Shift+A");
        assert_eq!(hotkeys.window, "Alt+Shift+W");
        assert_eq!(hotkeys.fullscreen, "Alt+Shift+S");
        for mode in CaptureMode::ALL {
            let parsed = parse_hotkey(hotkeys.get(mode)).expect("default must parse");
            assert!(parsed.alt && parsed.shift && !parsed.ctrl && !parsed.meta);
        }
    }

    #[test]
    fn defaults_do_not_take_system_screenshot_keys() {
        let hotkeys = Hotkeys::default();
        for mode in CaptureMode::ALL {
            let parsed = parse_hotkey(hotkeys.get(mode)).unwrap();
            assert!(
                !is_system_screenshot(&parsed),
                "{} collides with a system screenshot key",
                hotkeys.get(mode)
            );
        }
        for forbidden in [
            "Super+Shift+S",
            "Meta+Shift+3",
            "Cmd+Shift+4",
            "Command+Shift+5",
            "PrintScreen",
            "Shift+PrintScreen",
            "Alt+PrintScreen",
            "Win+Shift+S",
        ] {
            let parsed = parse_hotkey(forbidden).expect(forbidden);
            assert!(is_system_screenshot(&parsed), "{forbidden}");
        }
    }

    #[test]
    fn display_and_hotkey_roundtrip() {
        let parsed = parse_hotkey("alt+shift+a").unwrap();
        assert_eq!(parsed.to_display(), "Alt+Shift+A");
        let hotkey = parsed.to_hotkey().expect("global hotkey");
        assert_eq!(hotkey.mods, Modifiers::ALT | Modifiers::SHIFT);
        assert_eq!(hotkey.key, Code::KeyA);
        let again = parse_hotkey(&hotkey.to_string()).unwrap();
        assert_eq!(parsed, again);
    }

    #[test]
    fn symbol_keys_map_to_physical_codes() {
        let cases = [
            ("Ctrl+[", Code::BracketLeft),
            ("Ctrl+]", Code::BracketRight),
            ("Ctrl+;", Code::Semicolon),
            ("Ctrl+'", Code::Quote),
            ("Ctrl+,", Code::Comma),
            ("Ctrl+.", Code::Period),
            ("Ctrl+/", Code::Slash),
            ("Ctrl+-", Code::Minus),
            ("Ctrl+=", Code::Equal),
        ];
        for (accelerator, expected) in cases {
            let hotkey = parse_hotkey(accelerator)
                .unwrap_or_else(|error| panic!("{accelerator}: {error}"))
                .to_hotkey()
                .unwrap_or_else(|| panic!("{accelerator} should map to a key code"));
            assert_eq!(hotkey.key, expected, "{accelerator}");
            assert_eq!(hotkey.mods, Modifiers::CONTROL, "{accelerator}");
        }
    }

    #[test]
    fn default_accelerators_convert_to_global_hotkeys() {
        let hotkeys = Hotkeys::default();
        assert_eq!(
            parse_hotkey(&hotkeys.region).unwrap().to_hotkey().unwrap(),
            HotKey::new(Some(Modifiers::ALT | Modifiers::SHIFT), Code::KeyA)
        );
        assert_eq!(
            parse_hotkey(&hotkeys.window).unwrap().to_hotkey().unwrap(),
            HotKey::new(Some(Modifiers::ALT | Modifiers::SHIFT), Code::KeyW)
        );
    }

    #[test]
    fn duplicate_bindings_fail_later_action_without_panic() {
        let hotkeys = Hotkeys {
            region: "Alt+Shift+A".into(),
            window: "alt+shift+KeyA".into(),
            fullscreen: "Alt+Shift+S".into(),
            ..Hotkeys::default()
        };
        let plan = plan_bindings(&hotkeys);
        let window = plan
            .iter()
            .find(|item| item.target == HotkeyTarget::Capture(CaptureMode::Window))
            .unwrap();
        assert!(i18n::t(window.error.as_deref().unwrap()).contains("冲突"));
        assert!(window.hotkey.is_none());
        let region = plan
            .iter()
            .find(|item| item.target == HotkeyTarget::Capture(CaptureMode::Region))
            .unwrap();
        assert!(region.error.is_none());
    }

    #[test]
    fn registrar_conflict_records_error_and_does_not_panic() {
        let plan = plan_bindings(&Hotkeys::default());
        let errors = finalize_plan(plan, |hotkey| {
            if hotkey.key == Code::KeyA {
                Err("already registered".into())
            } else {
                Ok(())
            }
        });
        assert!(i18n::t(errors.region.as_deref().unwrap()).contains("无法注册"));
        assert!(errors.window.is_none());
        assert!(errors.fullscreen.is_none());
    }

    #[test]
    fn all_register_failures_still_return() {
        let plan = plan_bindings(&Hotkeys::default());
        let errors = finalize_plan(plan, |_| Err("no".into()));
        assert!(errors.region.is_some());
        assert!(errors.window.is_some());
        assert!(errors.fullscreen.is_some());
    }

    #[test]
    fn system_screenshot_plan_is_visible_failure() {
        let hotkeys = Hotkeys {
            region: "Win+Shift+S".into(),
            window: "Alt+Shift+W".into(),
            fullscreen: "Alt+Shift+S".into(),
            ..Hotkeys::default()
        };
        let plan = plan_bindings(&hotkeys);
        let region = plan
            .iter()
            .find(|item| item.target == HotkeyTarget::Capture(CaptureMode::Region))
            .unwrap();
        assert!(i18n::t(region.error.as_deref().unwrap()).contains("系统截图"));
        assert!(region.hotkey.is_none());
    }

    #[test]
    fn clipboard_pin_hotkey_is_unbound_by_default() {
        let hotkeys = Hotkeys::default();
        assert!(hotkeys.pin_clipboard().is_empty());
        let plan = plan_bindings(&hotkeys);
        assert!(plan
            .iter()
            .all(|item| item.target != HotkeyTarget::ClipboardPin));
        let errors = finalize_plan(plan, |_| Ok(()));
        assert!(errors.pin_clipboard.is_none());
    }

    #[test]
    fn clipboard_pin_hotkey_plans_and_resolves_when_bound() {
        let mut hotkeys = Hotkeys::default();
        hotkeys.set_pin_clipboard(" Ctrl+Alt+P ".into());
        assert_eq!(hotkeys.pin_clipboard(), "Ctrl+Alt+P");
        let plan = plan_bindings(&hotkeys);
        let item = plan
            .iter()
            .find(|item| item.target == HotkeyTarget::ClipboardPin)
            .expect("bound clipboard shortcut is planned");
        assert_eq!(item.display, "Ctrl+Alt+P");
        assert_eq!(
            item.hotkey,
            Some(HotKey::new(
                Some(Modifiers::CONTROL | Modifiers::ALT),
                Code::KeyP
            ))
        );
        assert!(item.error.is_none());
        assert_eq!(
            target_for_hotkey(&hotkeys, &item.hotkey.unwrap()),
            Some(HotkeyTarget::ClipboardPin)
        );
    }

    #[test]
    fn clipboard_pin_hotkey_conflicts_are_visible_failures() {
        let mut hotkeys = Hotkeys::default();
        hotkeys.set_pin_clipboard("Alt+Shift+A".into());
        let plan = plan_bindings(&hotkeys);
        let item = plan
            .iter()
            .find(|item| item.target == HotkeyTarget::ClipboardPin)
            .unwrap();
        assert!(i18n::t(item.error.as_deref().unwrap()).contains("冲突"));
        assert!(item.hotkey.is_none());

        hotkeys.set_pin_clipboard("PrintScreen".into());
        let item = plan_bindings(&hotkeys)
            .into_iter()
            .find(|item| item.target == HotkeyTarget::ClipboardPin)
            .unwrap();
        assert!(i18n::t(item.error.as_deref().unwrap()).contains("系统截图"));

        hotkeys.set_pin_clipboard("K".into());
        let item = plan_bindings(&hotkeys)
            .into_iter()
            .find(|item| item.target == HotkeyTarget::ClipboardPin)
            .unwrap();
        assert!(i18n::t(item.error.as_deref().unwrap()).contains("全局热键"));
    }

    #[test]
    fn hotkey_errors_localize_clipboard_pin_field() {
        let mut errors = HotkeyErrors::default();
        errors.set(
            HotkeyTarget::ClipboardPin,
            Some("error.hotkey.conflict".into()),
        );
        let localized = errors.localized();
        assert!(localized.pin_clipboard.as_deref().unwrap().contains("冲突"));
        assert!(localized.region.is_none());
    }

    /// R3:录屏入口没有热键槽位,也不进入热键计划/错误表。
    #[test]
    fn recording_mode_has_no_hotkey_slot() {
        let mut hotkeys = Hotkeys::default();
        assert_eq!(hotkeys.get(CaptureMode::Recording), "");
        hotkeys.set(CaptureMode::Recording, "Ctrl+Alt+R".into());
        assert_eq!(hotkeys.region, "Alt+Shift+A");
        assert_eq!(hotkeys.window, "Alt+Shift+W");
        assert_eq!(hotkeys.fullscreen, "Alt+Shift+S");
        assert!(!CaptureMode::ALL.contains(&CaptureMode::Recording));
        assert!(plan_bindings(&hotkeys)
            .iter()
            .all(|item| item.target != HotkeyTarget::Capture(CaptureMode::Recording)));

        let mut errors = HotkeyErrors::default();
        errors.set(
            HotkeyTarget::Capture(CaptureMode::Recording),
            Some("error.hotkey.conflict".into()),
        );
        assert!(errors.region.is_none());
        assert!(errors.window.is_none());
        assert!(errors.fullscreen.is_none());
        assert!(errors.pin_clipboard.is_none());
    }
}
