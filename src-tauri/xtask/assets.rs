//! 发布资产校验：OCR 模型、图标、字体、i18n 与打包模板缺一不可（R16）。
//!
//! 模型以文件形式随包分发（ADR-9），所以发布前必须确认不是 Git LFS 指针；
//! 图标/字体/贴纸由二进制内嵌，构建期缺失会直接编译失败，这里再兜底检查。

use std::path::Path;

use crate::xtask::util;

#[path = "../crates/cropmark-ocr/src/models.rs"]
mod models;
pub use models::MODELS;

/// 模型文件的最小合理体积；更小的要么是 LFS 指针，要么是空文件。
pub const MIN_MODEL_BYTES: u64 = 1024;

const LFS_POINTER: &[u8] = b"version https://git-lfs";

const PNG_MAGIC: &[u8] = b"\x89PNG\r\n\x1a\n";
const ICNS_MAGIC: &[u8] = b"icns";
const ICO_MAGIC: &[u8] = b"\x00\x00\x01\x00";

struct Checked {
    count: usize,
}

impl Checked {
    fn new() -> Self {
        Self { count: 0 }
    }

    fn ok(&mut self) {
        self.count += 1;
    }

    fn require_file(&mut self, path: &Path, label: &str) -> Result<(), String> {
        if !util::is_nonempty_file(path) {
            return Err(format!("缺少 {label}：{}", path.display()));
        }
        self.ok();
        Ok(())
    }

    fn require_text(&mut self, path: &Path, label: &str, needle: &str) -> Result<(), String> {
        let text = util::read_to_string(path).map_err(|error| format!("{label}: {error}"))?;
        if !text.contains(needle) {
            return Err(format!("{label} 缺少 `{needle}`：{}", path.display()));
        }
        self.ok();
        Ok(())
    }

    fn require_magic(&mut self, path: &Path, magic: &[u8], label: &str) -> Result<(), String> {
        let bytes = util::read_bytes(path)?;
        if !bytes.starts_with(magic) {
            return Err(format!("{label} 文件头不正确：{}", path.display()));
        }
        self.ok();
        Ok(())
    }
}

/// 检查全部随包资产；返回检查项数量。
pub fn check(root: &Path) -> Result<usize, String> {
    let src_tauri = root.join("src-tauri");
    let mut checked = Checked::new();
    check_models(&src_tauri, &mut checked)?;
    check_icons(&src_tauri, &mut checked)?;
    check_embedded_assets(&src_tauri, &mut checked)?;
    check_packaging(root, &mut checked)?;
    check_signing_key(&src_tauri, &mut checked)?;
    Ok(checked.count)
}

/// 三个 ONNX 模型必须存在、非 LFS 指针且有合理体积。
fn check_models(src_tauri: &Path, checked: &mut Checked) -> Result<(), String> {
    let models = src_tauri.join("models");
    for name in MODELS {
        let path = models.join(name);
        let size =
            util::file_size(&path).ok_or_else(|| format!("缺少 OCR 模型：{}", path.display()))?;
        if size < MIN_MODEL_BYTES {
            return Err(format!(
                "OCR 模型缺失或只有 Git LFS 指针（{size} 字节）：{}",
                path.display()
            ));
        }
        let mut head = [0u8; 64];
        let bytes = util::read_bytes(&path)?;
        let head_len = head.len().min(bytes.len());
        head[..head_len].copy_from_slice(&bytes[..head_len]);
        if head.starts_with(LFS_POINTER) {
            return Err(format!(
                "OCR 模型是 Git LFS 指针：{}（请先 git lfs pull）",
                path.display()
            ));
        }
        checked.ok();
    }
    Ok(())
}

fn check_icons(src_tauri: &Path, checked: &mut Checked) -> Result<(), String> {
    let icons = src_tauri.join("icons").join("v2");
    for (name, magic, label) in [
        ("32x32.png", PNG_MAGIC, "32x32 图标"),
        ("128x128.png", PNG_MAGIC, "128x128 图标"),
        ("128x128@2x.png", PNG_MAGIC, "256x256 图标"),
        ("icon.png", PNG_MAGIC, "应用 PNG 图标"),
        ("icon.icns", ICNS_MAGIC, "macOS 图标"),
        ("icon.ico", ICO_MAGIC, "Windows 图标"),
    ] {
        let path = icons.join(name);
        checked.require_file(&path, label)?;
        checked.require_magic(&path, magic, label)?;
    }
    Ok(())
}

