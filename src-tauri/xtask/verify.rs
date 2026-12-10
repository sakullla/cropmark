//! 发布资产校验：草稿里每类安装包与 updater 资产必须唯一且非空。
//!
//! 规则与旧 `.github/scripts/release.mjs` 一致：只认 `cropmark[_-]` 开头的资产；
//! 任何一项缺失、重复、未上传或 0 字节都不发布。

use serde::Deserialize;

/// 每个平台的安装包后缀。
pub const INSTALLERS: [&str; 4] = [".exe", ".dmg", ".deb", ".AppImage"];
/// updater 需要的签名与归档。
pub const UPDATER_ARTIFACTS: [&str; 4] = [
    "_x64-setup.exe.sig",
    "_amd64.AppImage.sig",
    "_aarch64.app.tar.gz",
    "_aarch64.app.tar.gz.sig",
];
/// updater 清单；名字不以 `Cropmark_` 开头，单独校验。
pub const MANIFEST: &str = "latest.json";

#[derive(Debug, Deserialize)]
pub struct Release {
    pub tag_name: Option<String>,
    pub draft: Option<bool>,
    #[serde(default)]
    pub assets: Vec<Asset>,
}

#[derive(Debug, Deserialize)]
pub struct Asset {
    pub name: String,
    #[serde(default)]
    pub size: Option<u64>,
    #[serde(default)]
    pub state: Option<String>,
}

/// 校验并返回全部资产名。
pub fn verify(release_json: &str, tag: &str) -> Result<Vec<String>, String> {
    let release: Release = serde_json::from_str(release_json)
        .map_err(|error| format!("解析发布 JSON 失败: {error}"))?;
    if tag.is_empty() {
        return Err("发布标签不能为空".to_string());
    }
    if release.tag_name.as_deref() != Some(tag) {
        return Err(format!(
            "发布标签不匹配：期望 {tag}，实际 {}",
            release.tag_name.as_deref().unwrap_or("<缺少>")
        ));
    }
    if release.draft != Some(true) {
        return Err("发布必须保持草稿状态直到校验通过".to_string());
    }
    for suffix in INSTALLERS.into_iter().chain(UPDATER_ARTIFACTS) {
        let matches: Vec<&Asset> = release
            .assets
            .iter()
            .filter(|asset| is_cropmark_asset(&asset.name) && asset.name.ends_with(suffix))
            .collect();
        if matches.len() != 1 {
            return Err(format!(
                "期望恰好一个 Cropmark {suffix} 资产，实际 {}",
                matches.len()
            ));
        }
        let asset = matches[0];
        if asset.state.as_deref() != Some("uploaded") {
            return Err(format!(
                "资产未上传完成（state={}）：{}",
                asset.state.as_deref().unwrap_or("<缺少>"),
                asset.name
            ));
        }
        if asset.size.unwrap_or(0) == 0 {
            return Err(format!("资产为空：{}", asset.name));
        }
    }
    // `latest.json` 不带 Cropmark 前缀，但同样缺一不发布。
    let manifests: Vec<&Asset> = release
        .assets
        .iter()
        .filter(|asset| asset.name == MANIFEST)
        .collect();
    if manifests.len() != 1 {
        return Err(format!(
            "期望恰好一个 {MANIFEST} 资产，实际 {}",
            manifests.len()
        ));
    }
    let manifest = manifests[0];
    if manifest.state.as_deref() != Some("uploaded") {
        return Err(format!(
            "{MANIFEST} 未上传完成（state={}）",
            manifest.state.as_deref().unwrap_or("<缺少>")
        ));
    }
    if manifest.size.unwrap_or(0) == 0 {
        return Err(format!("{MANIFEST} 为空"));
    }
    Ok(release.assets.into_iter().map(|asset| asset.name).collect())
}

/// 只统计 Cropmark 自己的资产（`cropmark_`/`cropmark-` 前缀，大小写不敏感）。
fn is_cropmark_asset(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.starts_with("cropmark_") || lower.starts_with("cropmark-")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asset(name: &str, size: u64) -> String {
        format!(r#"{{"name":"{name}","size":{size},"state":"uploaded"}}"#)
    }

    fn release(names: &[(&str, u64)]) -> String {
        let assets = names
            .iter()
            .map(|(name, size)| asset(name, *size))
            .collect::<Vec<_>>()
            .join(",");
        format!(r#"{{"tag_name":"v0.3.48","draft":true,"assets":[{assets}]}}"#)
    }

    const COMPLETE: [(&str, u64); 9] = [
        ("Cropmark_0.3.48_x64-setup.exe", 42),
        ("Cropmark_0.3.48_aarch64.dmg", 42),
        ("Cropmark_0.3.48_amd64.deb", 42),
        ("Cropmark_0.3.48_amd64.AppImage", 42),
        ("Cropmark_0.3.48_x64-setup.exe.sig", 42),
        ("Cropmark_0.3.48_amd64.AppImage.sig", 42),
        ("Cropmark_0.3.48_aarch64.app.tar.gz", 42),
        ("Cropmark_0.3.48_aarch64.app.tar.gz.sig", 42),
        ("latest.json", 42),
    ];

    #[test]
    fn complete_release_passes() {
        let names = verify(&release(&COMPLETE), "v0.3.48").expect("verify");
        assert_eq!(names.len(), COMPLETE.len());
    }

    #[test]
    fn rejects_wrong_tag_and_published_release() {
        assert!(verify(&release(&COMPLETE), "v0.3.49").is_err());
        let published = release(&COMPLETE).replace("\"draft\":true", "\"draft\":false");
        assert!(verify(&published, "v0.3.48").is_err());
    }

    #[test]
    fn rejects_missing_duplicate_and_empty_assets() {
        let missing: Vec<(&str, u64)> = COMPLETE
            .into_iter()
            .filter(|(name, _)| !name.ends_with(".dmg"))
            .collect();
        let error = verify(&release(&missing), "v0.3.48").expect_err("missing dmg");
        assert!(error.contains(".dmg"), "{error}");

        let mut duplicate = COMPLETE.to_vec();
        duplicate.push(("Cropmark_0.3.48_amd64.deb", 42));
        let error = verify(&release(&duplicate), "v0.3.48").expect_err("duplicate");
        assert!(error.contains("恰好一个"), "{error}");

        let mut empty = COMPLETE;
        empty[0].1 = 0;
        let error = verify(&release(&empty), "v0.3.48").expect_err("empty");
        assert!(error.contains("资产为空"), "{error}");
    }

    #[test]
    fn ignores_other_projects_assets() {
        let mut names = COMPLETE.to_vec();
        names.push(("other_0.3.48_amd64.deb", 42));
        let verified = verify(&release(&names), "v0.3.48").expect("verify");
        assert_eq!(verified.len(), names.len());
    }

    #[test]
    fn requires_latest_json() {
        let missing: Vec<(&str, u64)> = COMPLETE
            .into_iter()
            .filter(|(name, _)| *name != MANIFEST)
            .collect();
        let error = verify(&release(&missing), "v0.3.48").expect_err("missing manifest");
        assert!(error.contains(MANIFEST), "{error}");

        let mut empty = COMPLETE.to_vec();
        empty.push((MANIFEST, 0));
        let error = verify(&release(&empty), "v0.3.48").expect_err("duplicate manifest");
        assert!(error.contains("恰好一个"), "{error}");
    }
}
