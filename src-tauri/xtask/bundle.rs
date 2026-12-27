//! 平台安装包生成（ADR-10）。
//!
//! 编译 `cropmark` 后，用平台工具生成发布安装包：
//! - macOS：`Cropmark.app`、`Cropmark_<version>_<arch>.dmg`、`.app.tar.gz`；
//! - Windows：`Cropmark_<version>_x64-setup.exe`（makensis）；
//! - Linux：`Cropmark_<version>_amd64.deb`、`Cropmark_<version>_amd64.AppImage`。
//!
//! 输出仍放在 `target/<triple?>/<profile>/bundle/` 下，方便脚本与 CI 复用旧路径。
//! 安装包只带外部资源：OCR 模型、图标与许可证；字体/贴纸/SVG 图标已内嵌。

use std::path::{Path, PathBuf};
use std::process::Command;

use crate::xtask::util;
use crate::xtask::Repo;

mod linux;
mod macos;
mod windows;

pub const CUTOVER_BINARY: &str = "cropmark";
pub const APP_NAME: &str = "Cropmark";
pub const APP_IDENTIFIER: &str = "app.cropmark.desktop";
pub const MINIMUM_SYSTEM_VERSION: &str = "14.0";

/// 没有 `--binary` 时使用唯一入口 `cropmark`。
pub fn default_binary(_src_tauri: &Path) -> &'static str {
    CUTOVER_BINARY
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    App,
    Dmg,
    AppTar,
    Nsis,
    Deb,
    AppImage,
}

impl Format {
    pub fn parse(value: &str) -> Result<Self, String> {
        Ok(match value {
            "app" => Self::App,
            "dmg" => Self::Dmg,
            "app-tar" | "app_tar" => Self::AppTar,
            "nsis" => Self::Nsis,
            "deb" => Self::Deb,
            "appimage" | "app-image" => Self::AppImage,
            other => {
                return Err(format!(
                    "未知安装包格式 `{other}`；可用 app、dmg、app-tar、nsis、deb、appimage"
                ))
            }
        })
    }
}

#[derive(Debug, Clone)]
pub struct BundleOptions {
    pub format: Format,
    /// `None` 表示按 [`default_binary`] 自动选择。
    pub binary: Option<String>,
    pub target: Option<String>,
    pub debug: bool,
    pub no_build: bool,
    pub sign_identity: Option<String>,
    pub output: Option<PathBuf>,
}

/// 打包上下文：版本、已编译二进制与输出目录。
pub(crate) struct Bundle {
    pub repo_root: PathBuf,
    pub src_tauri: PathBuf,
    pub version: String,
    pub binary: PathBuf,
    pub target: Option<String>,
    pub bundle_root: PathBuf,
    pub output: Option<PathBuf>,
    pub sign_identity: Option<String>,
}

pub fn run(repo: &Repo, options: &BundleOptions) -> Result<PathBuf, String> {
    let release = repo.version()?;
    let version = release.version.to_string();
    let target_dir = repo.target_dir()?;
    let binary_name = match &options.binary {
        Some(binary) => binary.clone(),
        None => default_binary(&repo.src_tauri()).to_string(),
    };

    if !options.no_build {
        build(repo, options, &binary_name)?;
    }
    let profile = if options.debug { "debug" } else { "release" };
    let exe = format!("{}{}", binary_name, if cfg!(windows) { ".exe" } else { "" });
    let binary = match &options.target {
        Some(triple) => target_dir.join(triple).join(profile).join(&exe),
        None => target_dir.join(profile).join(&exe),
    };
    if !binary.is_file() {
        return Err(format!(
            "找不到二进制 {}：先运行 `cargo build --bin {}`，或去掉 --no-build",
            binary.display(),
            binary_name
        ));
    }

    let bundle = Bundle {
        repo_root: repo.root().to_path_buf(),
        src_tauri: repo.src_tauri(),
        version,
        binary,
        target: options.target.clone(),
        bundle_root: match &options.target {
            Some(triple) => target_dir.join(triple).join(profile).join("bundle"),
            None => target_dir.join(profile).join("bundle"),
        },
        output: options.output.clone(),
        sign_identity: options.sign_identity.clone(),
    };
    match options.format {
        Format::App => macos::app(&bundle),
        Format::Dmg => macos::dmg(&bundle),
        Format::AppTar => macos::app_tar(&bundle),
        Format::Nsis => windows::nsis(&bundle),
        Format::Deb => linux::deb(&bundle),
        Format::AppImage => linux::appimage(&bundle),
    }
}

