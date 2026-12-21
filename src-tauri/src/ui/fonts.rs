//! 字体装配。
//!
//! 拉丁字形随包分发（Inter，OFL，见 `assets/fonts/OFL.txt`），三平台字面一致；
//! 中文使用随包分发的 Noto Sans SC 子集（OFL），覆盖现有 i18n catalog 与命令
//! 名称中的全部字符，保证 CI/无中文字体系统也能稳定渲染。`CROPMARK_CJK_FONT`
//! 可指定备注、路径等动态文本的回退字体。默认自动查找系统中文字体。

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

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
                path: "/System/Library/Fonts/PingFang.ttc",
                face_index: 0,
            },
            FontCandidate {
                path: "/System/Library/Fonts/Hiragino Sans GB.ttc",
                face_index: 0,
            },
            FontCandidate {
                path: "/System/Library/Fonts/STHeiti Medium.ttc",
                face_index: 0,
            },
            FontCandidate {
                path: "/System/Library/Fonts/STHeiti Light.ttc",
                face_index: 0,
            },
            FontCandidate {
                path: "/System/Library/Fonts/Supplemental/Songti.ttc",
                face_index: 0,
            },
            FontCandidate {
                path: "/System/Library/Fonts/Supplemental/Arial Unicode.ttf",
                face_index: 0,
            },
            FontCandidate {
                path: "/Library/Fonts/Arial Unicode.ttf",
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
        // R8: 移除不含汉字却会短路截胡的 DejaVuSans.ttf，覆盖 Debian/Ubuntu、Arch、
        // Fedora 与 openSUSE 主流 Noto CJK / SourceHan / WenQuanYi 发行版路径。
        &[
            FontCandidate {
                path: "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
                face_index: 0,
            },
            FontCandidate {
                path: "/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc",
                face_index: 0,
            },
            FontCandidate {
                path: "/usr/share/fonts/google-noto-cjk/NotoSansCJK-Regular.ttc",
                face_index: 0,
            },
            FontCandidate {
                path: "/usr/share/fonts/google-noto-sans-cjk-fonts/NotoSansCJK-Regular.ttc",
                face_index: 0,
            },
            FontCandidate {
                path: "/usr/share/fonts/truetype/noto/NotoSansCJK-Regular.ttc",
                face_index: 0,
            },
            FontCandidate {
                path: "/usr/share/fonts/opentype/noto/NotoSansSC-Regular.otf",
                face_index: 0,
            },
            FontCandidate {
                path: "/usr/share/fonts/noto-cjk/NotoSansSC-Regular.otf",
                face_index: 0,
            },
            FontCandidate {
                path: "/usr/share/fonts/adobe-source-han-sans/SourceHanSansSC-Regular.otf",
                face_index: 0,
            },
            FontCandidate {
                path: "/usr/share/fonts/adobe-source-han-sans-cn/SourceHanSansCN-Regular.otf",
                face_index: 0,
            },
            FontCandidate {
                path: "/usr/share/fonts/opentype/source-han-sans/SourceHanSansSC-Regular.otf",
                face_index: 0,
            },
            FontCandidate {
                path: "/usr/share/fonts/truetype/wqy/wqy-zenhei.ttc",
                face_index: 0,
            },
            FontCandidate {
                path: "/usr/share/fonts/wenquanyi/wqy-zenhei/wqy-zenhei.ttc",
                face_index: 0,
            },
            FontCandidate {
                path: "/usr/share/fonts/truetype/wqy/wqy-microhei.ttc",
                face_index: 0,
            },
            FontCandidate {
                path: "/usr/share/fonts/wenquanyi/wqy-microhei/wqy-microhei.ttc",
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

/// R8: 强制校验字体能实际解析并栅格化常用汉字（`glyph_id != 0` 且轮廓非空），
/// 彻底杜绝不含中文的西文字体或空轮廓占位面短路截胡系统 CJK 回退链。
pub(crate) fn font_supports_cjk<F: ab_glyph::Font>(font: &F) -> bool {
    ['中', '汉'].into_iter().all(|ch| {
        let id = font.glyph_id(ch);
        id.0 != 0 && font.outline_glyph(id.with_scale(16.0)).is_some()
    })
}

fn read_cjk_font_from_bytes(
    path: PathBuf,
    bytes: Vec<u8>,
    preferred_face_index: u32,
) -> Option<LoadedFont> {
    let mut chosen = None;
    for face_index in std::iter::once(preferred_face_index)
        .chain((0..8).filter(|&idx| idx != preferred_face_index))
    {
        let Ok(face) = ab_glyph::FontRef::try_from_slice_and_index(&bytes, face_index) else {
            continue;
        };
        if font_supports_cjk(&face) {
            chosen = Some(face_index);
            break;
        }
    }
    let face_index = chosen?;
    let font = ab_glyph::FontVec::try_from_vec_and_index(bytes, face_index).ok()?;
    Some(LoadedFont {
        path,
        font: Arc::new(SharedFontVec(font)),
        face_index,
    })
}

fn read_cjk_font(path: PathBuf, face_index: u32) -> Option<LoadedFont> {
    let bytes = std::fs::read(&path).ok()?;
    read_cjk_font_from_bytes(path, bytes, face_index)
}

/// R8: 扫描 macOS 15+ (Sequoia) `/System/Library/AssetsV2/com_apple_MobileAsset_Font*`
/// 下的 `PingFang*.ttc`，按目录版本降序、精确 `PingFang.ttc` 优先返回候选路径。
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn scan_macos_assets_v2_pingfang(root: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    let mut font_dirs: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.is_dir()
                && path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with("com_apple_MobileAsset_Font"))
        })
        .collect();
    // 较新版本目录（如 Font8 > Font7）排在前面。
    font_dirs.sort_by(|a, b| b.file_name().cmp(&a.file_name()));

    let mut found = Vec::new();
    for dir in font_dirs {
        let Ok(assets) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut asset_dirs: Vec<PathBuf> = assets
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.is_dir())
            .collect();
        asset_dirs.sort();
        for asset in asset_dirs {
            let data_dir = asset.join("AssetData");
            let scan_dir = if data_dir.is_dir() { data_dir } else { asset };
            let Ok(files) = std::fs::read_dir(&scan_dir) else {
                continue;
            };
            let mut candidates: Vec<PathBuf> = files
                .flatten()
                .map(|entry| entry.path())
                .filter(|path| {
                    path.is_file()
                        && path
                            .file_name()
                            .and_then(|name| name.to_str())
                            .is_some_and(|name| {
                                name.starts_with("PingFang") && name.ends_with(".ttc")
                            })
                })
                .collect();
            candidates.sort_by(|a, b| {
                let a_exact = a.file_name().and_then(|n| n.to_str()) == Some("PingFang.ttc");
                let b_exact = b.file_name().and_then(|n| n.to_str()) == Some("PingFang.ttc");
                b_exact.cmp(&a_exact).then_with(|| a.cmp(b))
            });
            found.extend(candidates);
        }
    }
    found
}