fn check_embedded_assets(src_tauri: &Path, checked: &mut Checked) -> Result<(), String> {
    for (name, label) in [
        ("InterVariable.ttf", "Inter 字体"),
        ("NotoSansSC-Subset.ttf", "中文回退字体"),
    ] {
        checked.require_file(&src_tauri.join("assets").join("fonts").join(name), label)?;
    }

    let catalog = src_tauri.join("i18n").join("catalog.json");
    let text = util::read_to_string(&catalog)?;
    let value: serde_json::Value =
        serde_json::from_str(&text).map_err(|error| format!("解析 i18n catalog 失败: {error}"))?;
    if !value.is_object() || value.as_object().is_some_and(|map| map.is_empty()) {
        return Err(format!(
            "i18n catalog 为空或不是对象：{}",
            catalog.display()
        ));
    }
    checked.ok();

    let stickers = src_tauri.join("assets").join("stickers");
    let count = std::fs::read_dir(&stickers)
        .map_err(|error| format!("读取 {} 失败: {error}", stickers.display()))?
        .filter_map(Result::ok)
        .filter(|entry| {
            entry
                .path()
                .extension()
                .is_some_and(|extension| extension.eq_ignore_ascii_case("png"))
        })
        .count();
    if count == 0 {
        return Err(format!("贴纸素材为空：{}", stickers.display()));
    }
    checked.ok();
    Ok(())
}

fn check_packaging(root: &Path, checked: &mut Checked) -> Result<(), String> {
    let src_tauri = root.join("src-tauri");
    let packaging = root.join("packaging");

    checked.require_file(&root.join("LICENSE"), "LICENSE")?;
    checked.require_file(&src_tauri.join("entitlements.plist"), "macOS entitlements")?;
    // 迁移期仍存在；cutover 删除 Tauri 配置后由 packaging/macos/Info.plist 提供。
    let legacy_info_plist = src_tauri.join("Info.plist");
    if legacy_info_plist.is_file() {
        checked.require_text(
            &legacy_info_plist,
            "macOS Info.plist",
            "NSScreenCaptureUsageDescription",
        )?;
    }
    checked.require_text(
        &packaging.join("macos").join("Info.plist"),
        "打包用 Info.plist 模板",
        "{{VERSION}}",
    )?;
    checked.require_text(
        &packaging.join("macos").join("Info.plist"),
        "打包用 Info.plist 模板",
        "CFBundleIdentifier",
    )?;
    checked.require_text(
        &packaging.join("linux").join("cropmark.desktop"),
        "Linux desktop 文件",
        "Exec=cropmark",
    )?;
    checked.require_text(
        &packaging.join("linux").join("cropmark.desktop"),
        "Linux desktop 文件",
        "Icon=cropmark",
    )?;
    checked.require_text(
        &packaging.join("linux").join("AppRun"),
        "AppImage AppRun",
        "exec",
    )?;
    checked.require_text(
        &src_tauri.join("windows").join("cropmark.nsi"),
        "NSIS 安装脚本",
        "!include \"MUI2.nsh\"",
    )?;
    checked.require_text(
        &src_tauri.join("windows").join("cropmark.nsi"),
        "NSIS 安装脚本",
        "APP_ID",
    )?;
    checked.require_text(
        &src_tauri.join("windows").join("cropmark.nsi"),
        "NSIS 安装脚本",
        "/oname=DirectML.dll",
    )?;
    check_nsis_ascii(&src_tauri.join("windows").join("cropmark.nsi"), checked)?;
    Ok(())
}

/// NSIS 脚本保持 ASCII：不同 makensis 构建对 UTF-8/BOM 的支持不一致，
/// 本地化文案交给 MUI_LANGUAGE，而不是写进脚本。
fn check_nsis_ascii(path: &Path, checked: &mut Checked) -> Result<(), String> {
    let bytes = util::read_bytes(path)?;
    if let Some(offset) = bytes.iter().position(|byte| *byte >= 0x80) {
        let line = bytes[..offset]
            .iter()
            .filter(|byte| **byte == b'\n')
            .count()
            + 1;
        return Err(format!(
            "NSIS 安装脚本必须是 ASCII，第 {line} 行含非 ASCII 字节：{}",
            path.display()
        ));
    }
    checked.ok();
    Ok(())
}

