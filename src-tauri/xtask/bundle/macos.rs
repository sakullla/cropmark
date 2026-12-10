//! macOS `.app`、DMG 与 updater `.app.tar.gz`。

use std::path::{Path, PathBuf};
use std::process::Command;

use super::{
    copy_models, packaging_file, render_template, Bundle, APP_IDENTIFIER, APP_NAME,
    MINIMUM_SYSTEM_VERSION,
};
use crate::xtask::util;

/// 组装 `Cropmark.app`（带签名），返回 `.app` 路径。
pub(super) fn app(bundle: &Bundle) -> Result<PathBuf, String> {
    ensure_host("macOS")?;
    let codesign = find_tool("CODESIGN", "codesign", &["/usr/bin/codesign"])?;
    assemble(bundle, &codesign, bundle.output.as_deref())
}

fn ensure_host(what: &str) -> Result<(), String> {
    if cfg!(target_os = "macos") {
        Ok(())
    } else {
        Err(format!(
            "{what} 安装包必须在 macOS 上构建（需要 hdiutil/codesign）"
        ))
    }
}

fn find_tool(env: &str, name: &str, fallbacks: &[&str]) -> Result<PathBuf, String> {
    util::find_program(env, name, fallbacks)
        .ok_or_else(|| format!("找不到 {name}：macOS 安装包需要系统自带的 {name}"))
}

fn default_app_path(bundle: &Bundle) -> PathBuf {
    bundle
        .bundle_root
        .join("macos")
        .join(format!("{APP_NAME}.app"))
}

fn assemble(
    bundle: &Bundle,
    codesign: &Path,
    app_override: Option<&Path>,
) -> Result<PathBuf, String> {
    let app = app_override
        .map(Path::to_path_buf)
        .unwrap_or_else(|| default_app_path(bundle));
    util::remove_dir(&app)?;
    let contents = app.join("Contents");
    let macos = contents.join("MacOS");
    let resources = contents.join("Resources");
    util::ensure_dir(&macos)?;
    util::ensure_dir(&resources)?;

    let executable = bundle.exe_name();
    let binary = macos.join(&executable);
    util::copy_file(&bundle.binary, &binary)?;
    util::make_executable(&binary)?;

    util::copy_file(
        &bundle.icon("icon.icns"),
        &resources.join(format!("{APP_NAME}.icns")),
    )?;
    copy_models(bundle, &resources.join("models"))?;
    link_adjacent_models(&macos, &resources)?;
    util::copy_file(
        &bundle.repo_root.join("LICENSE"),
        &resources.join("LICENSE"),
    )?;

    let template = packaging_file(bundle, "macos/Info.plist")?;
    let plist = render_template(
        &template,
        &[
            ("DISPLAY_NAME", APP_NAME),
            ("EXECUTABLE", executable.as_str()),
            ("ICON", APP_NAME),
            ("IDENTIFIER", APP_IDENTIFIER),
            ("VERSION", bundle.version.as_str()),
            ("MINIMUM_SYSTEM_VERSION", MINIMUM_SYSTEM_VERSION),
            ("COPYRIGHT", "Copyright © Cropmark"),
        ],
    )?;
    util::write(&contents.join("Info.plist"), plist.as_bytes())?;

    sign(bundle, codesign, &app)?;
    Ok(app)
}

/// 运行期按“可执行文件相邻”查找随包模型（`ocr::resolve_model_dir` 的兜底
/// 路径），因此 `Contents/MacOS/models` 指向 `Contents/Resources/models`。
fn link_adjacent_models(macos: &Path, resources: &Path) -> Result<(), String> {
    let link = macos.join("models");
    #[cfg(unix)]
    {
        // 必须是包内相对链接：codesign 拒绝指向 bundle 外的符号链接。
        let target = relative_path(&link, &resources.join("models"));
        std::os::unix::fs::symlink(&target, &link)
            .map_err(|error| format!("创建模型链接 {} 失败: {error}", link.display()))
    }
    #[cfg(not(unix))]
    {
        let _ = (link, resources);
        Err("macOS .app 只能在 Unix 上组装".to_string())
    }
}

/// `from` 指向 `to` 的相对路径；两者都在同一 `.app` 内，只需处理 `..` 段。
#[cfg(unix)]
fn relative_path(from: &Path, to: &Path) -> PathBuf {
    let from = from.parent().unwrap_or_else(|| Path::new(""));
    let from_parts: Vec<_> = from.components().collect();
    let to_parts: Vec<_> = to.components().collect();
    let common = from_parts
        .iter()
        .zip(&to_parts)
        .take_while(|(left, right)| left == right)
        .count();
    let mut relative = PathBuf::new();
    for _ in common..from_parts.len() {
        relative.push("..");
    }
    for part in &to_parts[common..] {
        relative.push(part.as_os_str());
    }
    relative
}