/// 解析 `fc-match -f "%{file}\n%{index}\n" ":lang=zh-cn"` 的标准输出。
#[cfg_attr(any(target_os = "macos", windows), allow(dead_code))]
pub(crate) fn parse_fc_match_output(stdout: &str) -> Option<(PathBuf, u32)> {
    let mut lines = stdout.lines();
    let file = lines.next()?.trim();
    if file.is_empty() {
        return None;
    }
    let index = lines
        .next()
        .and_then(|raw| raw.trim().parse::<u32>().ok())
        .unwrap_or(0);
    Some((PathBuf::from(file), index))
}

#[cfg(not(any(target_os = "macos", windows)))]
fn probe_fc_match_cjk() -> Option<LoadedFont> {
    let output = std::process::Command::new("fc-match")
        .args(["-f", "%{file}\n%{index}\n", ":lang=zh-cn"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let stdout = std::str::from_utf8(&output.stdout).ok()?;
    let (path, index) = parse_fc_match_output(stdout)?;
    read_cjk_font(path, index)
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
        ]);
    }
    #[cfg(target_os = "macos")]
    {
        paths.extend(scan_macos_assets_v2_pingfang(Path::new(
            "/System/Library/AssetsV2",
        )));
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        if let Ok(home) = std::env::var("HOME") {
            let local = PathBuf::from(home).join(".local/share/fonts");
            paths.extend([
                local.join("NotoSansCJK-Regular.ttc"),
                local.join("NotoSansSC-Regular.otf"),
            ]);
        }
    }
    paths
}

