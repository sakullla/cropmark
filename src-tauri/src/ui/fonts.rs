//! 字体装配。
//!
//! 拉丁字形随包分发（Inter，OFL，见 `assets/fonts/OFL.txt`），三平台字面一致；
//! 中文使用随包分发的 Noto Sans SC 子集（OFL），覆盖现有 i18n catalog 与命令
//! 名称中的全部字符，保证 CI/无中文字体系统也能稳定渲染。`CROPMARK_CJK_FONT`
//! 可指定备注、路径等动态文本的回退字体。默认自动查找系统中文字体。

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use egui::{FontData, FontDefinitions, FontFamily};

/// 随包 Inter 可变字体（由 `src/assets/fonts/inter-latin-wght.woff2` 转换）。
pub const BUNDLED_LATIN: &[u8] = include_bytes!("../../assets/fonts/InterVariable.ttf");
/// 随包 Noto Sans SC 子集，覆盖 i18n catalog 与骨架文案。
pub const BUNDLED_CJK: &[u8] = include_bytes!("../../assets/fonts/NotoSansSC-Subset.ttf");
pub const LATIN_FAMILY: &str = "Inter";
pub const CJK_FAMILY: &str = "CropmarkCJK";
pub const SYSTEM_CJK_FAMILY: &str = "CropmarkSystemCJK";
pub const CJK_FONT_ENV: &str = "CROPMARK_CJK_FONT";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FontCandidate {
    pub path: &'static str,
    pub face_index: u32,
}

/// 本机回退字体按优先级排列，始终排在随包子集之后。
pub fn platform_cjk_candidates() -> &'static [FontCandidate] {
    #[cfg(target_os = "macos")]
    {
        &[
            FontCandidate {
                path: "/System/Library/Fonts/Hiragino Sans GB.ttc",
                face_index: 0,
            },
            FontCandidate {
                path: "/System/Library/Fonts/Supplemental/Arial Unicode.ttf",
                face_index: 0,
            },
        ]
    }
    #[cfg(windows)]
    {
        &[
            FontCandidate {
                path: r"C:\Windows\Fonts\msyh.ttc",
                face_index: 0,
            },
            FontCandidate {
                path: r"C:\Windows\Fonts\msyh.ttf",
                face_index: 0,
            },
        ]
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        &[
            FontCandidate {
                path: "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
                face_index: 0,
            },
            FontCandidate {
                path: "/usr/share/fonts/truetype/wqy/wqy-microhei.ttc",
                face_index: 0,
            },
            FontCandidate {
                path: "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
                face_index: 0,
            },
        ]
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FontReport {
    pub latin_registered: bool,
    pub bundled_cjk: bool,
    pub system_cjk: Option<PathBuf>,
    pub warnings: Vec<String>,
}

/// 与 `egui::FontData::from_blob` 和 `annotate::raster` 共享的单一系统字体实例：
/// 底层只持有一次 `FontVec`（20+ MB 系统 CJK 字体只读入一次、零拷贝共享，闲置可释放）。
pub(crate) struct SharedFontVec(ab_glyph::FontVec);

impl SharedFontVec {
    pub(crate) fn font(&self) -> &ab_glyph::FontVec {
        &self.0
    }
}

impl AsRef<[u8]> for SharedFontVec {
    fn as_ref(&self) -> &[u8] {
        self.0.as_slice()
    }
}

impl std::fmt::Debug for SharedFontVec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SharedFontVec")
            .field("bytes", &self.0.as_slice().len())
            .finish()
    }
}

#[derive(Debug, Clone)]
struct LoadedFont {
    path: PathBuf,
    font: Arc<SharedFontVec>,
    face_index: u32,
}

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

    // The bundled subset defaults to Thin. Keep the axis available for headings.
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

/// 安装到指定 egui 上下文。每个原生窗口有独立上下文，字体数据通过 `Arc`
/// 共享，不重复解码。
pub fn install(context: &egui::Context) -> FontReport {
    let (definitions, report) = font_definitions();
    context.set_fonts(definitions);
    report
}

fn read_font(path: PathBuf, face_index: u32) -> Option<LoadedFont> {
    let bytes = std::fs::read(&path).ok()?;
    let font = ab_glyph::FontVec::try_from_vec_and_index(bytes, face_index).ok()?;
    Some(LoadedFont {
        path,
        font: Arc::new(SharedFontVec(font)),
        face_index,
    })
}

/// 进程内可回收的系统 CJK 字体缓存：所有 egui 窗口与 `annotate::raster`
/// 共享同一份 `Arc<Vec<u8>>`，无窗口闲置后可释放归还操作系统内存。
enum SystemFontCache {
    Unloaded,
    Loaded(LoadedFont),
    Unavailable,
}

impl SystemFontCache {
    fn release(&mut self) -> bool {
        if matches!(*self, Self::Loaded(_)) {
            *self = Self::Unloaded;
            return true;
        }
        false
    }

    #[cfg(test)]
    fn is_loaded(&self) -> bool {
        matches!(*self, Self::Loaded(_))
    }