fn sign(bundle: &Bundle, codesign: &Path, app: &Path) -> Result<(), String> {
    let identity = bundle
        .sign_identity
        .clone()
        .or_else(|| std::env::var("APPLE_SIGNING_IDENTITY").ok())
        .filter(|value| !value.trim().is_empty())
        // 本地/CI 未提供证书时使用 ad-hoc 签名，与 tauri.macos.conf.json 的 "-" 一致。
        .unwrap_or_else(|| "-".to_string());
    let entitlements = bundle.src_tauri.join("entitlements.plist");
    let mut command = Command::new(codesign);
    command
        .arg("--force")
        .arg("--options")
        .arg("runtime")
        .arg("--identifier")
        .arg(APP_IDENTIFIER);
    if entitlements.is_file() {
        command.arg("--entitlements").arg(&entitlements);
    }
    command.arg("--sign").arg(&identity).arg(app);
    util::run(
        &mut command,
        &format!("codesign（identity={identity}）{}", app.display()),
    )?;

    let mut verify = Command::new(codesign);
    verify
        .arg("--verify")
        .arg("--deep")
        .arg("--strict")
        .arg("--verbose=2")
        .arg(app);
    util::run(&mut verify, "codesign --verify")
}

/// 生成 DMG：暂存目录里放 `.app` 与 `/Applications` 链接，再交给 hdiutil。
pub(super) fn dmg(bundle: &Bundle) -> Result<PathBuf, String> {
    ensure_host("macOS DMG")?;
    let hdiutil = find_tool("HDIUTIL", "hdiutil", &["/usr/bin/hdiutil"])?;
    let codesign = find_tool("CODESIGN", "codesign", &["/usr/bin/codesign"])?;
    let app = assemble(bundle, &codesign, None)?;

    let work = bundle.bundle_root.join("dmg");
    let stage = work.join("stage");
    util::remove_dir(&stage)?;
    util::ensure_dir(&stage)?;
    let staged_app = stage.join(format!("{APP_NAME}.app"));
    util::copy_dir(&app, &staged_app)?;
    symlink_applications(&stage)?;

    let file_name = format!("{APP_NAME}_{}_{}.dmg", bundle.version, bundle.arch("macos"));
    let output = bundle.output("dmg", &file_name);
    if let Some(parent) = output.parent() {
        util::ensure_dir(parent)?;
    }
    util::remove_file(&output)?;
    let mut command = Command::new(hdiutil);
    command
        .arg("create")
        .arg("-volname")
        .arg(APP_NAME)
        .arg("-srcfolder")
        .arg(&stage)
        .arg("-ov")
        .arg("-format")
        .arg("UDZO")
        .arg(&output);
    let result = util::run(&mut command, "hdiutil create");
    util::remove_dir(&stage)?;
    result?;
    if !util::is_nonempty_file(&output) {
        return Err(format!("DMG 没有生成：{}", output.display()));
    }
    Ok(output)
}

fn symlink_applications(stage: &Path) -> Result<(), String> {
    let link = stage.join("Applications");
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink("/Applications", &link)
            .map_err(|error| format!("创建 Applications 链接失败: {error}"))
    }
    #[cfg(not(unix))]
    {
        let _ = &link;
        Err("DMG 只能在 Unix 上创建".to_string())
    }
}

/// updater 用的 `.app.tar.gz`；必须包含单个 `.app`（更新器解包后寻找它）。
pub(super) fn app_tar(bundle: &Bundle) -> Result<PathBuf, String> {
    ensure_host("macOS .app.tar.gz")?;
    let codesign = find_tool("CODESIGN", "codesign", &["/usr/bin/codesign"])?;
    let app = assemble(bundle, &codesign, None)?;
    let file_name = format!(
        "{APP_NAME}_{}_{}.app.tar.gz",
        bundle.version,
        bundle.arch("macos")
    );
    let output = bundle.output("macos", &file_name);
    if let Some(parent) = output.parent() {
        util::ensure_dir(parent)?;
    }
    util::remove_file(&output)?;

    let file = std::fs::File::create(&output)
        .map_err(|error| format!("创建 {} 失败: {error}", output.display()))?;
    let encoder = flate2::write::GzEncoder::new(file, flate2::Compression::default());
    let mut builder = tar::Builder::new(encoder);
    // 保留签名里的符号链接（Contents/MacOS/models）；跟随链接会展开成真实
    // 文件，既放大更新包，也会让解包后的 .app 签名失效。
    builder.follow_symlinks(false);
    builder
        .append_dir_all(format!("{APP_NAME}.app"), &app)
        .map_err(|error| format!("写入 {} 失败: {error}", output.display()))?;
    let encoder = builder
        .into_inner()
        .map_err(|error| format!("完成 tar 失败: {error}"))?;
    encoder
        .finish()
        .map_err(|error| format!("完成 gzip 失败: {error}"))?;
    if !util::is_nonempty_file(&output) {
        return Err(format!("更新归档没有生成：{}", output.display()));
    }
    Ok(output)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn relative_path_walks_up_to_resources() {
        let from = Path::new("/a/Cropmark.app/Contents/MacOS/models");
        let to = Path::new("/a/Cropmark.app/Contents/Resources/models");
        assert_eq!(
            relative_path(from, to),
            PathBuf::from("../Resources/models")
        );
    }

    #[test]
    fn relative_path_handles_siblings() {
        assert_eq!(
            relative_path(Path::new("/a/b/link"), Path::new("/a/b/target")),
            PathBuf::from("target")
        );
    }
}
