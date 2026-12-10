//! 版本一致性校验：`src-tauri/Cargo.toml` 是唯一版本源（ADR-10）。
//!
//! 仍在迁移期的旧 Tauri 文件（`tauri.conf.json`、`package.json`、
//! `package-lock.json`）如果存在，就必须与 Cargo 版本一致；cutover 删除这些
//! 文件后校验自动跳过，不需要再改这里。

use std::path::Path;

use crate::xtask::util;

/// 与安装包、单实例共用的 crate/包名。
pub const PACKAGE: &str = "cropmark";

/// 校验通过的版本与来源。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    pub version: semver::Version,
    pub sources: Vec<(String, String)>,
}

/// `[package]` 段中的 `version = "..."`。
pub fn package_version(manifest: &str) -> Option<String> {
    find_in_section(manifest, "package", "version")
}

/// `Cargo.lock` 中指定包的版本。
pub fn lock_version(lock: &str, package: &str) -> Option<String> {
    for block in lock.split("[[package]]") {
        if value_of(block, "name").as_deref() == Some(package) {
            return value_of(block, "version");
        }
    }
    None
}

fn find_in_section(text: &str, section: &str, key: &str) -> Option<String> {
    let header = format!("[{section}]");
    let mut inside = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            inside = trimmed == header;
            continue;
        }
        if inside {
            if let Some(value) = parse_assignment(trimmed, key) {
                return Some(value);
            }
        }
    }
    None
}

fn value_of(text: &str, key: &str) -> Option<String> {
    text.lines()
        .find_map(|line| parse_assignment(line.trim(), key))
}

/// 只接受 `key = "value"`；`Cargo.lock`/`Cargo.toml` 都是这个形态。
fn parse_assignment(line: &str, key: &str) -> Option<String> {
    let rest = line.strip_prefix(key)?;
    let rest = rest.trim_start();
    let rest = rest.strip_prefix('=')?;
    let rest = rest.trim_start();
    let rest = rest.strip_prefix('"')?;
    let end = rest.find('"')?;
    Some(rest[..end].to_string())
}

/// SemVer 校验；拒绝构建元数据（发布 tag 不能带 `+`）。
pub fn validate(version: &str) -> Result<semver::Version, String> {
    let parsed = semver::Version::parse(version)
        .map_err(|_| format!("`{version}` 不是合法 SemVer；使用 0.1.0 或 0.1.0-rc.1 这类版本号"))?;
    if !parsed.build.is_empty() {
        return Err(format!("`{version}` 不能带构建元数据（+...）"));
    }
    Ok(parsed)
}

/// 从 `src-tauri/Cargo.toml` 读取版本源。
pub fn read_release(src_tauri: &Path) -> Result<Release, String> {
    let manifest = util::read_to_string(&src_tauri.join("Cargo.toml"))?;
    let raw = package_version(&manifest)
        .ok_or_else(|| "src-tauri/Cargo.toml 缺少 [package] version".to_string())?;
    let version = validate(&raw)?;
    Ok(Release {
        version,
        sources: vec![("src-tauri/Cargo.toml".to_string(), raw)],
    })
}

