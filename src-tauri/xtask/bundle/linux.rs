//! Linux DEB 与 AppImage 安装包。

use std::path::{Path, PathBuf};
use std::process::Command;

use super::{copy_models, packaging_file, Bundle, APP_IDENTIFIER, APP_NAME};
use crate::xtask::util;

const BINARY_NAME: &str = "cropmark";
const LIB_DIR: &str = "usr/lib/cropmark";

/// 生成 `Cropmark_<version>_amd64.deb`；依赖保持最小集合，桌面集成点与旧包一致。
pub(super) fn deb(bundle: &Bundle) -> Result<PathBuf, String> {
    let dpkg_deb =
        util::find_program("DPKG_DEB", "dpkg-deb", &["/usr/bin/dpkg-deb"]).ok_or_else(|| {
            "找不到 dpkg-deb：DEB 安装包需要在 Debian/Ubuntu 上构建（apt-get install dpkg）"
                .to_string()
        })?;
    let stage = bundle.bundle_root.join("deb").join("stage");
    util::remove_dir(&stage)?;
    prepare_tree(bundle, &stage)?;

    let installed_size = installed_size_kib(&stage)?;
    util::write(
        &stage.join("DEBIAN").join("control"),
        control_file(&bundle.version, installed_size).as_bytes(),
    )?;
    util::make_executable(&stage.join(LIB_DIR).join(BINARY_NAME))?;

    let file_name = format!("{APP_NAME}_{}_amd64.deb", bundle.version);
    let output = bundle.output("deb", &file_name);
    if let Some(parent) = output.parent() {
        util::ensure_dir(parent)?;
    }
    util::remove_file(&output)?;
    let mut command = Command::new(dpkg_deb);
    command
        .arg("--build")
        .arg("--root-owner-group")
        .arg(&stage)
        .arg(&output);
    util::run(&mut command, "dpkg-deb --build")?;
    if !util::is_nonempty_file(&output) {
        return Err(format!("DEB 没有生成：{}", output.display()));
    }
    Ok(output)
}

/// 生成 `Cropmark_<version>_amd64.AppImage`；AppDir 布局与 AppRun 见 packaging/linux。
pub(super) fn appimage(bundle: &Bundle) -> Result<PathBuf, String> {
    let tool = util::find_program(
        "APPIMAGETOOL",
        "appimagetool",
        &["/usr/local/bin/appimagetool", "/usr/bin/appimagetool"],
    )
    .ok_or_else(|| {
        "找不到 appimagetool：安装 AppImage 工具（下载 appimagetool 并设置 APPIMAGETOOL）"
            .to_string()
    })?;
    let appdir = bundle
        .bundle_root
        .join("appimage")
        .join(format!("{APP_NAME}.AppDir"));
    util::remove_dir(&appdir)?;
    prepare_tree(bundle, &appdir)?;
    util::make_executable(&appdir.join(LIB_DIR).join(BINARY_NAME))?;

    let app_run = packaging_file(bundle, "linux/AppRun")?;
    util::write(&appdir.join("AppRun"), app_run.as_bytes())?;
    util::make_executable(&appdir.join("AppRun"))?;
    util::copy_file(
        &packaging_file_path(bundle, "linux/cropmark.desktop")?,
        &appdir.join("cropmark.desktop"),
    )?;
    util::copy_file(&bundle.icon("128x128@2x.png"), &appdir.join("cropmark.png"))?;

    let file_name = format!("{APP_NAME}_{}_amd64.AppImage", bundle.version);
    let output = bundle.output("appimage", &file_name);
    if let Some(parent) = output.parent() {
        util::ensure_dir(parent)?;
    }
    util::remove_file(&output)?;
    let mut command = Command::new(tool);
    command
        .arg("--no-appstream")
        .arg(&appdir)
        .arg(&output)
        .env("ARCH", appimage_arch());
    util::run(&mut command, "appimagetool")?;
    if !util::is_nonempty_file(&output) {
        return Err(format!("AppImage 没有生成：{}", output.display()));
    }
    Ok(output)
}

