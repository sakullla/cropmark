//! 字体 egui 适配器：底层字节、系统 CJK 发现与共享缓存由 `cropmark_core::fonts` 提供。

use std::sync::Arc;

use egui::{FontData, FontDefinitions, FontFamily};

pub use cropmark_core::fonts::{
    bundled_cjk_font, bundled_latin_font, load_system_cjk, platform_cjk_candidates,
    release_system_cjk, system_cjk_font, FontCandidate, FontReport, LoadedFont, SharedFontVec,
    BUNDLED_CJK, BUNDLED_LATIN, CJK_FAMILY, CJK_FONT_ENV, LATIN_FAMILY, SYSTEM_CJK_FAMILY,
};

/// 装配字体并报告回退来源。不 panic：可选系统字体读取失败只记录 warning。
pub fn font_definitions() -> (FontDefinitions, FontReport) {
    font_definitions_with(load_system_cjk())
}

fn font_definitions_with(system: Option<LoadedFont>) -> (FontDefinitions, FontReport) {
    let mut definitions = FontDefinitions::default();
    let mut report = FontReport::default();

    definitions.font_data.insert(
        LATIN_FAMILY.to_owned(),
        Arc::new(FontData::from_static(BUNDLED_LATIN)),
    );
    definitions
        .families
        .entry(FontFamily::Proportional)
        .or_default()
        .insert(0, LATIN_FAMILY.to_owned());
    definitions
        .families
        .entry(FontFamily::Monospace)
        .or_default()
        .push(LATIN_FAMILY.to_owned());
    report.latin_registered = true;

    let mut cjk = FontData::from_static(BUNDLED_CJK);
    cjk.tweak.coords.push("wght", 425.0);
    definitions
        .font_data
        .insert(CJK_FAMILY.to_owned(), Arc::new(cjk));
    for family in [FontFamily::Proportional, FontFamily::Monospace] {
        definitions
            .families
            .entry(family)
            .or_default()
            .push(CJK_FAMILY.to_owned());
    }
    report.bundled_cjk = true;

    if let Some(loaded) = system {
        let blob: Arc<dyn AsRef<[u8]> + Send + Sync> = loaded.font.clone();
        definitions.font_data.insert(
            SYSTEM_CJK_FAMILY.to_owned(),
            Arc::new(FontData::from_blob(blob, loaded.face_index)),
        );
        for family in [FontFamily::Proportional, FontFamily::Monospace] {
            definitions
                .families
                .entry(family)
                .or_default()
                .push(SYSTEM_CJK_FAMILY.to_owned());
        }
        report.system_cjk = Some(loaded.path);
    }

    if let Ok(path) = std::env::var(CJK_FONT_ENV) {
        if !path.trim().is_empty()
            && report.system_cjk.as_deref() != Some(std::path::Path::new(&path))
        {
            report.warnings.push(format!(
                "{CJK_FONT_ENV}={path} was not readable; bundled CJK subset is still active"
            ));
        }
    }

    (definitions, report)
}

/// 安装到指定 egui 上下文。每个原生窗口有独立上下文，字体数据通过 `Arc` 共享。
pub fn install(context: &egui::Context) -> FontReport {
    let (definitions, report) = font_definitions();
    context.set_fonts(definitions);
    report
}