/// 完整校验：Cargo.toml → Cargo.lock → 旧 Tauri/Node 元数据 → 发布标签。
pub fn check(root: &Path, tag: Option<&str>) -> Result<Release, String> {
    let src_tauri = root.join("src-tauri");
    let manifest = util::read_to_string(&src_tauri.join("Cargo.toml"))?;
    let raw = package_version(&manifest)
        .ok_or_else(|| "src-tauri/Cargo.toml 缺少 [package] version".to_string())?;
    let version = validate(&raw)?;
    let expected = raw.clone();
    let mut sources = vec![("src-tauri/Cargo.toml".to_string(), expected.clone())];

    let lock = util::read_to_string(&src_tauri.join("Cargo.lock"))?;
    let locked = lock_version(&lock, PACKAGE)
        .ok_or_else(|| format!("src-tauri/Cargo.lock 缺少 {PACKAGE} 包条目"))?;
    compare("src-tauri/Cargo.lock", &locked, &expected)?;
    sources.push(("src-tauri/Cargo.lock".to_string(), locked));

    // 迁移期仍保留旧壳；存在就要求版本一致，cutover 删除后自动跳过。
    let tauri_conf = src_tauri.join("tauri.conf.json");
    if tauri_conf.is_file() {
        let value = json_version(&util::read_to_string(&tauri_conf)?, "tauri.conf.json")?;
        compare("src-tauri/tauri.conf.json", &value, &expected)?;
        sources.push(("src-tauri/tauri.conf.json".to_string(), value));
    }
    let package_json = root.join("package.json");
    if package_json.is_file() {
        let value = json_version(&util::read_to_string(&package_json)?, "package.json")?;
        compare("package.json", &value, &expected)?;
        sources.push(("package.json".to_string(), value));
    }
    let package_lock = root.join("package-lock.json");
    if package_lock.is_file() {
        let text = util::read_to_string(&package_lock)?;
        let lock_json: serde_json::Value = serde_json::from_str(&text)
            .map_err(|error| format!("解析 package-lock.json 失败: {error}"))?;
        let values = [
            ("version", lock_json.get("version")),
            (
                "packages[\"\"].version",
                lock_json
                    .get("packages")
                    .and_then(|packages| packages.get(""))
                    .and_then(|root_package| root_package.get("version")),
            ),
        ];
        for (label, value) in values {
            let Some(value) = value.and_then(serde_json::Value::as_str) else {
                return Err(format!("package-lock.json 缺少 {label}"));
            };
            compare(&format!("package-lock.json {label}"), value, &expected)?;
        }
        sources.push(("package-lock.json".to_string(), expected.clone()));
    }

    if let Some(tag) = tag {
        let wanted = format!("v{expected}");
        if tag != wanted {
            return Err(format!("发布标签必须是 {wanted}，实际是 {tag}"));
        }
    }

    check_tauri_versions(root)?;

    Ok(Release { version, sources })
}

/// 迁移期的 legacy Tauri 壳仍要求 Rust crate 与 `@tauri-apps/api` 共享
/// major/minor（Tauri CLI 的约束）。cutover 删除 `package-lock.json` 后自动跳过。
fn check_tauri_versions(root: &Path) -> Result<(), String> {
    let package_lock = root.join("package-lock.json");
    if !package_lock.is_file() {
        return Ok(());
    }
    let lock_json: serde_json::Value = serde_json::from_str(&util::read_to_string(&package_lock)?)
        .map_err(|error| format!("解析 package-lock.json 失败: {error}"))?;
    let Some(api) = lock_json
        .get("packages")
        .and_then(|packages| packages.get("node_modules/@tauri-apps/api"))
        .and_then(|package| package.get("version"))
        .and_then(serde_json::Value::as_str)
    else {
        // 前端依赖已移除（cutover 进行中）时没有可比较的 JS API。
        return Ok(());
    };
    validate(api).map_err(|error| format!("package-lock.json @tauri-apps/api: {error}"))?;

    let lock = util::read_to_string(&root.join("src-tauri/Cargo.lock"))?;
    let crates: Vec<&str> = lock
        .split("[[package]]")
        .filter(|block| {
            block
                .lines()
                .find_map(|line| parse_assignment(line.trim(), "name"))
                .is_some_and(|name| name == "tauri")
        })
        .collect();
    if crates.len() != 1 {
        return Err(format!(
            "src-tauri/Cargo.lock 必须恰好有一个 tauri crate，实际 {}",
            crates.len()
        ));
    }
    let tauri = value_of(crates[0], "version")
        .ok_or_else(|| "src-tauri/Cargo.lock 的 tauri crate 缺少 version".to_string())?;
    if major_minor(&tauri) != major_minor(api) {
        return Err(format!(
            "Tauri 版本不一致：tauri {tauri}（src-tauri/Cargo.lock）与 @tauri-apps/api {api}（package-lock.json）必须同 major/minor；请同步两个锁文件"
        ));
    }
    Ok(())
}

fn major_minor(version: &str) -> String {
    version.split('.').take(2).collect::<Vec<_>>().join(".")
}

fn json_version(text: &str, label: &str) -> Result<String, String> {
    let value: serde_json::Value =
        serde_json::from_str(text).map_err(|error| format!("解析 {label} 失败: {error}"))?;
    value
        .get("version")
        .and_then(serde_json::Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| format!("{label} 缺少 version"))
}