/// 用与发布脚本相同的路径脱敏环境编译；`--debug` 跳过。
fn build(repo: &Repo, options: &BundleOptions, binary: &str) -> Result<(), String> {
    let mut command = Command::new("cargo");
    command
        .current_dir(repo.src_tauri())
        .args(["build", "--locked", "--bin", binary]);
    if options.debug {
        command.arg("--profile").arg("dev");
    } else {
        command.arg("--release");
        for (name, value) in remap_env(repo)? {
            command.env(name, value);
        }
        // CARGO_ENCODED_RUSTFLAGS 取代 config 与 RUSTFLAGS，避免旧值叠加。
        command.env_remove("RUSTFLAGS");
    }
    if let Some(target) = &options.target {
        command.arg("--target").arg(target);
    }
    util::run(&mut command, &format!("cargo build --bin {binary}"))
}

fn remap_env(repo: &Repo) -> Result<Vec<(String, String)>, String> {
    let home = home_dir()?;
    let cargo_home = std::env::var_os("CARGO_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".cargo"));
    let rustup_home = std::env::var_os("RUSTUP_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".rustup"));
    Ok(crate::xtask::remap::release_env(
        repo.root(),
        &home,
        &cargo_home,
        &rustup_home,
        cfg!(windows),
    ))
}

fn home_dir() -> Result<PathBuf, String> {
    if cfg!(windows) {
        std::env::var_os("USERPROFILE")
            .map(PathBuf::from)
            .filter(|path| !path.as_os_str().is_empty())
            .ok_or_else(|| "缺少 USERPROFILE，无法生成路径脱敏前缀".to_string())
    } else {
        std::env::var_os("HOME")
            .map(PathBuf::from)
            .filter(|path| !path.as_os_str().is_empty())
            .ok_or_else(|| "缺少 HOME，无法生成路径脱敏前缀".to_string())
    }
}

impl Bundle {
    /// 目标架构的发布命名：macOS `aarch64`/`x86_64`，Windows `x64`，Linux `amd64`。
    pub(crate) fn arch(&self, family: &str) -> String {
        let triple_arch = self
            .target
            .as_deref()
            .map(|triple| triple.split('-').next().unwrap_or(triple))
            .unwrap_or(std::env::consts::ARCH);
        match family {
            "macos" => triple_arch.to_string(),
            // 发布目标只有 Windows x64；NSIS 资产名固定 _x64-setup.exe。
            "windows" => "x64".to_string(),
            _ => match triple_arch {
                "x86_64" => "amd64".to_string(),
                "aarch64" => "arm64".to_string(),
                other => other.to_string(),
            },
        }
    }

    pub(crate) fn exe_name(&self) -> String {
        self.binary
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or(CUTOVER_BINARY)
            .to_string()
    }

    pub(crate) fn models_dir(&self) -> PathBuf {
        self.src_tauri.join("models")
    }

    pub(crate) fn icon(&self, name: &str) -> PathBuf {
        self.src_tauri.join("icons").join("v2").join(name)
    }

    /// 输出路径：`--output` 优先，否则沿用旧 Tauri bundle 目录布局。
    pub(crate) fn output(&self, kind: &str, file_name: &str) -> PathBuf {
        match &self.output {
            Some(path) => path.clone(),
            None => self.bundle_root.join(kind).join(file_name),
        }
    }
}

/// 渲染 `{{KEY}}` 模板；有未替换占位符时报错而不是带着 `{{` 发布。
pub(crate) fn render_template(template: &str, values: &[(&str, &str)]) -> Result<String, String> {
    let mut rendered = template.to_string();
    for (key, value) in values {
        rendered = rendered.replace(&format!("{{{{{key}}}}}"), value);
    }
    if let Some(start) = rendered.find("{{") {
        let end = rendered[start..]
            .find("}}")
            .map(|offset| start + offset + 2)
            .unwrap_or(rendered.len());
        return Err(format!(
            "模板占位符未替换：{}",
            &rendered[start..end.min(rendered.len())]
        ));
    }
    Ok(rendered)
}

/// 读取 packaging 下的模板文件。
pub(crate) fn packaging_file(bundle: &Bundle, relative: &str) -> Result<String, String> {
    util::read_to_string(&bundle.repo_root.join("packaging").join(relative))
}

/// 复制模型目录；模型缺失直接失败（发布资产校验也会拦截）。
pub(crate) fn copy_models(bundle: &Bundle, to: &Path) -> Result<(), String> {
    for name in crate::xtask::assets::MODELS {
        let path = bundle.models_dir().join(name);
        if !util::is_nonempty_file(&path) {
            return Err(format!("缺少 OCR 模型：{}", path.display()));
        }
        util::copy_file(&path, &to.join(name))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundle_formats_templates_and_platform_packaging_contracts() {
        for (value, expected) in [
            ("app", Format::App),
            ("dmg", Format::Dmg),
            ("app-tar", Format::AppTar),
            ("nsis", Format::Nsis),
            ("deb", Format::Deb),
            ("appimage", Format::AppImage),
        ] {
            assert_eq!(Format::parse(value).expect("format"), expected);
        }
        assert!(Format::parse("msi").is_err());

        let dir = tempfile::tempdir().expect("temp dir");
        assert_eq!(default_binary(dir.path()), CUTOVER_BINARY);

        let rendered = render_template(
            "v{{VERSION}}/{{NAME}}",
            &[("VERSION", "0.3.48"), ("NAME", "Cropmark")],
        )
        .expect("render");
        assert_eq!(rendered, "v0.3.48/Cropmark");
        let error =
            render_template("{{VERSION}} {{MISSING}}", &[("VERSION", "1")]).expect_err("leftover");
        assert!(error.contains("{{MISSING}}"), "{error}");

        // Linux deb control 字段契约
        let control = linux::control_file("0.3.48", 12_345);
        assert!(control.contains("Package: cropmark\n"));
        assert!(control.contains("Version: 0.3.48\n"));
        assert!(control.contains("Architecture: amd64\n"));
        assert!(control.contains("Installed-Size: 12345\n"));
        assert!(control.contains("Recommends: xdg-desktop-portal\n"));
        assert!(control.contains("app.cropmark.desktop"));

        // Windows DirectML.dll 邻接校验
        let binary = dir.path().join("cropmark-native.exe");
        std::fs::write(&binary, b"exe").expect("binary");
        let missing = windows::directml_dll(&binary).expect_err("missing dll");
        assert!(missing.contains("DirectML.dll"), "{missing}");
        std::fs::write(dir.path().join("DirectML.dll"), b"dll").expect("dll");
        assert_eq!(
            windows::directml_dll(&binary).expect("dll"),
            dir.path().join("DirectML.dll")
        );
        std::fs::write(dir.path().join("DirectML.dll"), b"").expect("empty dll");
        assert!(windows::directml_dll(&binary).is_err());

        // macOS .app 相对路径推导
        #[cfg(unix)]
        {
            assert_eq!(
                macos::relative_path(
                    Path::new("/a/Cropmark.app/Contents/MacOS/models"),
                    Path::new("/a/Cropmark.app/Contents/Resources/models"),
                ),
                PathBuf::from("../Resources/models")
            );
            assert_eq!(
                macos::relative_path(Path::new("/a/b/link"), Path::new("/a/b/target")),
                PathBuf::from("target")
            );
        }
    }
}
