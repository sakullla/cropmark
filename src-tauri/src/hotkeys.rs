//! 全局热键（R6）。
//!
//! 保留 0.3.48 的解析/校验/冲突文案，注册层使用独立的 `global-hotkey`：四个槽位（区域/窗口/全屏/剪贴板贴图）、符号键
//! 按物理键码注册、注销后重注册，注册失败回写设置页错误。
//!
//! 管理器由 winit 主线程持有。系统回调只投递按键 ID，主线程按当前注册表分发。

use std::collections::HashMap;

use global_hotkey::hotkey::{Code, HotKey, Modifiers};
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};
use serde::{Deserialize, Serialize};

use crate::i18n;

pub use cropmark_core::error::CaptureMode;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Hotkeys {
    pub region: String,
    pub window: String,
    pub fullscreen: String,
    /// R8 剪贴板贴图全局快捷键:可选绑定,默认空串(未绑定),不参与冲突检查。
    #[serde(default)]
    pub pin_clipboard: String,
    /// R8 重复上次选区全局快捷键:可选绑定,默认空串。
    #[serde(default)]
    pub repeat_last_region: String,
    /// R8 直接区域 OCR 取字全局快捷键:可选绑定,默认空串。
    #[serde(default)]
    pub direct_ocr: String,
    /// R8 长截图全局快捷键:可选绑定,默认空串。
    #[serde(default)]
    pub long_capture: String,
    /// R8 录屏全局快捷键:可选绑定,默认空串。
    #[serde(default)]
    pub recording: String,
    /// R8 隐藏/显示全部贴图全局快捷键:可选绑定,默认空串。
    #[serde(default)]
    pub toggle_pins: String,
}

impl Default for Hotkeys {
    fn default() -> Self {
        Self {
            region: "Alt+Shift+A".to_string(),
            window: "Alt+Shift+W".to_string(),
            fullscreen: "Alt+Shift+S".to_string(),
            pin_clipboard: String::new(),
            repeat_last_region: String::new(),
            direct_ocr: String::new(),
            long_capture: String::new(),
            recording: String::new(),
            toggle_pins: String::new(),
        }
    }
}

impl Hotkeys {
    pub fn get(&self, mode: CaptureMode) -> &str {
        match mode {
            CaptureMode::Region => &self.region,
            CaptureMode::Window => &self.window,
            CaptureMode::Fullscreen => &self.fullscreen,
            CaptureMode::LongCapture => &self.long_capture,
            CaptureMode::Recording => &self.recording,
        }
    }

    pub fn set(&mut self, mode: CaptureMode, value: String) {
        match mode {
            CaptureMode::Region => self.region = value,
            CaptureMode::Window => self.window = value,
            CaptureMode::Fullscreen => self.fullscreen = value,
            CaptureMode::LongCapture => self.long_capture = value.trim().to_string(),
            CaptureMode::Recording => self.recording = value.trim().to_string(),
        }
    }

    /// R8:剪贴板贴图热键(空串表示未绑定)。
    pub fn pin_clipboard(&self) -> &str {
        &self.pin_clipboard
    }

    pub fn set_pin_clipboard(&mut self, value: String) {
        self.pin_clipboard = value.trim().to_string();
    }

    pub fn repeat_last_region(&self) -> &str {
        &self.repeat_last_region
    }

    pub fn set_repeat_last_region(&mut self, value: String) {
        self.repeat_last_region = value.trim().to_string();
    }

    pub fn direct_ocr(&self) -> &str {
        &self.direct_ocr
    }

    pub fn set_direct_ocr(&mut self, value: String) {
        self.direct_ocr = value.trim().to_string();
    }

    pub fn long_capture(&self) -> &str {
        &self.long_capture
    }

    pub fn set_long_capture(&mut self, value: String) {
        self.long_capture = value.trim().to_string();
    }

    pub fn recording(&self) -> &str {
        &self.recording
    }

    pub fn set_recording(&mut self, value: String) {
        self.recording = value.trim().to_string();
    }

    pub fn toggle_pins(&self) -> &str {
        &self.toggle_pins
    }

    pub fn set_toggle_pins(&mut self, value: String) {
        self.toggle_pins = value.trim().to_string();
    }
}

/// 热键计划与错误的动作目标:三种采集模式 + 6 个可选全局效率动作(R8)。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HotkeyTarget {
    Capture(CaptureMode),
    ClipboardPin,
    RepeatLastRegion,
    DirectOcr,
    LongCapture,
    Recording,
    TogglePins,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HotkeyErrors {
    pub region: Option<String>,
    pub window: Option<String>,
    pub fullscreen: Option<String>,
    /// R8:仅在已绑定但无法注册时出现(未绑定不报错)。
    #[serde(default)]
    pub pin_clipboard: Option<String>,
    #[serde(default)]
    pub repeat_last_region: Option<String>,
    #[serde(default)]
    pub direct_ocr: Option<String>,
    #[serde(default)]
    pub long_capture: Option<String>,
    #[serde(default)]
    pub recording: Option<String>,
    #[serde(default)]
    pub toggle_pins: Option<String>,
}