    #[cfg(test)]
    fn load_with(&mut self, loader: impl FnOnce() -> Option<LoadedFont>) -> Option<LoadedFont> {
        match self {
            Self::Loaded(font) => return Some(font.clone()),
            Self::Unavailable => return None,
            Self::Unloaded => {}
        }
        match loader() {
            Some(font) => {
                *self = Self::Loaded(font.clone());
                Some(font)
            }
            None => {
                *self = Self::Unavailable;
                None
            }
        }
    }
}

static SYSTEM_FONT: Mutex<SystemFontCache> = Mutex::new(SystemFontCache::Unloaded);

fn fallback_raster_candidates() -> Vec<PathBuf> {
    let mut paths = Vec::new();
    #[cfg(windows)]
    if let Ok(windir) = std::env::var("WINDIR") {
        let fonts = PathBuf::from(windir).join("Fonts");
        paths.extend([
            fonts.join("msyh.ttc"),
            fonts.join("msyhbd.ttc"),
            fonts.join("msyhl.ttc"),
            fonts.join("simhei.ttf"),
            fonts.join("simsun.ttc"),
            fonts.join("arial.ttf"),
            fonts.join("segoeui.ttf"),
        ]);
    }
    #[cfg(target_os = "macos")]
    paths.extend([
        PathBuf::from("/System/Library/Fonts/PingFang.ttc"),
        PathBuf::from("/System/Library/Fonts/STHeiti Light.ttc"),
        PathBuf::from("/Library/Fonts/Arial Unicode.ttf"),
    ]);
    #[cfg(not(any(target_os = "macos", windows)))]
    paths.extend([
        PathBuf::from("/usr/share/fonts/truetype/noto/NotoSansCJK-Regular.ttc"),
        PathBuf::from("/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc"),
    ]);
    paths
}

fn probe_system_cjk() -> Option<LoadedFont> {
    if let Some(found) = platform_cjk_candidates()
        .iter()
        .find_map(|candidate| read_font(candidate.path.into(), candidate.face_index))
    {
        return Some(found);
    }
    for path in fallback_raster_candidates() {
        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        let mut chosen_index = None;
        for face_index in 0..6 {
            let Ok(face) = ab_glyph::FontRef::try_from_slice_and_index(&bytes, face_index) else {
                continue;
            };
            use ab_glyph::Font as _;
            if face.glyph_id('中').0 != 0 || face.glyph_id('A').0 != 0 {
                chosen_index = Some(face_index);
                break;
            }
        }
        if let Some(face_index) = chosen_index {
            if let Ok(font) = ab_glyph::FontVec::try_from_vec_and_index(bytes, face_index) {
                return Some(LoadedFont {
                    path,
                    font: Arc::new(SharedFontVec(font)),
                    face_index,
                });
            }
        }
    }
    None
}

fn load_system_cjk() -> Option<LoadedFont> {
    if let Some(font) = std::env::var_os(CJK_FONT_ENV).and_then(|path| read_font(path.into(), 0)) {
        return Some(font);
    }
    // A collection can exceed 20 MB. Share its backing storage across contexts
    // and annotation rasterization, and allow reclaiming it when idle.
    let cache = SYSTEM_FONT
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    match &*cache {
        SystemFontCache::Loaded(font) => return Some(font.clone()),
        SystemFontCache::Unavailable => return None,
        SystemFontCache::Unloaded => {}
    }
    drop(cache);

    let probed = probe_system_cjk();
    let mut cache = SYSTEM_FONT
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let SystemFontCache::Loaded(existing) = &*cache {
        return Some(existing.clone());
    }
    match probed {
        Some(font) => {
            *cache = SystemFontCache::Loaded(font.clone());
            Some(font)
        }
        None => {
            *cache = SystemFontCache::Unavailable;
            None
        }
    }
}

/// 共享系统字体实例，供 `annotate::raster` 复用同一份 20+ MB 内存。
pub(crate) fn system_cjk_font() -> Option<Arc<SharedFontVec>> {
    load_system_cjk().map(|font| font.font)
}

