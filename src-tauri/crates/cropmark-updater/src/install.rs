//! 平台安装助手（R15 / ADR-8）。
//!
//! 下载与验签由 [`super`] 完成；这里只处理已经验证过的包：
//! - Windows：运行 NSIS 安装器（被动模式、更新标记、安装后重启），当前进程退出；
//! - macOS：解包 `.app.tar.gz`，退出后由 `/bin/sh` 助手替换 `.app` 并重新打开；
//! - Linux AppImage：退出后替换 `$APPIMAGE` 并重新启动；
//! - DEB/开发构建：不进入这里，由宿主打开发布页。
//!
//! 所有替换都先写同卷暂存文件，再在旧进程退出后原子 rename；失败时保留旧安装，
//! 并清掉暂存目录。助手无法重新启动时留下 [`RELAUNCH_MARKER_FILE`] 标记，
//! 下次启动由 [`crate::updates`] 提示用户。

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use super::InstallForm;

/// 助手已替换安装但未能重新启动时留下的标记；下次启动读取并提示一次。
pub const RELAUNCH_MARKER_FILE: &str = "update-relaunch-pending";

/// 标记路径与应用数据目录共用根（与设置/历史一致），助手通过环境变量拿到。
pub fn relaunch_marker_path() -> PathBuf {
    cropmark_core::paths::AppPaths::platform()
        .data_dir
        .join(RELAUNCH_MARKER_FILE)
}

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

    /// 保留临时目录，返回包路径给安装器/助手；清理交给安装流程或下次启动的
    /// [`super::sweep_stale_downloads`]。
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
    let marker = relaunch_marker_path();
    match form {
        InstallForm::WindowsNsis => install_windows(package),
        InstallForm::MacOsApp => install_macos(package, executable, &marker),
        InstallForm::LinuxAppImage => install_appimage(package, appimage, &marker),
        InstallForm::Unrecognized => Err("this install cannot be replaced in the app".into()),
    }
}

#[cfg(windows)]
fn install_windows(package: DownloadedPackage) -> Result<(), String> {
    // 与 Tauri 更新器一致：被动模式 + 更新标记 + 安装后重启。安装包文件名
    // 保留 URL 的 `.exe` 后缀（见 `super::package_file_name`），否则
    // CreateProcess 会去找不存在的 `package.exe`。
    match std::process::Command::new(package.path())
        .args(["/P", "/UPDATE", "/R"])
        .spawn()
    {
        Ok(_) => {
            // 安装器在当前进程退出后继续读取文件，保留临时目录；记录路径，
            // 新版本启动时删除（`super::remember_download_dir`）。
            let path = package.into_path();
            if let Some(dir) = path.parent() {
                super::remember_download_dir(dir);
            }
            Ok(())
        }
        Err(error) => Err(format!("start NSIS installer: {error}")),
    }
}

#[cfg(not(windows))]
fn install_windows(_package: DownloadedPackage) -> Result<(), String> {
    Err("Windows installers are only supported on Windows".into())
}

/// macOS 替换计划：助手脚本的全部输入，测试无需真正退出进程即可执行。
#[cfg(unix)]
#[derive(Debug)]
struct MacOsReplacePlan {
    app: PathBuf,
    new_app: PathBuf,
    backup: PathBuf,
    staging: PathBuf,
    pid: u32,
    marker: PathBuf,
}

/// 退出后执行的替换脚本。`trap` 保证任何失败分支都清理暂存目录；旧 `.app`
/// 已移走而新 `.app` 未就位时恢复备份。重新打开失败留下标记后退出 3。
#[cfg(unix)]
const MACOS_HELPER_SCRIPT: &str = r#"set -eu
cleanup() {
  rm -rf "$CROPMARK_STAGING"
}
on_exit() {
  status=$?
  trap - EXIT
  cleanup
  if [ "$status" -ne 0 ] && [ ! -e "$CROPMARK_APP" ] && [ -e "$CROPMARK_BACKUP" ]; then
    mv "$CROPMARK_BACKUP" "$CROPMARK_APP" || true
  fi
  exit "$status"
}
trap on_exit EXIT
while kill -0 "$CROPMARK_PID" 2>/dev/null; do sleep 0.2; done
sleep 0.2
rm -rf "$CROPMARK_BACKUP"
mv "$CROPMARK_APP" "$CROPMARK_BACKUP"
if ! mv "$CROPMARK_NEW_APP" "$CROPMARK_APP"; then
  mv "$CROPMARK_BACKUP" "$CROPMARK_APP"
  exit 1