impl HotkeyErrors {
    pub fn set(&mut self, target: HotkeyTarget, message: Option<String>) {
        match target {
            HotkeyTarget::Capture(CaptureMode::Region) => self.region = message,
            HotkeyTarget::Capture(CaptureMode::Window) => self.window = message,
            HotkeyTarget::Capture(CaptureMode::Fullscreen) => self.fullscreen = message,
            HotkeyTarget::Capture(CaptureMode::LongCapture) | HotkeyTarget::LongCapture => {
                self.long_capture = message
            }
            HotkeyTarget::Capture(CaptureMode::Recording) | HotkeyTarget::Recording => {
                self.recording = message
            }
            HotkeyTarget::ClipboardPin => self.pin_clipboard = message,
            HotkeyTarget::RepeatLastRegion => self.repeat_last_region = message,
            HotkeyTarget::DirectOcr => self.direct_ocr = message,
            HotkeyTarget::TogglePins => self.toggle_pins = message,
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
            repeat_last_region: self.repeat_last_region.as_deref().map(i18n::t),
            direct_ocr: self.direct_ocr.as_deref().map(i18n::t),
            long_capture: self.long_capture.as_deref().map(i18n::t),
            recording: self.recording.as_deref().map(i18n::t),
            toggle_pins: self.toggle_pins.as_deref().map(i18n::t),
        }
    }

