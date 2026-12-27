//! Cropmark 构建与发布任务（R16 / ADR-10）。
//!
//! 以 `src-tauri/Cargo.toml` 为唯一版本源，用 Cargo 与平台工具完成编译、资源
//! 打包、安装包生成、更新清单与签名校验；不再依赖 Node/npm、Vite 或 Tauri CLI。
//!
//! 子命令：
//! - `check`：版本一致性、发布标签、OCR 模型与打包资产；
//! - `notes`：从 git 提交生成发布说明；
//! - `verify`：校验草稿发布资产唯一且非空；
//! - `sign`：生成 updater 签名与 `latest.json`；
//! - `bundle`：调用平台工具生成 `.app`/DMG/NSIS/DEB/AppImage。
//!
//! 入口见同目录 `main.rs`；本 package 是 `src-tauri` 工作区成员，测试由
//! `cargo test --manifest-path src-tauri/Cargo.toml` 的 default-members 覆盖。

use std::path::{Path, PathBuf};

mod assets;
mod bundle;
mod notes;
mod remap;
mod sign;
mod util;
mod verify;
mod version;

pub const USAGE: &str = "\
xtask — Cropmark 构建与发布任务（无 Node/Tauri CLI）

用法:
  cargo run -p xtask -- [--root <dir>] <子命令> [选项]

子命令:
  check [--tag vX.Y.Z]
      校验版本一致性（以 src-tauri/Cargo.toml 为源）、发布标签、OCR 模型与打包资产。
  notes <tag> [--since <published-tag>] [--output <file>]
      从 git 提交生成发布说明；`<tag>` 必须存在且以 v 开头。
  verify <release.json> <tag>
      校验 GitHub 草稿发布的安装包、updater 资产与 latest.json 唯一且非空。
  sign --artifacts <dir> --tag <tag> [--base-url <url>] [--notes <file>]
       [--secret-key <file>] [--minisign <path>] [--public-key <file>]
      为安装包生成 minisign 签名并写入 latest.json；密钥可用
      TAURI_SIGNING_PRIVATE_KEY（base64 或 minisign 文本）提供。
  bundle --format <app|dmg|app-tar|nsis|deb|appimage>
       [--binary <name>] [--target <triple>] [--debug] [--no-build]
       [--sign-identity <identity>] [--output <path>]
      编译并生成平台安装包；未给 --binary 时使用唯一入口 cropmark。
      macOS 使用 hdiutil/codesign，
      Windows 使用 makensis，Linux 使用 dpkg-deb/appimagetool。

选项:
  --root <dir>   仓库根目录（默认从当前目录向上查找 src-tauri/Cargo.toml）
  --version      打印版本源中的版本号
  -h, --help     显示本帮助
";

/// 仓库根目录（含 `src-tauri/Cargo.toml` 的目录）。
#[derive(Debug, Clone)]
pub struct Repo {
    root: PathBuf,
}