/// 释放缓存的系统大字体字节；下次建窗或栅格化文字时按需重新读取。
pub fn release_system_cjk() -> bool {
    let mut cache = SYSTEM_FONT
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    cache.release()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ab_glyph::Font as _;
    use egui::FontFamily;

    #[test]
    fn bundled_fonts_are_valid_and_cover_ui_text() {
        assert!(!BUNDLED_LATIN.is_empty());
        let latin = ab_glyph::FontArc::try_from_slice(BUNDLED_LATIN).expect("Inter font");
        assert!(latin.units_per_em().is_some_and(|units| units > 0.0));

        let cjk = ab_glyph::FontArc::try_from_slice(BUNDLED_CJK).expect("Noto subset");
        for character in ['设', '置', '历', '史', '原', '生', '窗', '口', '→', '·'] {
            assert_ne!(cjk.glyph_id(character).0, 0, "{character}");
        }
    }

    #[test]
    fn bundled_cjk_covers_every_catalog_character() {
        let catalog: serde_json::Value =
            serde_json::from_str(include_str!("../../i18n/catalog.json")).expect("catalog");
        let font = ab_glyph::FontArc::try_from_slice(BUNDLED_CJK).expect("Noto subset");
        let mut missing = Vec::new();
        for entry in catalog.as_object().expect("catalog object").values() {
            for value in entry.as_object().expect("entry object").values() {
                for character in value.as_str().expect("translation string").chars() {
                    if !character.is_whitespace() && font.glyph_id(character).0 == 0 {
                        missing.push(character);
                    }
                }
            }
        }
        missing.sort_unstable();
        missing.dedup();
        assert!(
            missing.is_empty(),
            "bundled Noto subset is missing catalog glyphs: {missing:?}"
        );
    }

    #[test]
    fn bundled_latin_and_cjk_are_registered_in_order() {
        let (definitions, report) = font_definitions_with(None);
        assert!(report.latin_registered);
        assert!(report.bundled_cjk);
        let proportional = &definitions.families[&FontFamily::Proportional];
        assert_eq!(proportional.first().map(String::as_str), Some(LATIN_FAMILY));
        assert_eq!(proportional.last().map(String::as_str), Some(CJK_FAMILY));
        assert!(proportional.len() >= 2);
        let monospace = &definitions.families[&FontFamily::Monospace];
        assert!(monospace.iter().any(|name| name == CJK_FAMILY));
        assert!(definitions.font_data.contains_key(CJK_FAMILY));
    }

    #[test]
    fn explicit_system_font_is_appended_after_bundled_subset() {
        let loaded = LoadedFont {
            path: PathBuf::from("/tmp/cjk.ttc"),
            font: Arc::new(SharedFontVec(
                ab_glyph::FontVec::try_from_vec_and_index(BUNDLED_CJK.to_vec(), 0).unwrap(),
            )),
            face_index: 0,
        };
        let (definitions, report) = font_definitions_with(Some(loaded));
        assert_eq!(
            report.system_cjk.as_deref(),
            Some(std::path::Path::new("/tmp/cjk.ttc"))
        );
        let proportional = &definitions.families[&FontFamily::Proportional];
        assert_eq!(
            proportional.last().map(String::as_str),
            Some(SYSTEM_CJK_FAMILY)
        );
        assert!(definitions.font_data.contains_key(SYSTEM_CJK_FAMILY));
    }

    #[test]
    fn local_fallback_uses_the_first_valid_collection_face() {
        let Some(candidate) = platform_cjk_candidates()
            .iter()
            .find(|candidate| std::path::Path::new(candidate.path).is_file())
        else {
            return;
        };
        let Some(font) = read_font(candidate.path.into(), candidate.face_index) else {
            return;
        };
        if font.font.font().glyph_id('湖').0 == 0 {
            return;
        }
        let ctx = egui::Context::default();
        ctx.set_fonts(font_definitions_with(Some(font)).0);
        let mut output = ctx.run_ui(Default::default(), |ui| {
            assert!(ui.fonts_mut(|fonts| fonts.has_glyph(&egui::FontId::proportional(14.0), '湖')));
        });
        output.textures_delta.clear();
    }

    #[test]
    fn candidates_always_include_a_regular_face() {
        for candidate in platform_cjk_candidates() {
            assert!(
                candidate.path.ends_with(".ttf")
                    || candidate.path.ends_with(".otf")
                    || candidate.path.ends_with(".ttc")
            );
            assert_eq!(candidate.face_index, 0);
        }
    }

    #[test]
    fn system_cjk_cache_shares_arc_and_reloads_after_release() {
        let Some(first) = system_cjk_font() else {
            return;
        };
        let second = system_cjk_font().expect("cached font");
        assert!(Arc::ptr_eq(&first, &second), "must share one backing Arc");

        // 使用独立局部缓存实例验证共享、释放与重载，避免并行测试共享全局静态缓存竞态。
        let mut cache = SystemFontCache::Unloaded;
        let mut loads = 0usize;
        let make_font = || {
            loads += 1;
            Some(LoadedFont {
                path: PathBuf::from("test-system-cjk.ttf"),
                font: Arc::new(SharedFontVec(
                    ab_glyph::FontVec::try_from_vec(BUNDLED_CJK.to_vec()).expect("bundled cjk"),
                )),
                face_index: 0,
            })
        };
        let a = cache.load_with(make_font).expect("first load");
        let b = cache.load_with(|| panic!("must hit cache")).expect("cached");
        assert!(Arc::ptr_eq(&a.font, &b.font));
        assert_eq!(loads, 1);
        assert!(cache.is_loaded());
        drop(a);
        drop(b);
        assert!(cache.release());
        assert!(!cache.is_loaded());
        assert!(!cache.release());
        let reloaded = cache
            .load_with(|| {
                loads += 1;
                Some(LoadedFont {
                    path: PathBuf::from("test-system-cjk.ttf"),
                    font: Arc::new(SharedFontVec(
                        ab_glyph::FontVec::try_from_vec(BUNDLED_CJK.to_vec()).expect("bundled cjk"),
                    )),
                    face_index: 0,
                })
            })
            .expect("reload after release");
        assert_eq!(loads, 2);
        assert!(cache.is_loaded());
        drop(reloaded);
    }
}
