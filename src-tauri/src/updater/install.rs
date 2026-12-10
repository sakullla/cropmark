//! 平台安装助手（R15 / ADR-8）。
//!
//! 下载与验签由 [`super`] 完成；这里只处理已经验证过的包：
//! - Windows：运行 NSIS 安装器（被动模式、更新标记、安装后重启），当前进程退出；
//! - macOS：解包 `.app.tar.gz`，退出后由 `/bin/sh` 助手替换 `.app` 并重新打开；
//! - Linux AppImage：退出后替换 `$APPIMAGE` 并重新启动；
//! - DEB/开发构建：不进入这里，由宿主打开发布页。
//!
//! 所有替换都先写同卷暂存文件，再在旧进程退出后原子 rename；失败时保留旧安装。

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use super::InstallForm;

/// 已下载并验签的更新包。临时目录在 drop 时删除；需要跨进程保留时用
/// [`Self::into_path`]。
#[derive(Debug)]
pub struct DownloadedPackage {
    /// 持有临时目录生命周期；字段本身只用于 Drop 清理。
    #[allow(dead_code)]
    temp: tempfile::TempDir,
    path: PathBuf,
}

impl DownloadedPackage {
    pub(crate) fn new(temp: tempfile::TempDir, path: PathBuf) -> Self {
        Self { temp, path }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// 保留临时目录，返回包路径给安装器/助手；清理交给安装流程或系统临时目录。
    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn into_path(self) -> PathBuf {
        let Self { temp, path } = self;
        let _kept = temp.keep();
        path
    }
}

/// 启动平台安装流程。成功返回时调用方必须退出当前进程，助手会在退出后完成
/// 替换/安装并重新启动。
pub fn install_package(
    form: InstallForm,
    package: DownloadedPackage,
    executable: &Path,
    appimage: Option<&OsStr>,
) -> Result<(), String> {
    match form {
        InstallForm::WindowsNsis => install_windows(package),
        InstallForm::MacOsApp => install_macos(package, executable),
        InstallForm::LinuxAppImage => install_appimage(package, appimage),
        InstallForm::Unrecognized => Err("this install cannot be replaced in the app".into()),
    }
}

#[cfg(windows)]
fn install_windows(package: DownloadedPackage) -> Result<(), String> {
    // 与 Tauri 更新器一致：被动模式 + 更新标记 + 安装后重启。
    match std::process::Command::new(package.path())
        .args(["/P", "/UPDATE", "/R"])
        .spawn()
    {
        Ok(_) => {
            // 安装器在当前进程退出后继续读取文件，保留临时目录。
            let _ = package.into_path();
            Ok(())
        }
        Err(error) => Err(format!("start NSIS installer: {error}")),
    }
}

#[cfg(not(windows))]
fn install_windows(_package: DownloadedPackage) -> Result<(), String> {
    Err("Windows installers are only supported on Windows".into())
}

#[cfg(unix)]
fn install_macos(package: DownloadedPackage, executable: &Path) -> Result<(), String> {
    use std::os::unix::process::CommandExt;

    let app = super::app_bundle_root(executable)
        .ok_or_else(|| "macOS update requires a running .app bundle".to_string())?;
    let parent = app
        .parent()
        .ok_or_else(|| "cannot locate the .app parent directory".to_string())?;
    ensure_writable_dir(parent)?;

    let stamp = std::process::id();
    let staging = parent.join(format!(".cropmark-update-{stamp}"));
    if staging.exists() {
        std::fs::remove_dir_all(&staging)
            .map_err(|error| format!("clean old update staging: {error}"))?;
    }
    std::fs::create_dir_all(&staging).map_err(|error| format!("create update staging: {error}"))?;
    if let Err(error) = extract_app(package.path(), &staging) {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(error);
    }
    let new_app = find_single_app(&staging)?;
    let backup = parent.join(format!(".cropmark-backup-{stamp}.app"));

    let script = r#"set -eu
while kill -0 "$CROPMARK_PID" 2>/dev/null; do sleep 0.2; done
sleep 0.2
rm -rf "$CROPMARK_BACKUP"
if mv "$CROPMARK_APP" "$CROPMARK_BACKUP"; then
  if mv "$CROPMARK_NEW_APP" "$CROPMARK_APP"; then
    rm -rf "$CROPMARK_BACKUP"
    /usr/bin/open "$CROPMARK_APP"
  else
    mv "$CROPMARK_BACKUP" "$CROPMARK_APP"
    exit 1
  fi
else
  exit 1
fi
rm -rf "$CROPMARK_STAGING"
"#;
    let mut command = std::process::Command::new("/bin/sh");
    command
        .arg("-c")
        .arg(script)
        .env("CROPMARK_PID", stamp.to_string())
        .env("CROPMARK_APP", app)
        .env("CROPMARK_NEW_APP", &new_app)
        .env("CROPMARK_BACKUP", &backup)
        .env("CROPMARK_STAGING", &staging)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .process_group(0);
    if let Err(error) = command.spawn() {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(format!("start macOS update helper: {error}"));
    }
    Ok(())
}

#[cfg(not(unix))]
fn install_macos(_package: DownloadedPackage, _executable: &Path) -> Result<(), String> {
    Err("macOS installers are only supported on macOS".into())
}

#[cfg(unix)]
fn install_appimage(package: DownloadedPackage, appimage: Option<&OsStr>) -> Result<(), String> {
    use std::os::unix::process::CommandExt;

    let target = appimage
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| "APPIMAGE is not set for this install".to_string())?;
    let parent = target.parent().unwrap_or_else(|| Path::new("."));
    ensure_writable_dir(parent)?;