    pub fn failed_count(&self) -> usize {
        [
            self.region.is_some(),
            self.window.is_some(),
            self.fullscreen.is_some(),
            self.pin_clipboard.is_some(),
            self.repeat_last_region.is_some(),
            self.direct_ocr.is_some(),
            self.long_capture.is_some(),
            self.recording.is_some(),
            self.toggle_pins.is_some(),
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
        "Insert" => Code::Insert,
        "F13" => Code::F13,
        "F14" => Code::F14,
        "F15" => Code::F15,
        "F16" => Code::F16,
        "F17" => Code::F17,
        "F18" => Code::F18,
        "F19" => Code::F19,
        "F20" => Code::F20,
        "F21" => Code::F21,
        "F22" => Code::F22,
        "F23" => Code::F23,
        "F24" => Code::F24,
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

/// PrintScreen 及 F13-F24 允许作为无修饰键的单键全局热键绑定（R8）。
fn allows_standalone_key(key: &str) -> bool {
    key.eq_ignore_ascii_case("PrintScreen")
        || matches!(
            key,
            "F13"
                | "F14"
                | "F15"
                | "F16"
                | "F17"
                | "F18"
                | "F19"
                | "F20"
                | "F21"
                | "F22"
                | "F23"
                | "F24"
        )
}

pub fn is_system_screenshot(hotkey: &ParsedHotkey) -> bool {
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
    // R8: 可选全局热键默认未绑定; 空值既不注册也不产生错误提示。
    for (target, raw) in [
        (HotkeyTarget::ClipboardPin, hotkeys.pin_clipboard()),
        (HotkeyTarget::RepeatLastRegion, hotkeys.repeat_last_region()),
        (HotkeyTarget::DirectOcr, hotkeys.direct_ocr()),
        (HotkeyTarget::LongCapture, hotkeys.long_capture()),
        (HotkeyTarget::Recording, hotkeys.recording()),
        (HotkeyTarget::TogglePins, hotkeys.toggle_pins()),
    ] {
        if !raw.trim().is_empty() {
            planned.push(plan_binding(target, raw, &mut seen));
        }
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
        Ok(parsed) if !parsed.has_modifier() && !allows_standalone_key(&parsed.key) => {
            PlannedBinding {
                target,
                display,
                hotkey: None,
                error: Some(modifier_error_key().to_string()),
            }
        }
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
    mut register: impl FnMut(HotKey, HotkeyTarget) -> Result<(), String>,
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
        if register(hotkey, item.target).is_err() {
            errors.set(item.target, Some("error.hotkey.register".to_string()));
        }
    }
    errors
}

/// Windows 的管理器持有消息窗口，创建、重注册与销毁必须在同一线程。
#[derive(Default)]
pub struct NativeHotkeys {
    manager: Option<GlobalHotKeyManager>,
    active: Vec<(HotKey, HotkeyTarget)>,
    temp: Vec<(HotKey, usize)>,
}

fn register_temp_with(
    temp: &mut Vec<(HotKey, usize)>,
    hotkey: HotKey,
    register: impl FnOnce(HotKey) -> Result<(), String>,
) -> Result<HotKey, String> {
    if let Some((_, count)) = temp
        .iter_mut()
        .find(|(existing, _)| existing.id() == hotkey.id())
    {
        *count += 1;
        return Ok(hotkey);
    }
    register(hotkey)?;
    temp.push((hotkey, 1));
    Ok(hotkey)
}

fn unregister_temp_with(
    temp: &mut Vec<(HotKey, usize)>,
    hotkey: HotKey,
    unregister: impl FnOnce(HotKey) -> Result<(), String>,
) {
    let Some(index) = temp
        .iter()
        .position(|(existing, _)| existing.id() == hotkey.id())
    else {
        return;
    };
    if temp[index].1 > 1 {
        temp[index].1 -= 1;
        return;
    }
    let (key, _) = temp.remove(index);
    if let Err(error) = unregister(key) {
        log::warn!("temporary global hotkey unregister failed: {error}");
    }
}

impl NativeHotkeys {
    pub fn new(dispatch: impl Fn(u32) + Send + Sync + 'static) -> Self {
        GlobalHotKeyEvent::set_event_handler(Some(move |event: GlobalHotKeyEvent| {
            if event.state == HotKeyState::Pressed {
                dispatch(event.id);
            }
        }));
        Self::default()
    }

    pub fn target(&self, id: u32) -> Option<HotkeyTarget> {
        self.active
            .iter()
            .find(|(key, _)| key.id() == id)
            .map(|(_, target)| *target)
    }

    fn ensure_manager(&mut self) -> Result<(), String> {
        if self.manager.is_none() {
            match GlobalHotKeyManager::new() {
                Ok(manager) => self.manager = Some(manager),
                Err(error) => {
                    log::warn!("global hotkey manager unavailable: {error}");
                    return Err(error.to_string());
                }
            }
        }
        Ok(())
    }

    /// 复用已有 `GlobalHotKeyManager` 注册会话级临时热键（如倒计时期间的 Escape），
    /// 避免在 Linux 额外派生 X11 线程或在 macOS 重复安装 Carbon 事件处理器。
    pub fn register_temp(&mut self, hotkey: HotKey) -> Result<HotKey, String> {
        self.ensure_manager()?;
        let manager = self.manager.as_ref();
        register_temp_with(&mut self.temp, hotkey, |key| {
            manager
                .ok_or_else(|| "global hotkey manager unavailable".to_owned())?
                .register(key)
                .map_err(|error| error.to_string())
        })
    }

    pub fn unregister_temp(&mut self, hotkey: HotKey) {
        let manager = self.manager.as_ref();
        unregister_temp_with(&mut self.temp, hotkey, |key| {
            if let Some(manager) = manager {
                manager.unregister(key).map_err(|error| error.to_string())
            } else {
                Ok(())
            }
        });
    }

    pub fn apply(&mut self, hotkeys: &Hotkeys) -> HotkeyErrors {
        self.unregister_active();
        let _ = self.ensure_manager();
        let manager = self.manager.as_ref();
        let errors = finalize_plan(plan_bindings(hotkeys), |key, target| {
            manager
                .ok_or_else(|| "global hotkey manager unavailable".to_owned())?
                .register(key)
                .map_err(|error| error.to_string())?;
            self.active.push((key, target));
            Ok(())
        });
        crate::context::set_hotkey_registration(hotkeys.clone(), errors.clone());
        log::info!("native hotkeys applied failed={}", errors.failed_count());
        errors
    }

    pub fn unregister_active(&mut self) {
        if let Some(manager) = &self.manager {
            for (key, _) in self.active.drain(..) {
                if let Err(error) = manager.unregister(key) {
                    log::warn!("global hotkey unregister failed: {error}");
                }
            }
        }
    }

    pub fn unregister_all_temp(&mut self) {
        if let Some(manager) = &self.manager {
            for (key, _) in self.temp.drain(..) {
                if let Err(error) = manager.unregister(key) {
                    log::warn!("temporary global hotkey unregister failed: {error}");
                }
            }
        } else {
            self.temp.clear();
        }
    }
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
        "INSERT" | "INS" => "Insert".to_string(),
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

/// 三端托盘菜单项均以制表符将快捷键排到右侧展示，不注册原生菜单加速器，
/// 避免与全局热键重复触发（R8）：macOS 用 ⌃⌥⇧⌘ 符号，Windows/Linux 用可读组合名。
pub fn menu_item_title(title: &str, shortcut: &str) -> String {
    #[cfg(target_os = "macos")]
    let shown = menu_shortcut(shortcut);
    #[cfg(not(target_os = "macos"))]
    let shown = parse_hotkey(shortcut)
        .ok()
        .map(|parsed| parsed.to_display());
    if let Some(shown) = shown {
        return format!("{title}\t{shown}");
    }
    title.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hotkeys_parse_normalize_symbols_and_reserved_system_keys() {
        assert_eq!(menu_shortcut("Alt+Shift+A").as_deref(), Some("⌥⇧A"));
        assert_eq!(menu_shortcut("Ctrl+Alt+Shift+Super+P").as_deref(), Some("⌃⌥⇧⌘P"));
        assert_eq!(menu_shortcut(""), None);
        assert_eq!(menu_shortcut("Ctrl+Alt"), None);
        assert_eq!(menu_item_title("贴图", ""), "贴图");

        let parsed = parse_hotkey("alt+shift+a").unwrap();
        assert_eq!(parsed.to_display(), "Alt+Shift+A");
        let hotkey = parsed.to_hotkey().expect("global hotkey");
        assert_eq!(hotkey, HotKey::new(Some(Modifiers::ALT | Modifiers::SHIFT), Code::KeyA));
        assert_eq!(parse_hotkey(&hotkey.to_string()).unwrap(), parsed);

        for (accel, code) in [("Ctrl+[", Code::BracketLeft), ("Ctrl+/", Code::Slash), ("Ctrl+=", Code::Equal)] {
            let hk = parse_hotkey(accel).unwrap().to_hotkey().unwrap();
            assert_eq!(hk.key, code);
            assert_eq!(hk.mods, Modifiers::CONTROL);
        }

        for mode in CaptureMode::ALL {
            let p = parse_hotkey(Hotkeys::default().get(mode)).unwrap();
            assert!(!is_system_screenshot(&p));
        }
        for forbidden in ["Super+Shift+S", "Cmd+Shift+4", "Win+Shift+S"] {
            assert!(is_system_screenshot(&parse_hotkey(forbidden).unwrap()));
        }
        for allowed in ["PrintScreen", "Shift+PrintScreen"] {
            assert!(!is_system_screenshot(&parse_hotkey(allowed).unwrap()));
        }
    }

    #[test]
    fn hotkeys_plan_conflicts_optional_slots_and_temp_refcount() {
        let mut hotkeys = Hotkeys {
            region: "Alt+Shift+A".into(),
            window: "alt+shift+KeyA".into(),
            fullscreen: "Win+Shift+S".into(),
            ..Hotkeys::default()
        };
        hotkeys.set_pin_clipboard("Ctrl+Alt+P".into());
        hotkeys.set_repeat_last_region("PrintScreen".into());
        hotkeys.set_long_capture("Ctrl+Insert".into());
        hotkeys.set_recording("Alt+F13".into());
        hotkeys.set_toggle_pins("F24".into());

        let plan = plan_bindings(&hotkeys);
        let find = |target: HotkeyTarget| plan.iter().find(|i| i.target == target).unwrap();
        assert!(find(HotkeyTarget::Capture(CaptureMode::Region)).error.is_none());
        assert!(i18n::t(find(HotkeyTarget::Capture(CaptureMode::Window)).error.as_deref().unwrap()).contains("冲突"));
        assert!(i18n::t(find(HotkeyTarget::Capture(CaptureMode::Fullscreen)).error.as_deref().unwrap()).contains("系统截图"));
        assert_eq!(
            find(HotkeyTarget::ClipboardPin).hotkey,
            Some(HotKey::new(Some(Modifiers::CONTROL | Modifiers::ALT), Code::KeyP))
        );
        assert_eq!(
            find(HotkeyTarget::RepeatLastRegion).hotkey,
            Some(HotKey::new(Some(Modifiers::empty()), Code::PrintScreen))
        );
        assert_eq!(
            find(HotkeyTarget::TogglePins).hotkey,
            Some(HotKey::new(Some(Modifiers::empty()), Code::F24))
        );

        let mut bindings = NativeHotkeys::default();
        let errors = finalize_plan(plan_bindings(&Hotkeys::default()), |hk, target| {
            if hk.key == Code::KeyA {
                Err("already registered".into())
            } else {
                bindings.active.push((hk, target));
                Ok(())
            }
        });
        assert!(i18n::t(errors.region.as_deref().unwrap()).contains("无法注册"));
        assert!(errors.window.is_none());

        let mut temp = Vec::new();
        let esc = HotKey::new(None, Code::Escape);
        let (mut reg, mut unreg) = (0usize, 0usize);
        register_temp_with(&mut temp, esc, |_| { reg += 1; Ok(()) }).unwrap();
        register_temp_with(&mut temp, esc, |_| { reg += 1; Ok(()) }).unwrap();
        assert_eq!((reg, temp[0].1), (1, 2));
        unregister_temp_with(&mut temp, esc, |_| { unreg += 1; Ok(()) });
        assert_eq!((unreg, temp[0].1), (0, 1));
        unregister_temp_with(&mut temp, esc, |_| { unreg += 1; Ok(()) });
        assert_eq!(unreg, 1);
        assert!(temp.is_empty());
    }
}
