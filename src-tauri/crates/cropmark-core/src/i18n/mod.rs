//! 界面语言(R12,ADR-10):设置值 `system | zh-CN | en`,默认跟随系统。

pub mod catalog;

use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Language {
    #[serde(rename = "zh-CN")]
    ZhCn,
    #[serde(rename = "en")]
    En,
}

impl Language {
    pub fn tag(self) -> &'static str {
        match self {
            Self::ZhCn => "zh-CN",
            Self::En => "en",
        }
    }

    /// 由 BCP-47/环境变量形态的语言标签解析:以 `zh` 开头为中文,
    /// 其余(含未知)为英文;空标签返回 None。
    pub fn from_locale(tag: &str) -> Option<Self> {
        let normalized = tag.trim().replace('_', "-").to_ascii_lowercase();
        if normalized.is_empty() {
            return None;
        }
        if normalized.starts_with("zh") {
            Some(Self::ZhCn)
        } else {
            Some(Self::En)
        }
    }

    fn code(self) -> u8 {
        match self {
            Self::ZhCn => 1,
            Self::En => 2,
        }
    }
}

/// 设置值常量:仅允许这三种取值,未知值按 `system` 处理。
pub const SYSTEM_LANGUAGE: &str = "system";

static CURRENT: AtomicU8 = AtomicU8::new(0);
static DETECTED: OnceLock<Language> = OnceLock::new();

/// 设置值 → 解析后的语言;`system`/未知值按系统语言处理。
pub fn resolve_setting(setting: &str) -> Language {
    match setting.trim() {
        "zh-CN" | "zh" | "zh-Hans" | "zh-Hans-CN" => Language::ZhCn,
        "en" | "en-US" | "en-GB" => Language::En,
        _ => system_language(),
    }
}

/// 系统语言:检测失败时回退中文(现有界面与主要用户群)。
pub fn system_language() -> Language {
    *DETECTED.get_or_init(|| {
        os_locale()
            .and_then(|tag| Language::from_locale(&tag))
            .or_else(|| env_locale().and_then(|tag| Language::from_locale(&tag)))
            .unwrap_or(Language::ZhCn)
    })
}

pub fn set_language(lang: Language) {
    CURRENT.store(lang.code(), Ordering::Relaxed);
}

pub fn current() -> Language {
    match CURRENT.load(Ordering::Relaxed) {
        1 => Language::ZhCn,
        2 => Language::En,
        _ => default_language(),
    }
}

fn default_language() -> Language {
    #[cfg(any(test, feature = "test-default-zh"))]
    {
        // 单测默认中文,消息断言与旧行为一致;英文文案通过 `tr` 显式验证。
        Language::ZhCn
    }
    #[cfg(not(any(test, feature = "test-default-zh")))]
    {
        system_language()
    }
}

/// 当前语言的文案;缺失词条回退另一种语言,不允许空白。
pub fn t(key: &str) -> String {
    catalog::lookup(current(), key)
}

/// 当前语言且带 `{name}` 占位符参数的文案。
pub fn tp(key: &str, params: &[(&str, &str)]) -> String {
    catalog::substitute(&catalog::lookup(current(), key), params)
}

/// 指定语言的文案。
pub fn tr(lang: Language, key: &str) -> String {
    catalog::lookup(lang, key)
}

fn os_locale() -> Option<String> {
    #[cfg(windows)]
    {
        if let Some(tag) = windows_locale() {
            return Some(tag);
        }
    }
    #[cfg(target_os = "macos")]
    {
        if let Some(tag) = macos_locale() {
            return Some(tag);
        }
    }
    env_locale()
}

fn env_locale() -> Option<String> {
    for name in ["LC_ALL", "LC_MESSAGES", "LANG"] {
        if let Ok(value) = std::env::var(name) {
            let value = value.trim();
            if !value.is_empty() && value != "C" && value != "POSIX" {
                return Some(value.to_string());
            }
        }
    }
    None
}

#[cfg(windows)]
fn windows_locale() -> Option<String> {
    use windows::Win32::Globalization::GetUserDefaultLocaleName;
    let mut buffer = [0u16; 85];
    let written = unsafe { GetUserDefaultLocaleName(&mut buffer) };
    if written <= 1 {
        return None;
    }
    let text = String::from_utf16_lossy(&buffer[..(written as usize - 1)]);
    (!text.trim().is_empty()).then_some(text)
}

#[cfg(target_os = "macos")]
fn macos_locale() -> Option<String> {
    let languages = objc2_foundation::NSLocale::preferredLanguages();
    let first = languages.firstObject()?;
    let text = first.to_string();
    (!text.trim().is_empty()).then_some(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locale_resolution_setting_and_serde_roundtrip() {
        assert_eq!(Language::from_locale("zh-CN"), Some(Language::ZhCn));
        assert_eq!(Language::from_locale("zh_Hans_CN"), Some(Language::ZhCn));
        assert_eq!(Language::from_locale("en-US"), Some(Language::En));
        assert_eq!(Language::from_locale("fr-FR"), Some(Language::En));
        assert_eq!(Language::from_locale("  "), None);

        assert_eq!(resolve_setting("zh-CN"), Language::ZhCn);
        assert_eq!(resolve_setting(" en "), Language::En);
        assert_eq!(resolve_setting("system"), system_language());
        assert_eq!(resolve_setting("unknown"), system_language());

        assert_eq!(Language::ZhCn.tag(), "zh-CN");
        assert_eq!(Language::En.tag(), "en");
        assert_eq!(serde_json::to_string(&Language::ZhCn).unwrap(), "\"zh-CN\"");
        assert_eq!(serde_json::from_str::<Language>("\"en\"").unwrap(), Language::En);
    }
}
