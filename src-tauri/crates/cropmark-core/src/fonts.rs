//! 字体发现、随包字体字节与跨模块共享系统字体缓存（无 egui 依赖）。

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

/// 随包 Inter 可变字体。
pub const BUNDLED_LATIN: &[u8] = include_bytes!("../../../assets/fonts/InterVariable.ttf");
/// 随包 Noto Sans SC 子集，覆盖 i18n catalog 与骨架文案。
pub const BUNDLED_CJK: &[u8] = include_bytes!("../../../assets/fonts/NotoSansSC-Subset.ttf");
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

/// 与 egui 字体装载和标注光栅化共享的单一系统字体实例：
/// 底层只持有一次 `FontVec`（20+ MB 系统 CJK 字体只读入一次、零拷贝共享，闲置可释放）。
pub struct SharedFontVec(ab_glyph::FontVec);

impl SharedFontVec {
    pub fn from_vec_and_index(bytes: Vec<u8>, face_index: u32) -> Option<Self> {
        ab_glyph::FontVec::try_from_vec_and_index(bytes, face_index)
            .ok()
            .map(Self)
    }

    pub fn font(&self) -> &ab_glyph::FontVec {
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
pub struct LoadedFont {
    pub path: PathBuf,
    pub font: Arc<SharedFontVec>,
    pub face_index: u32,
}

/// R8: 强制校验字体能实际解析并栅格化常用汉字（`glyph_id != 0` 且轮廓非空），
/// 彻底杜绝不含中文的西文字体或空轮廓占位面短路截胡系统 CJK 回退链。
pub fn font_supports_cjk<F: ab_glyph::Font>(font: &F) -> bool {
    ['中', '汉'].into_iter().all(|ch| {
        let id = font.glyph_id(ch);
        id.0 != 0 && font.outline_glyph(id.with_scale(16.0)).is_some()
    })
}

pub fn read_cjk_font_from_bytes(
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
pub fn scan_macos_assets_v2_pingfang(root: &Path) -> Vec<PathBuf> {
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
pub fn parse_fc_match_output(stdout: &str) -> Option<(PathBuf, u32)> {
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

pub fn load_system_cjk() -> Option<LoadedFont> {
    if let Some(font) =
        std::env::var_os(CJK_FONT_ENV).and_then(|path| read_cjk_font(path.into(), 0))
    {
        return Some(font);
    }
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
pub fn system_cjk_font() -> Option<Arc<SharedFontVec>> {
    load_system_cjk().map(|font| font.font)
}

/// 随包 `BUNDLED_CJK` 子集字体实例，供 `annotate::raster` 在系统无中文字体时兜底（R8）。
pub fn bundled_cjk_font() -> Option<Arc<SharedFontVec>> {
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
pub fn bundled_latin_font() -> Option<Arc<SharedFontVec>> {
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

    #[test]
    fn bundled_fonts_valid_and_cover_every_catalog_glyph() {
        let latin = ab_glyph::FontArc::try_from_slice(BUNDLED_LATIN).expect("Inter font");
        assert!(latin.units_per_em().is_some_and(|units| units > 0.0));
        assert!(!font_supports_cjk(&latin));

        let cjk = ab_glyph::FontArc::try_from_slice(BUNDLED_CJK).expect("Noto subset");
        for character in ['设', '置', '历', '史', '原', '生', '窗', '口', '→', '·'] {
            assert_ne!(cjk.glyph_id(character).0, 0, "{character}");
        }

        let catalog: serde_json::Value =
            serde_json::from_str(include_str!("../../../i18n/catalog.json")).expect("catalog");
        let mut missing = Vec::new();
        for entry in catalog.as_object().expect("catalog object").values() {
            for value in entry.as_object().expect("entry object").values() {
                for character in value.as_str().expect("translation string").chars() {
                    if !character.is_whitespace() && cjk.glyph_id(character).0 == 0 {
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
    fn system_cjk_probe_parsers_and_cache_release_contract() {
        assert!(read_cjk_font_from_bytes(PathBuf::from("inter.ttf"), BUNDLED_LATIN.to_vec(), 0).is_none());
        if let Some(sys) = system_cjk_font() {
            assert!(font_supports_cjk(sys.font()));
        }
        let loaded = LoadedFont {
            path: PathBuf::from("cjk.ttf"),
            font: Arc::new(
                SharedFontVec::from_vec_and_index(BUNDLED_CJK.to_vec(), 0)
                    .expect("bundled CJK font"),
            ),
            face_index: 0,
        };

        assert_eq!(
            parse_fc_match_output("/usr/share/fonts/NotoSansCJK-Regular.ttc\n2\n"),
            Some((PathBuf::from("/usr/share/fonts/NotoSansCJK-Regular.ttc"), 2))
        );
        assert_eq!(parse_fc_match_output(""), None);

        let dir = tempfile::tempdir().expect("temp dir");
        let older = dir.path().join("com_apple_MobileAsset_Font7/abc/AssetData");
        let newer = dir.path().join("com_apple_MobileAsset_Font8/xyz/AssetData");
        std::fs::create_dir_all(&older).unwrap();
        std::fs::create_dir_all(&newer).unwrap();
        std::fs::write(older.join("PingFang.ttc"), b"old").unwrap();
        std::fs::write(newer.join("PingFangUI.ttc"), b"ui").unwrap();
        std::fs::write(newer.join("PingFang.ttc"), b"new").unwrap();
        let found = scan_macos_assets_v2_pingfang(dir.path());
        assert_eq!(found[0], newer.join("PingFang.ttc"));
        assert_eq!(found[1], newer.join("PingFangUI.ttc"));
        assert_eq!(found[2], older.join("PingFang.ttc"));

        let mut cache = SystemFontCache::Unloaded;
        let first = cache.load_with(|| Some(loaded.clone())).expect("load");
        assert!(cache.is_loaded());
        let second = cache.load_with(|| panic!("must hit cache")).expect("cached");
        assert!(Arc::ptr_eq(&first.font, &second.font));
        assert!(cache.release());
        assert!(!cache.is_loaded());
        assert!(!cache.release());
    }
}