fn compare(label: &str, actual: &str, expected: &str) -> Result<(), String> {
    if actual == expected {
        Ok(())
    } else {
        Err(format!("{label}: 期望 {expected}，实际 {actual}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn write(path: &Path, contents: &str) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("dirs");
        }
        fs::write(path, contents).expect("write");
    }

    #[test]
    fn package_version_only_reads_package_section() {
        let manifest = r#"
[workspace]
version = "9.9.9"

[package]
name = "cropmark"
version = "0.3.48"
edition = "2021"

[build-dependencies]
version = "1"
"#;
        assert_eq!(package_version(manifest).as_deref(), Some("0.3.48"));
    }

    #[test]
    fn lock_version_finds_named_block() {
        let lock = r#"
[[package]]
name = "anyhow"
version = "1.0.0"

[[package]]
name = "cropmark"
version = "0.3.48"
dependencies = ["tauri"]
"#;
        assert_eq!(lock_version(lock, "cropmark").as_deref(), Some("0.3.48"));
        assert_eq!(lock_version(lock, "missing"), None);
    }

    #[test]
    fn validate_rejects_build_metadata_and_garbage() {
        assert!(validate("0.3.48").is_ok());
        assert!(validate("0.3.49-rc.1").is_ok());
        assert!(validate("0.3.48+build").is_err());
        assert!(validate("v0.3.48").is_err());
        assert!(validate("").is_err());
    }

    #[test]
    fn check_requires_lock_and_optional_files_to_match() {
        let dir = tempfile::tempdir().expect("temp dir");
        let root = dir.path();
        write(
            &root.join("src-tauri/Cargo.toml"),
            "[package]\nname = \"cropmark\"\nversion = \"0.3.48\"\n",
        );
        write(
            &root.join("src-tauri/Cargo.lock"),
            "[[package]]\nname = \"cropmark\"\nversion = \"0.3.48\"\n",
        );
        let report = check(root, Some("v0.3.48")).expect("check");
        assert_eq!(report.version.to_string(), "0.3.48");
        assert!(check(root, Some("v0.3.49")).is_err());

        write(
            &root.join("src-tauri/Cargo.lock"),
            "[[package]]\nname = \"cropmark\"\nversion = \"0.3.47\"\n",
        );
        let error = check(root, None).expect_err("lock mismatch");
        assert!(error.contains("Cargo.lock"), "{error}");

        write(
            &root.join("src-tauri/Cargo.lock"),
            "[[package]]\nname = \"cropmark\"\nversion = \"0.3.48\"\n",
        );
        write(
            &root.join("package.json"),
            "{\n  \"version\": \"0.3.47\"\n}\n",
        );
        let error = check(root, None).expect_err("package mismatch");
        assert!(error.contains("package.json"), "{error}");
    }

    #[test]
    fn check_accepts_missing_legacy_metadata_after_cutover() {
        let dir = tempfile::tempdir().expect("temp dir");
        let root = dir.path();
        write(
            &root.join("src-tauri/Cargo.toml"),
            "[package]\nname = \"cropmark\"\nversion = \"0.4.0\"\n",
        );
        write(
            &root.join("src-tauri/Cargo.lock"),
            "[[package]]\nname = \"cropmark\"\nversion = \"0.4.0\"\n",
        );
        let report = check(root, None).expect("check");
        assert_eq!(
            report.sources,
            vec![
                ("src-tauri/Cargo.toml".to_string(), "0.4.0".to_string()),
                ("src-tauri/Cargo.lock".to_string(), "0.4.0".to_string()),
            ]
        );
    }

    #[test]
    fn legacy_tauri_crate_and_js_api_must_match_major_minor() {
        let dir = tempfile::tempdir().expect("temp dir");
        let root = dir.path();
        write(
            &root.join("src-tauri/Cargo.toml"),
            "[package]\nname = \"cropmark\"\nversion = \"0.3.48\"\n",
        );
        write(
            &root.join("src-tauri/Cargo.lock"),
            "[[package]]\nname = \"cropmark\"\nversion = \"0.3.48\"\n\n\
             [[package]]\nname = \"tauri\"\nversion = \"2.12.4\"\n",
        );
        write(
            &root.join("package-lock.json"),
            "{\"version\":\"0.3.48\",\"packages\":{\"\":{\"version\":\"0.3.48\"},\
             \"node_modules/@tauri-apps/api\":{\"version\":\"2.12.0\"}}}",
        );
        check(root, None).expect("matching major/minor");

        write(
            &root.join("package-lock.json"),
            "{\"version\":\"0.3.48\",\"packages\":{\"\":{\"version\":\"0.3.48\"},\
             \"node_modules/@tauri-apps/api\":{\"version\":\"2.9.0\"}}}",
        );
        let error = check(root, None).expect_err("mismatch");
        assert!(error.contains("Tauri 版本不一致"), "{error}");

        // cutover 删除前端依赖后不再比较。
        write(
            &root.join("package-lock.json"),
            "{\"version\":\"0.3.48\",\"packages\":{\"\":{\"version\":\"0.3.48\"}}}",
        );
        check(root, None).expect("no JS api to compare");
    }
}