fi
rm -rf "$CROPMARK_BACKUP"
if "$CROPMARK_OPEN_BIN" "$CROPMARK_APP"; then
  rm -f "$CROPMARK_MARKER"
else
  mkdir -p "$(dirname "$CROPMARK_MARKER")" 2>/dev/null || true
  : > "$CROPMARK_MARKER"
  exit 3
fi
"#;

/// 解包并生成替换计划（同卷暂存 + 唯一 `.app`）。
#[cfg(unix)]
fn plan_macos_replace(
    app: &Path,
    archive: &Path,
    parent: &Path,
    pid: u32,
    marker: PathBuf,
) -> Result<MacOsReplacePlan, String> {
    let staging = parent.join(format!(".cropmark-update-{pid}"));
    if staging.exists() {
        std::fs::remove_dir_all(&staging)
            .map_err(|error| format!("clean old update staging: {error}"))?;
    }
    std::fs::create_dir_all(&staging).map_err(|error| format!("create update staging: {error}"))?;
    if let Err(error) = extract_app(archive, &staging) {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(error);
    }
    let new_app = match find_single_app(&staging) {
        Ok(new_app) => new_app,
        Err(error) => {
            let _ = std::fs::remove_dir_all(&staging);
            return Err(error);
        }
    };
    Ok(MacOsReplacePlan {
        app: app.to_path_buf(),
        new_app,
        backup: parent.join(format!(".cropmark-backup-{pid}.app")),
        staging,
        pid,
        marker,
    })
}

/// 助手命令：脚本只从环境变量取路径，生产与测试执行同一份脚本文本。
#[cfg(unix)]
fn macos_helper_command(plan: &MacOsReplacePlan, open_bin: &Path) -> std::process::Command {
    use std::os::unix::process::CommandExt;

    let mut command = std::process::Command::new("/bin/sh");
    command
        .arg("-c")
        .arg(MACOS_HELPER_SCRIPT)
        .env("CROPMARK_PID", plan.pid.to_string())
        .env("CROPMARK_APP", &plan.app)
        .env("CROPMARK_NEW_APP", &plan.new_app)
        .env("CROPMARK_BACKUP", &plan.backup)
        .env("CROPMARK_STAGING", &plan.staging)
        .env("CROPMARK_MARKER", &plan.marker)
        .env("CROPMARK_OPEN_BIN", open_bin)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .process_group(0);
    command
}

#[cfg(unix)]
fn install_macos(
    package: DownloadedPackage,
    executable: &Path,
    marker: &Path,
) -> Result<(), String> {
    let app = super::app_bundle_root(executable)
        .ok_or_else(|| "macOS update requires a running .app bundle".to_string())?;
    let parent = app
        .parent()
        .ok_or_else(|| "cannot locate the .app parent directory".to_string())?;
    ensure_writable_dir(parent)?;

    let plan = plan_macos_replace(
        app,
        package.path(),
        parent,
        std::process::id(),
        marker.to_path_buf(),
    )?;
    if let Err(error) = macos_helper_command(&plan, Path::new("/usr/bin/open")).spawn() {
        let _ = std::fs::remove_dir_all(&plan.staging);
        return Err(format!("start macOS update helper: {error}"));
    }
    Ok(())
}

#[cfg(not(unix))]
fn install_macos(
    _package: DownloadedPackage,
    _executable: &Path,
    _marker: &Path,
) -> Result<(), String> {
    Err("macOS installers are only supported on macOS".into())
}

/// AppImage 替换脚本：退出后 chmod + 同卷 rename，再启动新文件；短暂存活
/// 检查失败时留下重新启动标记。失败时旧 AppImage 保持原样。
#[cfg(unix)]
const APPIMAGE_HELPER_SCRIPT: &str = r#"set -eu
cleanup() {
  rm -rf "$CROPMARK_STAGED"
}
on_exit() {
  status=$?
  trap - EXIT
  cleanup
  exit "$status"
}
trap on_exit EXIT
while kill -0 "$CROPMARK_PID" 2>/dev/null; do sleep 0.2; done
sleep 0.2
chmod +x "$CROPMARK_STAGED"
mv -f "$CROPMARK_STAGED" "$CROPMARK_TARGET"
"$CROPMARK_TARGET" >/dev/null 2>&1 &
launched=$!
sleep 1
if ! kill -0 "$launched" 2>/dev/null; then
  mkdir -p "$(dirname "$CROPMARK_MARKER")" 2>/dev/null || true
  : > "$CROPMARK_MARKER"
  exit 3