impl Repo {
    pub fn discover(explicit: Option<PathBuf>) -> Result<Self, String> {
        let start = match explicit {
            Some(path) => path,
            None => {
                std::env::current_dir().map_err(|error| format!("读取当前目录失败: {error}"))?
            }
        };
        let start = if start.is_file() {
            start
                .parent()
                .map(Path::to_path_buf)
                .ok_or_else(|| format!("{} 不是目录", start.display()))?
        } else {
            start
        };
        let start = start
            .canonicalize()
            .map_err(|error| format!("解析 {} 失败: {error}", start.display()))?;
        if let Some(root) = find_root(&start) {
            return Ok(Self { root });
        }
        // 兜底：编译期 manifest 目录（`cargo test`/编辑器内直接运行）。
        // xtask 现在是独立 package（src-tauri/xtask），向上两级才是仓库根。
        let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
        if let Some(root) = find_root(manifest) {
            return Ok(Self { root });
        }
        Err(format!(
            "找不到仓库根目录：从 {} 向上未发现 src-tauri/Cargo.toml；请用 --root 指定",
            start.display()
        ))
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn src_tauri(&self) -> PathBuf {
        self.root.join("src-tauri")
    }

    pub fn version(&self) -> Result<version::Release, String> {
        version::read_release(&self.src_tauri())
    }

    /// Cargo 目标目录（尊重 `CARGO_TARGET_DIR` 与全局 `build.target-dir`）。
    pub fn target_dir(&self) -> Result<PathBuf, String> {
        let mut command = std::process::Command::new("cargo");
        command
            .current_dir(&self.root)
            .args(["metadata", "--format-version", "1", "--no-deps"])
            .arg("--manifest-path")
            .arg(self.src_tauri().join("Cargo.toml"));
        let output = command
            .output()
            .map_err(|error| format!("运行 cargo metadata 失败: {error}"))?;
        if !output.status.success() {
            return Err(format!(
                "cargo metadata 失败（{}）\n{}",
                output.status,
                String::from_utf8_lossy(&output.stderr)
            ));
        }
        let metadata: serde_json::Value = serde_json::from_slice(&output.stdout)
            .map_err(|error| format!("解析 cargo metadata 输出失败: {error}"))?;
        metadata
            .get("target_directory")
            .and_then(serde_json::Value::as_str)
            .map(PathBuf::from)
            .ok_or_else(|| "cargo metadata 输出缺少 target_directory".to_string())
    }
}

/// 从 `start` 向上查找仓库根：含 `src-tauri/Cargo.toml`，或自身就是 `src-tauri`。
fn find_root(start: &Path) -> Option<PathBuf> {
    let mut dir = start.to_path_buf();
    loop {
        if dir.join("src-tauri").join("Cargo.toml").is_file() {
            return Some(dir);
        }
        // 允许直接从 src-tauri 内部运行。
        if dir.file_name().is_some_and(|name| name == "src-tauri")
            && dir.join("Cargo.toml").is_file()
        {
            return dir.parent().map(Path::to_path_buf);
        }
        if !dir.pop() {
            return None;
        }
    }
}

/// 解析带值选项的简单命令行。
#[derive(Debug, Default)]
struct Flags {
    positional: Vec<String>,
    values: std::collections::BTreeMap<String, String>,
    switches: std::collections::BTreeSet<String>,
}

impl Flags {
    /// `value_names` 中的选项必须带值；其余 `--xxx` 视为开关。
    fn parse(tokens: &[String], value_names: &[&str]) -> Result<Self, String> {
        let mut flags = Self::default();
        let mut index = 0;
        while index < tokens.len() {
            let token = &tokens[index];
            if let Some(name) = token.strip_prefix("--") {
                let (name, inline) = match name.split_once('=') {
                    Some((name, value)) => (name, Some(value.to_string())),
                    None => (name, None),
                };
                if value_names.contains(&name) {
                    let value = match inline {
                        Some(value) => value,
                        None => {
                            index += 1;
                            tokens
                                .get(index)
                                .ok_or_else(|| format!("`--{name}` 缺少值"))?
                                .clone()
                        }
                    };
                    flags.values.insert(name.to_string(), value);
                } else if inline.is_some() {
                    return Err(format!("`--{name}` 不接受值"));
                } else {
                    flags.switches.insert(name.to_string());
                }
            } else if token.starts_with('-') && token != "-" {
                return Err(format!("未知选项 `{token}`；使用 --help 查看用法"));
            } else {
                flags.positional.push(token.clone());
            }
            index += 1;
        }
        Ok(flags)
    }

    fn value(&self, name: &str) -> Option<&str> {
        self.values.get(name).map(String::as_str)
    }

    fn switch(&self, name: &str) -> bool {
        self.switches.contains(name)
    }

    fn require_positional(&self, index: usize, name: &str) -> Result<&str, String> {
        self.positional
            .get(index)
            .map(String::as_str)
            .ok_or_else(|| format!("缺少 {name}"))
    }