fn probe_system_cjk() -> Option<LoadedFont> {
    #[cfg(target_os = "macos")]
    {
        // macOS 15+ Sequoia 已将 PingFang.ttc 迁至 AssetsV2，优先于传统路径探测。
        if let Some(found) = read_cjk_font(PathBuf::from("/System/Library/Fonts/PingFang.ttc"), 0)
            .or_else(|| {
                scan_macos_assets_v2_pingfang(Path::new("/System/Library/AssetsV2"))
                    .into_iter()
                    .find_map(|path| read_cjk_font(path, 0))
            })
        {
            return Some(found);
        }
    }
    if let Some(found) = platform_cjk_candidates()
        .iter()
        .find_map(|candidate| read_cjk_font(candidate.path.into(), candidate.face_index))
    {
        return Some(found);
    }
    if let Some(found) = fallback_raster_candidates()
        .into_iter()
        .find_map(|path| read_cjk_font(path, 0))
    {
        return Some(found);
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    if let Some(found) = probe_fc_match_cjk() {
        return Some(found);
    }
    None
}

fn load_system_cjk() -> Option<LoadedFont> {
    if let Some(font) =
        std::env::var_os(CJK_FONT_ENV).and_then(|path| read_cjk_font(path.into(), 0))
    {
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

/// 随包 `BUNDLED_CJK` 子集字体实例，供 `annotate::raster` 在系统无中文字体时兜底（R8）。
pub(crate) fn bundled_cjk_font() -> Option<Arc<SharedFontVec>> {
    static BUNDLED: OnceLock<Option<Arc<SharedFontVec>>> = OnceLock::new();
    BUNDLED
        .get_or_init(|| {
            ab_glyph::FontVec::try_from_vec(BUNDLED_CJK.to_vec())
                .ok()
                .map(|font| Arc::new(SharedFontVec(font)))
        })
        .clone()
}

/// 随包 `BUNDLED_LATIN`（Inter）字体实例，供 `annotate::raster` 与 `selection::text`
/// 在系统无中文字体且退回 `BUNDLED_CJK` 子集时兜底渲染 ASCII/数字/拉丁字符。
pub(crate) fn bundled_latin_font() -> Option<Arc<SharedFontVec>> {
    static BUNDLED: OnceLock<Option<Arc<SharedFontVec>>> = OnceLock::new();
    BUNDLED
        .get_or_init(|| {
            ab_glyph::FontVec::try_from_vec(BUNDLED_LATIN.to_vec())
                .ok()
                .map(|font| Arc::new(SharedFontVec(font)))
        })
        .clone()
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
        let Some(font) = read_cjk_font(candidate.path.into(), candidate.face_index) else {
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

    #[test]
    fn cjk_validation_rejects_latin_only_fonts_and_accepts_system_cjk() {
        let latin = ab_glyph::FontRef::try_from_slice(BUNDLED_LATIN).expect("Inter");
        assert!(
            !font_supports_cjk(&latin),
            "Latin-only font must never short-circuit system CJK detection"
        );
        assert!(
            read_cjk_font_from_bytes(PathBuf::from("Inter.ttf"), BUNDLED_LATIN.to_vec(), 0)
                .is_none(),
            "read_cjk_font_from_bytes must reject fonts without Chinese outlines"
        );
        if let Some(system) = system_cjk_font() {
            assert!(
                font_supports_cjk(system.font()),
                "loaded system CJK font must provide rasterizable CJK outlines"
            );
        }
    }

    #[test]
    fn candidates_never_include_dejavu_and_fc_match_parser_handles_output() {
        for candidate in platform_cjk_candidates() {
            assert!(
                !candidate.path.to_ascii_lowercase().contains("dejavu"),
                "DejaVuSans must not be in CJK candidates: {}",
                candidate.path
            );
        }
        assert_eq!(
            parse_fc_match_output("/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc\n2\n"),
            Some((
                PathBuf::from("/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc"),
                2
            ))
        );
        assert_eq!(
            parse_fc_match_output("/usr/share/fonts/wqy-zenhei.ttc\n"),
            Some((PathBuf::from("/usr/share/fonts/wqy-zenhei.ttc"), 0))
        );
        assert_eq!(parse_fc_match_output(""), None);
        assert_eq!(parse_fc_match_output("   \n0\n"), None);
    }

    #[test]
    fn scan_macos_assets_v2_pingfang_discovers_sequoia_layout_newest_first() {
        let dir = std::env::temp_dir().join(format!(
            "cropmark-assets-v2-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let font7 = dir.join("com_apple_MobileAsset_Font7/aaa.asset/AssetData");
        let font8 = dir.join("com_apple_MobileAsset_Font8/bbb.asset/AssetData");
        std::fs::create_dir_all(&font7).unwrap();
        std::fs::create_dir_all(&font8).unwrap();
        let p7 = font7.join("PingFang.ttc");
        let p8 = font8.join("PingFang.ttc");
        let other = font8.join("Helvetica.ttc");
        std::fs::write(&p7, b"").unwrap();
        std::fs::write(&p8, b"").unwrap();
        std::fs::write(&other, b"").unwrap();

        let found = scan_macos_assets_v2_pingfang(&dir);
        assert_eq!(found, vec![p8, p7]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