fn link_binary(link: &Path, target: &str) -> Result<(), String> {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link)
            .map_err(|error| format!("创建 {} 链接失败: {error}", link.display()))
    }
    #[cfg(not(unix))]
    {
        let _ = (link, target);
        Err("DEB/AppImage 只能在 Unix 上生成".to_string())
    }
}

fn appimage_arch() -> &'static str {
    match std::env::consts::ARCH {
        "aarch64" => "aarch64",
        _ => "x86_64",
    }
}

/// DEB 与 AppDir 共用的文件树：可执行文件、模型、桌面入口与图标。
fn prepare_tree(bundle: &Bundle, root: &Path) -> Result<(), String> {
    // 可执行文件与模型一起放在 usr/lib/cropmark：运行期按 exe 相邻目录查找模型
    // （`ocr::resolve_model_dir` 的兜底路径），/usr/bin 只提供命令入口链接。
    util::ensure_dir(&root.join("usr/bin"))?;
    util::copy_file(&bundle.binary, &root.join(LIB_DIR).join(BINARY_NAME))?;
    copy_models(bundle, &root.join(LIB_DIR).join("models"))?;
    link_binary(
        &root.join("usr/bin").join(BINARY_NAME),
        &format!("../lib/cropmark/{BINARY_NAME}"),
    )?;

    util::copy_file(
        &packaging_file_path(bundle, "linux/cropmark.desktop")?,
        &root.join("usr/share/applications/cropmark.desktop"),
    )?;
    util::copy_file(
        &bundle.icon("128x128@2x.png"),
        &root.join("usr/share/icons/hicolor/256x256/apps/cropmark.png"),
    )?;
    util::copy_file(
        &bundle.repo_root.join("LICENSE"),
        &root.join("usr/share/doc/cropmark/copyright"),
    )?;
    Ok(())
}

fn packaging_file_path(bundle: &Bundle, relative: &str) -> Result<PathBuf, String> {
    let path = bundle.repo_root.join("packaging").join(relative);
    if !path.is_file() {
        return Err(format!("缺少打包资源：{}", path.display()));
    }
    Ok(path)
}

fn installed_size_kib(root: &Path) -> Result<u64, String> {
    let mut total = 0u64;
    let mut stack = vec![root.to_path_buf()];
    while let Some(path) = stack.pop() {
        for entry in std::fs::read_dir(&path)
            .map_err(|error| format!("读取 {} 失败: {error}", path.display()))?
        {
            let entry = entry.map_err(|error| format!("读取 {} 失败: {error}", path.display()))?;
            let metadata = entry
                .metadata()
                .map_err(|error| format!("读取 {} 失败: {error}", entry.path().display()))?;
            if metadata.is_dir() {
                stack.push(entry.path());
            } else {
                total += metadata.len();
            }
        }
    }
    Ok(total.div_ceil(1024))
}

/// `dpkg-deb` 的控制文件；依赖只列硬需求，portal 保持 recommends。
pub(super) fn control_file(version: &str, installed_size_kib: u64) -> String {
    format!(
        "Package: cropmark
Version: {version}
Architecture: amd64
Maintainer: Cropmark
Section: graphics
Priority: optional
Installed-Size: {installed_size_kib}
Depends: libc6, libssl3, libx11-6, libxcb1, libxcb-randr0, libxdo3
Recommends: xdg-desktop-portal
Homepage: https://github.com/sakullla/cropmark
Description: Cropmark screenshot tool
 Cropmark is an independent desktop screenshot tool. Capture a region,
 window, or screen, annotate, copy or save PNG, and recognize printed
 Chinese and English offline.
 .
 Application id: {APP_IDENTIFIER}
"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn control_file_lists_required_fields() {
        let text = control_file("0.3.48", 12_345);
        assert!(text.contains("Package: cropmark\n"));
        assert!(text.contains("Version: 0.3.48\n"));
        assert!(text.contains("Architecture: amd64\n"));
        assert!(text.contains("Installed-Size: 12345\n"));
        assert!(text.contains("Recommends: xdg-desktop-portal\n"));
        assert!(text.contains("app.cropmark.desktop"));
    }
}