/// 打包签名与更新器验签必须使用同一把 minisign 公钥。
fn check_signing_key(src_tauri: &Path, checked: &mut Checked) -> Result<(), String> {
    let source = util::read_to_string(
        &src_tauri
            .join("crates")
            .join("cropmark-updater")
            .join("src")
            .join("lib.rs"),
    )?;
    let upstream = extract_public_key(&source)
        .ok_or_else(|| "crates/cropmark-updater/src/lib.rs 缺少 PUBLIC_KEY_B64".to_string())?;
    if upstream != crate::xtask::sign::PUBLIC_KEY_B64 {
        return Err(
            "xtask 与 crates/cropmark-updater/src/lib.rs 的 minisign 公钥不一致：更新器会拒绝本次发布的签名"
                .to_string(),
        );
    }
    checked.ok();
    Ok(())
}

/// 从 updater 源码里取出 `PUBLIC_KEY_B64` 字面量。
pub(crate) fn extract_public_key(source: &str) -> Option<String> {
    let marker = "PUBLIC_KEY_B64: &str = \"";
    let start = source.find(marker)? + marker.len();
    let rest = &source[start..];
    let end = rest.find('"')?;
    Some(rest[..end].to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn build_tree(root: &Path, model: Option<&[u8]>) {
        let src_tauri = root.join("src-tauri");
        let models = src_tauri.join("models");
        fs::create_dir_all(&models).expect("models");
        for name in MODELS {
            fs::write(models.join(name), model.unwrap_or(&vec![0u8; 4096][..])).expect("model");
        }
        let icons = src_tauri.join("icons").join("v2");
        fs::create_dir_all(&icons).expect("icons");
        for name in ["32x32.png", "128x128.png", "128x128@2x.png", "icon.png"] {
            fs::write(icons.join(name), PNG_MAGIC).expect("png");
        }
        fs::write(icons.join("icon.icns"), ICNS_MAGIC).expect("icns");
        fs::write(icons.join("icon.ico"), ICO_MAGIC).expect("ico");

        let fonts = src_tauri.join("assets").join("fonts");
        fs::create_dir_all(&fonts).expect("fonts");
        fs::write(fonts.join("InterVariable.ttf"), vec![0u8; 4096]).expect("font");
        fs::write(fonts.join("NotoSansSC-Subset.ttf"), vec![0u8; 4096]).expect("font");

        let i18n = src_tauri.join("i18n");
        fs::create_dir_all(&i18n).expect("i18n");
        fs::write(i18n.join("catalog.json"), "{\"zh\":{\"a\":\"b\"}}").expect("catalog");

        let stickers = src_tauri.join("assets").join("stickers");
        fs::create_dir_all(&stickers).expect("stickers");
        fs::write(stickers.join("star.png"), PNG_MAGIC).expect("sticker");

        let updater = src_tauri
            .join("crates")
            .join("cropmark-updater")
            .join("src");
        fs::create_dir_all(&updater).expect("updater");
        fs::write(
            updater.join("lib.rs"),
            format!(
                "pub const PUBLIC_KEY_B64: &str = \"{}\";\n",
                crate::xtask::sign::PUBLIC_KEY_B64
            ),
        )
        .expect("updater lib");

        fs::write(root.join("LICENSE"), "GPL").expect("license");
        fs::write(
            src_tauri.join("entitlements.plist"),
            "<plist><dict/></plist>",
        )
        .expect("entitlements");
        fs::write(
            src_tauri.join("Info.plist"),
            "<key>NSScreenCaptureUsageDescription</key>",
        )
        .expect("info plist");

        let packaging = root.join("packaging");
        fs::create_dir_all(packaging.join("macos")).expect("packaging macos");
        fs::create_dir_all(packaging.join("linux")).expect("packaging linux");
        fs::write(
            packaging.join("macos").join("Info.plist"),
            "{{VERSION}} CFBundleIdentifier",
        )
        .expect("plist");
        fs::write(
            packaging.join("linux").join("cropmark.desktop"),
            "Exec=cropmark\nIcon=cropmark\n",
        )
        .expect("desktop");
        fs::write(
            packaging.join("linux").join("AppRun"),
            "#!/bin/sh\nexec \"$HERE/usr/bin/cropmark\"\n",
        )
        .expect("apprun");
        let windows = src_tauri.join("windows");
        fs::create_dir_all(&windows).expect("windows");
        fs::write(
            windows.join("cropmark.nsi"),
            "!include \"MUI2.nsh\"\n!define APP_ID \"app.cropmark.desktop\"\nFile \"/oname=DirectML.dll\" \"${DIRECTML_DLL}\"\n",
        )
        .expect("nsi");
    }

    #[test]
    fn full_tree_passes() {
        let dir = tempfile::tempdir().expect("temp dir");
        build_tree(dir.path(), None);
        let count = check(dir.path()).expect("assets");
        assert!(count >= 20, "checked {count} assets");
    }

    #[test]
    fn missing_model_fails() {
        let dir = tempfile::tempdir().expect("temp dir");
        build_tree(dir.path(), None);
        fs::remove_file(dir.path().join("src-tauri/models").join(MODELS[1])).expect("remove");
        let error = check(dir.path()).expect_err("missing model");
        assert!(error.contains("OCR 模型"), "{error}");
    }

    #[test]
    fn lfs_pointer_model_fails() {
        let dir = tempfile::tempdir().expect("temp dir");
        build_tree(dir.path(), None);
        let mut pointer = LFS_POINTER.to_vec();
        pointer.extend_from_slice(b"oid sha256:abc\nsize 42\n");
        fs::write(
            dir.path().join("src-tauri/models").join(MODELS[2]),
            &pointer,
        )
        .expect("pointer");
        let error = check(dir.path()).expect_err("lfs pointer");
        assert!(error.contains("Git LFS"), "{error}");
    }

    #[test]
    fn non_ascii_nsis_script_fails() {
        let dir = tempfile::tempdir().expect("temp dir");
        build_tree(dir.path(), None);
        fs::write(
            dir.path().join("src-tauri/windows/cropmark.nsi"),
            "!include \"MUI2.nsh\"\n; 中文注释\n!define APP_ID \"app.cropmark.desktop\"\nFile \"/oname=DirectML.dll\" \"${DIRECTML_DLL}\"\n",
        )
        .expect("nsi");
        let error = check(dir.path()).expect_err("non ascii");
        assert!(error.contains("必须是 ASCII"), "{error}");
    }

    #[test]
    fn nsis_script_must_install_directml() {
        let dir = tempfile::tempdir().expect("temp dir");
        build_tree(dir.path(), None);
        fs::write(
            dir.path().join("src-tauri/windows/cropmark.nsi"),
            "!include \"MUI2.nsh\"\n!define APP_ID \"app.cropmark.desktop\"\n",
        )
        .expect("nsi");
        let error = check(dir.path()).expect_err("missing DirectML");
        assert!(error.contains("DirectML.dll"), "{error}");
    }

    #[test]
    fn mismatched_signing_key_fails() {
        let dir = tempfile::tempdir().expect("temp dir");
        build_tree(dir.path(), None);
        fs::write(
            dir.path()
                .join("src-tauri/crates/cropmark-updater/src/lib.rs"),
            "pub const PUBLIC_KEY_B64: &str = \"different\";\n",
        )
        .expect("updater key");
        let error = check(dir.path()).expect_err("key mismatch");
        assert!(error.contains("公钥不一致"), "{error}");
    }

    #[test]
    fn public_key_is_extracted_from_updater_source() {
        let source = "// comment\npub const PUBLIC_KEY_B64: &str = \"abc\";\n";
        assert_eq!(extract_public_key(source).as_deref(), Some("abc"));
        assert_eq!(extract_public_key("nothing"), None);
    }

    #[test]
    fn wrong_icon_magic_fails() {
        let dir = tempfile::tempdir().expect("temp dir");
        build_tree(dir.path(), None);
        fs::write(
            dir.path().join("src-tauri/icons/v2/icon.ico"),
            b"not an icon",
        )
        .expect("bad ico");
        let error = check(dir.path()).expect_err("icon magic");
        assert!(error.contains("Windows 图标"), "{error}");
    }
}