fi
"#;

#[cfg(unix)]
fn appimage_helper_command(
    target: &Path,
    staged: &Path,
    marker: &Path,
    pid: u32,
) -> std::process::Command {
    use std::os::unix::process::CommandExt;

    let mut command = std::process::Command::new("/bin/sh");
    command
        .arg("-c")
        .arg(APPIMAGE_HELPER_SCRIPT)
        .env("CROPMARK_PID", pid.to_string())
        .env("CROPMARK_TARGET", target)
        .env("CROPMARK_STAGED", staged)
        .env("CROPMARK_MARKER", marker)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .process_group(0);
    command
}

#[cfg(unix)]
fn install_appimage(
    package: DownloadedPackage,
    appimage: Option<&OsStr>,
    marker: &Path,
) -> Result<(), String> {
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

    if let Err(error) =
        appimage_helper_command(&target, &staged, marker, std::process::id()).spawn()
    {
        let _ = std::fs::remove_file(&staged);
        return Err(format!("start AppImage update helper: {error}"));
    }
    Ok(())
}

#[cfg(not(unix))]
fn install_appimage(
    _package: DownloadedPackage,
    _appimage: Option<&OsStr>,
    _marker: &Path,
) -> Result<(), String> {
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

#[cfg(any(unix, test))]
fn extract_app(archive: &Path, destination: &Path) -> Result<(), String> {
    let file = std::fs::File::open(archive)
        .map_err(|error| format!("open macOS update archive: {error}"))?;
    let decoder = flate2::read::GzDecoder::new(file);
    let mut archive = tar::Archive::new(decoder);
    archive
        .unpack(destination)
        .map_err(|error| format!("extract macOS update: {error}"))
}

#[cfg(any(unix, test))]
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn updater_archive_extraction_and_single_app_validation() {
        let dir = tempfile::tempdir().expect("temp dir");
        let archive_path = dir.path().join("Cropmark.app.tar.gz");
        {
            let file = std::fs::File::create(&archive_path).unwrap();
            let enc = flate2::write::GzEncoder::new(file, flate2::Compression::fast());
            let mut tar = tar::Builder::new(enc);
            let data = b"binary";
            let mut header = tar::Header::new_gnu();
            header.set_size(data.len() as u64);
            header.set_mode(0o755);
            header.set_cksum();
            tar.append_data(&mut header, "Cropmark.app/Contents/MacOS/cropmark", &data[..])
                .unwrap();
            tar.finish().unwrap();
        }
        let dest = dir.path().join("extract");
        std::fs::create_dir_all(&dest).unwrap();
        extract_app(&archive_path, &dest).expect("extract");
        let app = find_single_app(&dest).expect("single app");
        assert_eq!(app.file_name().and_then(OsStr::to_str), Some("Cropmark.app"));

        // Empty directory rejected
        let empty = dir.path().join("empty");
        std::fs::create_dir_all(&empty).unwrap();
        assert!(find_single_app(&empty).is_err());

        // Multiple .app bundles rejected
        std::fs::create_dir_all(dest.join("Second.app")).unwrap();
        assert!(find_single_app(&dest).is_err());
    }

    #[test]
    fn updater_install_form_rejection_package_name_and_relaunch_marker() {
        let exe_name = super::super::package_file_name(
            "https://github.com/sakullla/cropmark/releases/download/v9.9.9/Cropmark_9.9.9_x64-setup.exe",
            super::super::HostOs::Windows,
        );
        assert!(exe_name.ends_with(".exe"), "{exe_name}");

        let temp = tempfile::tempdir().expect("temp dir");
        let pkg_path = temp.path().join("pkg.bin");
        std::fs::write(&pkg_path, b"stub").unwrap();
        let pkg = DownloadedPackage::new(temp, pkg_path);
        let err = install_package(InstallForm::Unrecognized, pkg, Path::new("cropmark"), None)
            .unwrap_err();
        assert!(err.contains("cannot be replaced"), "{err}");

        assert_eq!(
            relaunch_marker_path().file_name().and_then(OsStr::to_str),
            Some(RELAUNCH_MARKER_FILE)
        );
    }
}
