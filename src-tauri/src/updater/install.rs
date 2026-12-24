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
    crate::paths::AppPaths::platform()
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

#[cfg(all(test, windows))]
mod windows_tests {
    use super::super::{package_file_name, HostOs};

    /// 回归：Windows 安装器命令必须是带 `.exe` 的完整路径。CreateProcess 对
    /// 无扩展名的程序会追加 `.exe`，这正是旧实现名为 `package` 时失败的原因。
    #[test]
    fn installer_command_targets_an_exe_path() {
        let url = "https://github.com/sakullla/cropmark/releases/download/v9.9.9/Cropmark_9.9.9_x64-setup.exe";
        let name = package_file_name(url, HostOs::Windows);
        let path = std::path::Path::new(&std::env::temp_dir()).join(&name);
        assert_eq!(
            path.extension().and_then(std::ffi::OsStr::to_str),
            Some("exe")
        );
        std::fs::write(&path, b"stub").unwrap();
        let command = std::process::Command::new(&path);
        assert_eq!(std::path::Path::new(command.get_program()), path);
        let _ = std::fs::remove_file(&path);
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::process::ExitStatus;

    const MAC_URL: &str = "https://github.com/sakullla/cropmark/releases/download/v9.9.9/Cropmark_9.9.9_aarch64.app.tar.gz";

    fn write_app(app: &Path, marker: &str) {
        let contents = app.join("Contents");
        std::fs::create_dir_all(&contents).unwrap();
        std::fs::write(contents.join("Info.plist"), marker).unwrap();
    }

    fn write_app_archive(archive: &Path, marker: &str) {
        let file = std::fs::File::create(archive).unwrap();
        let encoder = flate2::write::GzEncoder::new(file, flate2::Compression::default());
        let mut tar = tar::Builder::new(encoder);
        let mut header = tar::Header::new_gnu();
        let body = marker.as_bytes();
        header.set_size(body.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        tar.append_data(&mut header, "Cropmark.app/Contents/Info.plist", body)
            .unwrap();
        tar.finish().unwrap();
    }

    /// 已退出的子进程 PID：助手立即越过 `kill -0` 等待。
    fn exited_pid() -> u32 {
        let mut child = std::process::Command::new("/bin/sh")
            .arg("-c")
            .arg("exit 0")
            .spawn()
            .unwrap();
        child.wait().unwrap();
        child.id()
    }

    fn write_open_stub(directory: &Path, succeed: bool) -> (PathBuf, PathBuf) {
        let log = directory.join("open.log");
        let stub = directory.join("open-stub.sh");
        let body = if succeed {
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$1\" >> '{}'\nexit 0\n",
                log.display()
            )
        } else {
            "#!/bin/sh\nexit 1\n".to_string()
        };
        std::fs::write(&stub, body).unwrap();
        let mut permissions = std::fs::metadata(&stub).unwrap().permissions();
        use std::os::unix::fs::PermissionsExt;
        permissions.set_mode(0o755);
        std::fs::set_permissions(&stub, permissions).unwrap();
        (stub, log)
    }

    fn run_macos_helper(plan: &MacOsReplacePlan, open_bin: &Path) -> ExitStatus {
        macos_helper_command(plan, open_bin)
            .status()
            .expect("helper script runs")
    }

    fn macos_plan(root: &Path, marker: &Path) -> (PathBuf, MacOsReplacePlan) {
        let app = root.join("Cropmark.app");
        write_app(&app, "old");
        let archive = root.join(super::super::package_file_name(
            MAC_URL,
            super::super::HostOs::MacOs,
        ));
        write_app_archive(&archive, "new");
        ensure_writable_dir(root).unwrap();
        let plan =
            plan_macos_replace(&app, &archive, root, exited_pid(), marker.to_path_buf()).unwrap();
        (app, plan)
    }

    /// 真实执行 macOS 替换助手：解包 → 退出后替换 → 重新打开 → 清理暂存。
    #[test]
    fn macos_helper_replaces_the_app_and_relaunches() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("state/update-relaunch-pending");
        let (app, plan) = macos_plan(dir.path(), &marker);
        let (open, log) = write_open_stub(dir.path(), true);

        let status = run_macos_helper(&plan, &open);

        assert!(status.success(), "helper failed: {status:?}");
        assert_eq!(
            std::fs::read_to_string(app.join("Contents/Info.plist")).unwrap(),
            "new"
        );
        assert!(!plan.staging.exists(), "staging left behind");
        assert!(!plan.backup.exists(), "backup left behind");
        assert!(!marker.exists(), "success must not leave a relaunch marker");
        let opened = std::fs::read_to_string(log).unwrap();
        assert!(
            opened.contains(&app.display().to_string()),
            "open not invoked with the replaced app: {opened}"
        );
    }