    /// 拒绝拼写错误或与本子命令无关的选项。
    fn reject_unknown(
        &self,
        allowed_values: &[&str],
        allowed_switches: &[&str],
    ) -> Result<(), String> {
        for name in self.values.keys() {
            if !allowed_values.contains(&name.as_str()) {
                return Err(format!("未知选项 `--{name}`；使用 --help 查看用法"));
            }
        }
        for name in &self.switches {
            if !allowed_switches.contains(&name.as_str()) {
                return Err(format!("未知选项 `--{name}`；使用 --help 查看用法"));
            }
        }
        Ok(())
    }
}

/// 命令行入口；`Err` 由调用方打印并非零退出。
pub fn run(args: Vec<String>) -> Result<(), String> {
    let mut args = args;
    let mut root = None;
    if args.first().map(String::as_str) == Some("--root") {
        let value = args.get(1).ok_or_else(|| "`--root` 缺少目录".to_string())?;
        root = Some(PathBuf::from(value));
        args.drain(..2);
    }
    let Some(command) = args.first().cloned() else {
        return Err(USAGE.to_string());
    };
    let tokens = &args[1..];
    match command.as_str() {
        "check" => {
            let flags = Flags::parse(tokens, &["tag"])?;
            flags.reject_unknown(&["tag"], &[])?;
            let repo = Repo::discover(root)?;
            let report = version::check(&repo.root, flags.value("tag"))?;
            let checked = assets::check(&repo.root)?;
            println!(
                "版本、OCR 模型与打包资产校验通过：{}（{} 个版本来源一致，{} 项资产）",
                report.version,
                report.sources.len(),
                checked
            );
            Ok(())
        }
        "notes" => {
            let flags = Flags::parse(tokens, &["output", "since"])?;
            flags.reject_unknown(&["output", "since"], &[])?;
            let tag = flags.require_positional(0, "发布标签")?;
            let repo = Repo::discover(root)?;
            let notes = notes::generate(&repo.root, tag, flags.value("since"))?;
            match flags.value("output") {
                Some(path) => {
                    std::fs::write(path, &notes)
                        .map_err(|error| format!("写入 {path} 失败: {error}"))?;
                    println!("发布说明已写入 {path}");
                }
                None => print!("{notes}"),
            }
            Ok(())
        }
        "verify" => {
            let flags = Flags::parse(tokens, &[]).map_err(|error| format!("{error}\n\n{USAGE}"))?;
            flags.reject_unknown(&[], &[])?;
            let path = flags.require_positional(0, "release.json 路径")?;
            let tag = flags.require_positional(1, "发布标签")?;
            let json = util::read_to_string(Path::new(path))?;
            let names = verify::verify(&json, tag)?;
            println!(
                "发布资产校验通过（{} 个资产）：\n{}",
                names.len(),
                names.join("\n")
            );
            Ok(())
        }
        "sign" => {
            let flags = Flags::parse(
                tokens,
                &[
                    "artifacts",
                    "tag",
                    "base-url",
                    "notes",
                    "secret-key",
                    "minisign",
                    "public-key",
                ],
            )?;
            flags.reject_unknown(
                &[
                    "artifacts",
                    "tag",
                    "base-url",
                    "notes",
                    "secret-key",
                    "minisign",
                    "public-key",
                ],
                &[],
            )?;
            let repo = Repo::discover(root)?;
            let artifacts = flags
                .value("artifacts")
                .ok_or_else(|| "缺少 --artifacts <目录>".to_string())?;
            let tag = flags
                .value("tag")
                .ok_or_else(|| "缺少 --tag <vX.Y.Z>".to_string())?;
            let options = sign::SignOptions {
                artifacts: PathBuf::from(artifacts),
                tag: tag.to_string(),
                base_url: flags.value("base-url").map(str::to_string),
                notes_file: flags.value("notes").map(PathBuf::from),
                secret_key: flags.value("secret-key").map(PathBuf::from),
                minisign: flags.value("minisign").map(PathBuf::from),
                public_key: flags.value("public-key").map(PathBuf::from),
            };
            let report = sign::run(&repo, &options)?;
            println!("{report}");
            Ok(())
        }
        "bundle" => {
            let flags = Flags::parse(
                tokens,
                &["format", "binary", "target", "sign-identity", "output"],
            )?;
            flags.reject_unknown(
                &["format", "binary", "target", "sign-identity", "output"],
                &["debug", "no-build"],
            )?;
            let format = flags
                .value("format")
                .ok_or_else(|| "缺少 --format <app|dmg|app-tar|nsis|deb|appimage>".to_string())?;
            let repo = Repo::discover(root)?;
            let options = bundle::BundleOptions {
                format: bundle::Format::parse(format)?,
                binary: flags.value("binary").map(str::to_string),
                target: flags.value("target").map(str::to_string),
                debug: flags.switch("debug"),
                no_build: flags.switch("no-build"),
                sign_identity: flags.value("sign-identity").map(str::to_string),
                output: flags.value("output").map(PathBuf::from),
            };
            let path = bundle::run(&repo, &options)?;
            println!("{}", path.display());
            Ok(())
        }
        "--version" | "-V" => {
            let repo = Repo::discover(root)?;
            println!("{}", repo.version()?.version);
            Ok(())
        }
        "-h" | "--help" | "help" => {
            print!("{USAGE}");
            Ok(())
        }
        other => Err(format!("未知子命令 `{other}`\n\n{USAGE}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tokens(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| value.to_string()).collect()
    }

    #[test]
    fn xtask_cli_flags_root_discovery_and_fs_utils() {
        let dir = tempfile::tempdir().expect("temp dir");
        let root = dir.path();
        std::fs::create_dir_all(root.join("src-tauri/xtask")).expect("dirs");
        std::fs::write(root.join("src-tauri/Cargo.toml"), "").expect("manifest");
        assert_eq!(
            find_root(&root.join("src-tauri/xtask")),
            Some(root.to_path_buf())
        );
        assert_eq!(find_root(&root.join("src-tauri")), Some(root.to_path_buf()));
        assert_eq!(find_root(root), Some(root.to_path_buf()));
        let outside = tempfile::tempdir().expect("outside");
        assert_eq!(find_root(outside.path()), None);

        let flags = Flags::parse(
            &tokens(&["v1.2.3", "--output", "notes.md", "--tag=v1.2.3", "--debug"]),
            &["output", "tag"],
        )
        .expect("flags");
        assert_eq!(flags.positional, vec!["v1.2.3"]);
        assert_eq!(flags.value("output"), Some("notes.md"));
        assert_eq!(flags.value("tag"), Some("v1.2.3"));
        assert!(flags.switch("debug"));
        assert!(Flags::parse(&tokens(&["--tag"]), &["tag"]).is_err());
        assert!(Flags::parse(&tokens(&["--bogus"]), &[])
            .expect("flags")
            .reject_unknown(&[], &[])
            .is_err());
        assert!(Flags::parse(&tokens(&["-x"]), &[]).is_err());

        // util 文件复制、缺失目录清理与工具回退查找
        let from = root.join("from");
        util::ensure_dir(&from.join("nested")).expect("dirs");
        util::write(&from.join("a.txt"), b"a").expect("write a");
        util::write(&from.join("nested/b.txt"), b"b").expect("write b");
        let to = root.join("to");
        util::copy_dir(&from, &to).expect("copy");
        assert_eq!(util::read_to_string(&to.join("a.txt")).expect("read"), "a");
        assert_eq!(
            util::read_bytes(&to.join("nested/b.txt")).expect("read"),
            b"b"
        );
        util::remove_dir(&root.join("missing")).expect("remove");

        let tool = root.join("fake-tool");
        util::write(&tool, b"#!/bin/sh\n").expect("write");
        let tool_str = tool.to_str().expect("utf-8 path");
        assert_eq!(
            util::find_program(
                "CROPMARK_XTASK_TEST_TOOL_UNSET",
                "definitely-not-a-real-tool",
                &[tool_str],
            )
            .as_deref(),
            Some(tool.as_path())
        );
    }
}
