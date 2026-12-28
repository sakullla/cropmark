//! 词条目录(R12):唯一词条表 `src-tauri/i18n/catalog.json`。

use std::collections::BTreeMap;
use std::sync::OnceLock;

use serde::Deserialize;

use super::Language;

#[derive(Debug, Clone, Deserialize)]
struct Entry {
    #[serde(rename = "zh-CN")]
    zh_cn: String,
    en: String,
}

type Table = BTreeMap<String, Entry>;

static CATALOG: OnceLock<Table> = OnceLock::new();

fn catalog() -> &'static Table {
    CATALOG.get_or_init(|| {
        serde_json::from_str(include_str!("../../../../i18n/catalog.json"))
            .expect("i18n catalog must be valid JSON")
    })
}

/// 指定语言的文案;该语言缺失或为空时回退另一种语言,两边都空时回退键名。
pub fn lookup(lang: Language, key: &str) -> String {
    match catalog().get(key) {
        Some(entry) => resolve(lang, &entry.zh_cn, &entry.en),
        None => key.to_string(),
    }
}

/// 回退规则的可测试入口:`primary` 为空时取 `other`,都为空时取键名由调用方处理。
pub fn resolve(lang: Language, zh_cn: &str, en: &str) -> String {
    let (primary, fallback) = match lang {
        Language::ZhCn => (zh_cn, en),
        Language::En => (en, zh_cn),
    };
    if !primary.trim().is_empty() {
        return primary.to_string();
    }
    if !fallback.trim().is_empty() {
        return fallback.to_string();
    }
    String::new()
}

/// 词条是否存在。
pub fn contains(key: &str) -> bool {
    catalog().contains_key(key)
}

/// 占位符替换:`{name}` → 参数值;未提供的占位符原样保留(不产生空白)。
pub fn substitute(template: &str, params: &[(&str, &str)]) -> String {
    let mut text = template.to_string();
    for (name, value) in params {
        text = text.replace(&format!("{{{name}}}"), value);
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_completeness_fallback_and_substitution() {
        assert!(!catalog().is_empty());
        let missing: Vec<&String> = catalog()
            .iter()
            .filter(|(_, entry)| entry.zh_cn.trim().is_empty() || entry.en.trim().is_empty())
            .map(|(key, _)| key)
            .collect();
        assert!(missing.is_empty(), "missing translations: {missing:?}");

        assert_eq!(resolve(Language::En, "中文", ""), "中文");
        assert_eq!(resolve(Language::ZhCn, "", "English"), "English");
        assert_eq!(resolve(Language::ZhCn, "", ""), "");
        assert_eq!(lookup(Language::ZhCn, "tray.capture"), "截取");
        assert_eq!(lookup(Language::En, "tray.capture"), "Capture");
        assert_eq!(lookup(Language::En, "nonexistent.key"), "nonexistent.key");

        assert_eq!(
            substitute("hi {name}, {missing}", &[("name", "Cropmark")]),
            "hi Cropmark, {missing}"
        );

        // Verify representative R1–R11 keys exist in both zh-CN and en
        for key in [
            "quick_access.action.keep",
            "quick_access.action.ocr",
            "preview.action.flip_h",
            "preview.action.always_on_top",
            "settings.preview.wheel_mode_label",
            "preview.tool.mosaic_brush",
            "preview.style.corner_radius",
            "preview.beautify.border_color",
            "settings.ocr.backend_label",
            "pin.menu.close_group",
            "settings.hotkeys.restore_closed_pin_label",
            "selection.hint.nudge_edges",
            "scroll.speed.label",
            "record.preview.window_title",
            "settings.export.export_1x_label",
            "settings.hotkeys.conflict_system_hint",
            "history.quicklook.title",
            "settings.region_tools.color_format",
            "settings.region_tools.selection_history",
        ] {
            assert!(contains(key), "missing i18n key: {key}");
            assert_ne!(lookup(Language::ZhCn, key), key);
            assert_ne!(lookup(Language::En, key), key);
        }

        // Verify original translations for pre-existing keys were not overwritten
        assert_eq!(lookup(Language::En, "pin.menu.ocr"), "Extract text (OCR)");
        assert_eq!(lookup(Language::En, "pin.menu.close_group"), "Close pin group");
    }

    #[test]
    fn catalog_raw_json_has_no_duplicate_top_level_keys() {
        use serde::de::{Deserializer, MapAccess, Visitor};
        use std::collections::HashSet;

        struct UniqueKeysVisitor;

        impl<'de> Visitor<'de> for UniqueKeysVisitor {
            type Value = Vec<String>;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a JSON object with unique top-level i18n keys")
            }

            fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
            where
                A: MapAccess<'de>,
            {
                let mut seen = HashSet::new();
                let mut duplicates = Vec::new();
                while let Some((key, _value)) = map.next_entry::<String, serde::de::IgnoredAny>()? {
                    if !seen.insert(key.clone()) {
                        duplicates.push(key);
                    }
                }
                Ok(duplicates)
            }
        }

        let raw = include_str!("../../../../i18n/catalog.json");
        let mut de = serde_json::Deserializer::from_str(raw);
        let duplicates = de
            .deserialize_map(UniqueKeysVisitor)
            .expect("catalog.json must be a valid JSON object");
        assert!(
            duplicates.is_empty(),
            "catalog.json contains duplicate top-level keys: {duplicates:?}"
        );
    }
}