    /// 新 `.app` 无法就位时恢复旧安装并清理暂存/备份。
    #[test]
    fn macos_helper_rolls_back_when_the_new_app_cannot_be_moved() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("update-relaunch-pending");
        let (app, plan) = macos_plan(dir.path(), &marker);
        let (open, log) = write_open_stub(dir.path(), true);
        // 解包后移走新 .app，使 `mv NEW_APP APP` 失败。
        std::fs::remove_dir_all(&plan.new_app).unwrap();

        let status = run_macos_helper(&plan, &open);

        assert!(!status.success(), "rollback path must fail: {status:?}");
        assert_eq!(
            std::fs::read_to_string(app.join("Contents/Info.plist")).unwrap(),
            "old",
            "old install must be restored"
        );
        assert!(!plan.staging.exists(), "staging left behind");
        assert!(!plan.backup.exists(), "backup left behind after restore");
        assert!(!marker.exists());
        assert!(
            !std::fs::read_to_string(&log)
                .unwrap_or_default()
                .contains(&app.display().to_string()),
            "failed update must not relaunch"
        );
    }

    /// 重新打开失败留下标记，下次启动据此提示（i18n `updates.relaunch_failed`）。
    #[test]
    fn macos_helper_records_a_failed_relaunch_marker() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("state/update-relaunch-pending");
        let (app, plan) = macos_plan(dir.path(), &marker);
        let (open, _log) = write_open_stub(dir.path(), false);

        let status = run_macos_helper(&plan, &open);

        assert_eq!(status.code(), Some(3), "relaunch failure exit code");
        assert_eq!(
            std::fs::read_to_string(app.join("Contents/Info.plist")).unwrap(),
            "new"
        );
        assert!(marker.exists(), "relaunch failure marker must be written");
        assert!(!plan.staging.exists(), "staging left behind");
        assert!(!plan.backup.exists(), "backup left behind");
    }

    /// 本地清单 → 平台条目 → 已下载文件 → 助手替换：验证下载文件名、安装
    /// 后的应用与清理（签名层由 mod.rs 的磁盘验签测试覆盖；真实包签名需要
    /// 发布私钥）。
    #[test]
    fn local_manifest_flows_into_a_temporary_macos_install() {
        let dir = tempfile::tempdir().unwrap();
        let manifest_text = format!(
            r#"{{
                "version": "99.0.0",
                "platforms": {{
                    "darwin-aarch64-app": {{"signature": "sig", "url": "{MAC_URL}"}},
                    "darwin-x86_64-app": {{"signature": "sig", "url": "{MAC_URL}"}}
                }}
            }}"#
        );
        let manifest_path = dir.path().join("latest.json");
        std::fs::write(&manifest_path, &manifest_text).unwrap();
        let manifest =
            super::super::parse_manifest(&std::fs::read_to_string(&manifest_path).unwrap())
                .unwrap();
        let entry = super::super::platform_entry(super::super::InstallForm::MacOsApp, &manifest)
            .unwrap()
            .expect("macOS package");
        assert_eq!(entry.signature, "sig");
        let temp = tempfile::tempdir().unwrap();
        let package_path = temp.path().join(super::super::package_file_name(
            &entry.url,
            super::super::HostOs::MacOs,
        ));
        write_app_archive(&package_path, "new");
        let package = DownloadedPackage::new(temp, package_path);

        let app = dir.path().join("Cropmark.app");
        write_app(&app, "old");
        let marker = dir.path().join("state/update-relaunch-pending");
        let plan = plan_macos_replace(
            &app,
            package.path(),
            dir.path(),
            exited_pid(),
            marker.clone(),
        )
        .unwrap();
        let (open, _log) = write_open_stub(dir.path(), true);

        assert!(run_macos_helper(&plan, &open).success());
        assert_eq!(
            std::fs::read_to_string(app.join("Contents/Info.plist")).unwrap(),
            "new"
        );
        assert!(!marker.exists());
    }

    #[test]
    fn macos_archive_extracts_exactly_one_app_bundle() {
        let dir = tempfile::tempdir().unwrap();
        let archive_path = dir.path().join("update.tar.gz");
        write_app_archive(&archive_path, "plist");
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

    /// AppImage 助手真实执行：退出后 chmod + rename，再启动新文件。
    #[test]
    fn appimage_helper_replaces_and_relaunches_the_target() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("Cropmark.AppImage");
        std::fs::write(&target, b"old").unwrap();
        let package_path = dir.path().join("package.AppImage");
        let started = dir.path().join("started");
        std::fs::write(
            &package_path,
            format!(
                "#!/bin/sh\necho \"$$\" > '{}'\nsleep 5\n",
                started.display()
            ),
        )
        .unwrap();
        let temp = tempfile::tempdir().unwrap();
        let package = DownloadedPackage::new(temp, package_path);
        let staged = dir
            .path()
            .join(format!(".cropmark-update-{}.AppImage", std::process::id()));
        std::fs::copy(package.path(), &staged).unwrap();
        let marker = dir.path().join("update-relaunch-pending");

        let status = appimage_helper_command(&target, &staged, &marker, exited_pid())
            .status()
            .expect("AppImage helper runs");

        assert!(status.success(), "AppImage helper failed: {status:?}");
        assert!(target.exists());
        assert_eq!(
            std::fs::read(&target).unwrap(),
            std::fs::read(package.path()).unwrap()
        );
        assert!(!staged.exists(), "staged AppImage left behind");
        assert!(
            !marker.exists(),
            "successful relaunch must not leave a marker"
        );
        // 等新目标写出 PID，再结束测试启动的假 AppImage。
        let mut pid_text = String::new();
        for _ in 0..50 {
            if let Ok(text) = std::fs::read_to_string(&started) {
                pid_text = text;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(!pid_text.trim().is_empty(), "target was not launched");
        if let Ok(pid) = pid_text.trim().parse::<i32>() {
            let _ = std::process::Command::new("/bin/kill")
                .args(["-9", &pid.to_string()])
                .status();
        }
    }

    /// 暂存文件缺失时助手失败并清理暂存，旧 AppImage 不变。
    #[test]
    fn appimage_helper_keeps_the_old_target_when_staging_fails() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("Cropmark.AppImage");
        std::fs::write(&target, b"old").unwrap();
        let staged = dir
            .path()
            .join(format!(".cropmark-update-{}.AppImage", std::process::id()));
        std::fs::write(&staged, b"broken").unwrap();
        // 模拟暂存文件在助手运行前丢失：chmod 在 set -e 下中止。
        std::fs::remove_file(&staged).unwrap();
        let marker = dir.path().join("update-relaunch-pending");

        let status = appimage_helper_command(&target, &staged, &marker, exited_pid())
            .status()
            .expect("AppImage helper runs");

        assert!(!status.success(), "staging failure must fail: {status:?}");
        assert_eq!(std::fs::read(&target).unwrap(), b"old");
        assert!(!staged.exists());
        assert!(!marker.exists());
    }
}