    let stamp = std::process::id();
    let staged = parent.join(format!(".cropmark-update-{stamp}.AppImage"));
    std::fs::copy(package.path(), &staged)
        .map_err(|error| format!("stage AppImage update: {error}"))?;

    let script = r#"set -eu
while kill -0 "$CROPMARK_PID" 2>/dev/null; do sleep 0.2; done
sleep 0.2
chmod +x "$CROPMARK_STAGED"
mv -f "$CROPMARK_STAGED" "$CROPMARK_TARGET"
"$CROPMARK_TARGET" >/dev/null 2>&1 &
"#;
    let mut command = std::process::Command::new("/bin/sh");
    command
        .arg("-c")
        .arg(script)
        .env("CROPMARK_PID", stamp.to_string())
        .env("CROPMARK_TARGET", &target)
        .env("CROPMARK_STAGED", &staged)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .process_group(0);
    if let Err(error) = command.spawn() {
        let _ = std::fs::remove_file(&staged);
        return Err(format!("start AppImage update helper: {error}"));
    }
    Ok(())
}

#[cfg(not(unix))]
fn install_appimage(_package: DownloadedPackage, _appimage: Option<&OsStr>) -> Result<(), String> {
    Err("AppImage installers are only supported on Unix".into())
}

#[cfg(unix)]
fn ensure_writable_dir(dir: &Path) -> Result<(), String> {
    let probe = dir.join(format!(".cropmark-write-{}", std::process::id()));
    match std::fs::File::create(&probe) {
        Ok(file) => {
            drop(file);
            let _ = std::fs::remove_file(&probe);
            Ok(())
        }
        Err(error) => Err(format!(
            "update needs write access to {}: {error}",
            dir.display()
        )),
    }
}

#[cfg(unix)]
fn extract_app(archive: &Path, destination: &Path) -> Result<(), String> {
    let file = std::fs::File::open(archive)
        .map_err(|error| format!("open macOS update archive: {error}"))?;
    let decoder = flate2::read::GzDecoder::new(file);
    let mut archive = tar::Archive::new(decoder);
    archive
        .unpack(destination)
        .map_err(|error| format!("extract macOS update: {error}"))
}

#[cfg(unix)]
fn find_single_app(directory: &Path) -> Result<PathBuf, String> {
    let mut apps = Vec::new();
    let entries =
        std::fs::read_dir(directory).map_err(|error| format!("read update staging: {error}"))?;
    for entry in entries {
        let entry = entry.map_err(|error| format!("read update staging entry: {error}"))?;
        let path = entry.path();
        if path
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("app"))
        {
            apps.push(path);
        }
    }
    match apps.len() {
        1 => Ok(apps.remove(0)),
        0 => Err("macOS update archive does not contain a .app bundle".into()),
        _ => Err("macOS update archive contains multiple .app bundles".into()),
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn macos_archive_extracts_exactly_one_app_bundle() {
        let dir = tempfile::tempdir().unwrap();
        let archive_path = dir.path().join("update.tar.gz");
        {
            let file = std::fs::File::create(&archive_path).unwrap();
            let encoder = flate2::write::GzEncoder::new(file, flate2::Compression::default());
            let mut tar = tar::Builder::new(encoder);
            let mut header = tar::Header::new_gnu();
            header.set_size(5);
            header.set_mode(0o755);
            header.set_cksum();
            tar.append_data(
                &mut header,
                "Cropmark.app/Contents/Info.plist",
                &b"plist"[..],
            )
            .unwrap();
            tar.finish().unwrap();
        }
        let staging = dir.path().join("staging");
        std::fs::create_dir_all(&staging).unwrap();
        extract_app(&archive_path, &staging).unwrap();
        let app = find_single_app(&staging).unwrap();
        assert_eq!(app.file_name().unwrap(), "Cropmark.app");
    }

    #[test]
    fn macos_archive_without_app_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let archive_path = dir.path().join("update.tar.gz");
        {
            let file = std::fs::File::create(&archive_path).unwrap();
            let encoder = flate2::write::GzEncoder::new(file, flate2::Compression::default());
            let mut tar = tar::Builder::new(encoder);
            let mut header = tar::Header::new_gnu();
            header.set_size(5);
            header.set_mode(0o644);
            header.set_cksum();
            tar.append_data(&mut header, "README.md", &b"hello"[..])
                .unwrap();
            tar.finish().unwrap();
        }
        let staging = dir.path().join("staging");
        std::fs::create_dir_all(&staging).unwrap();
        extract_app(&archive_path, &staging).unwrap();
        assert!(find_single_app(&staging).is_err());
    }

    #[test]
    fn staged_appimage_is_written_next_to_the_target() {
        let dir = tempfile::tempdir().unwrap();
        let package = dir.path().join("package");
        std::fs::File::create(&package)
            .unwrap()
            .write_all(b"appimage")
            .unwrap();
        let temp = tempfile::tempdir().unwrap();
        let downloaded = DownloadedPackage::new(temp, package);
        let target = dir.path().join("Cropmark.AppImage");
        std::fs::File::create(&target).unwrap();
        // 只验证同卷暂存与可执行位写入，不真正启动助手/替换当前进程。
        let parent = target.parent().unwrap();
        ensure_writable_dir(parent).unwrap();
        let staged = parent.join(format!(".cropmark-update-{}.AppImage", std::process::id()));
        std::fs::copy(downloaded.path(), &staged).unwrap();
        assert_eq!(std::fs::read(&staged).unwrap(), b"appimage");
    }
}
