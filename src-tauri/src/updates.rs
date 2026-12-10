//! 检查更新：legacy Tauri 壳的更新命令与托盘入口（R15）。
//!
//! 清单解析、版本比较、下载、minisign 验签与平台安装由 [`crate::updater`]
//! 完成；这里只保留 Tauri 侧状态、对话框、托盘刷新与退出语义：
//! - 托盘「检查更新」在后台线程查询，结果回主线程用原生对话框反馈；
//! - 设置页「关于」里的检查走 `check_for_updates` command，结果内联展示；
//! - 启动静默检查由「启动时检查更新」开关（默认开）门控，失败只记日志；
//! - 发现新版本时把版本与下载页记入进程级已知更新并重建托盘菜单。
//!   托盘下载项与关于页按钮走同一次确认，不无条件打开发布页。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use serde::Serialize;
use tauri::{AppHandle, Emitter};

use crate::i18n;
use crate::settings;
use crate::updater::{self, InstallForm, UpdateBlockers};

pub use crate::updater::current_version;

/// 已发现的新版本（版本号 + 发布页）；随会话存续，不持久化——重启后重新检查。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KnownUpdate {
    pub version: String,
    pub url: String,
}

/// 进程级已知更新。legacy 与 native 壳共用；native 没有 Tauri managed state。
static KNOWN_UPDATE: Mutex<Option<KnownUpdate>> = Mutex::new(None);

/// 检查结果：前端与 native 设置页按 `status` 判别并展示。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase", tag = "status")]
pub enum UpdateStatus {
    UpToDate {
        current: String,
    },
    Available {
        current: String,
        latest: String,
        url: String,
    },
}

#[derive(Clone, serde::Serialize)]
pub struct KnownUpdateNotice {
    version: Option<String>,
}

pub fn check_update_status() -> Result<UpdateStatus, String> {
    let manifest = updater::fetch_manifest()?;
    let status = evaluate_manifest_status(&manifest)?;
    publish_known_from_status(&status);
    Ok(status)
}

fn evaluate_manifest_status(manifest: &updater::Manifest) -> Result<UpdateStatus, String> {
    let current = semver::Version::parse(current_version()).expect("app version is semver");
    let offer = updater::evaluate_manifest(manifest, &current, updater::current_install_form())?;
    Ok(match offer {
        Some(offer) => UpdateStatus::Available {
            current: current.to_string(),
            latest: offer.version,
            url: offer.release_url,
        },
        None => UpdateStatus::UpToDate {
            current: current.to_string(),
        },
    })
}

/// 运行中的安装形态。由 updater 核心按 OS/调试构建/可执行文件/APPIMAGE 判断。
pub fn current_install_form() -> InstallForm {
    updater::current_install_form()
}

/// 确认与安装之间重新拉取清单并复核版本。legacy 与 native 共用，避免确认的
/// 版本与实际安装的包不一致。`Ok(None)` 表示版本已变化或不再提供。
pub(crate) fn offer_for_expected_version(
    expected: &str,
    form: InstallForm,
) -> Result<Option<updater::UpdateOffer>, String> {
    let manifest = updater::fetch_manifest()?;
    offer_from_manifest(&manifest, expected, form)
}

fn offer_from_manifest(
    manifest: &updater::Manifest,
    expected: &str,
    form: InstallForm,
) -> Result<Option<updater::UpdateOffer>, String> {
    let current = semver::Version::parse(current_version()).expect("app version is semver");
    match updater::evaluate_manifest(manifest, &current, form)? {
        Some(offer) if offer.version == expected => Ok(Some(offer)),
        _ => Ok(None),
    }
}

/// 上次更新助手替换安装后未能重新启动：读取并清除标记，返回是否发生过。
pub fn take_relaunch_failure() -> bool {
    let marker = updater::relaunch_marker_path();
    match std::fs::remove_file(&marker) {
        Ok(()) => {
            log::warn!("previous update installed but could not relaunch");
            true
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
        Err(error) => {
            log::warn!("clear update relaunch marker failed: {error}");
            false
        }
    }
}

/// 重新启动失败的可读提示；macOS 附上隐私与安全允许打开的指引。
pub fn relaunch_failure_message() -> String {
    let base = i18n::t("updates.relaunch_failed");
    if cfg!(target_os = "macos") {
        format!("{base} {}", i18n::t("updates.macos_allow_open"))
    } else {
        base
    }
}

/// legacy 壳启动时提示上一次更新助手未能重新启动。
pub fn notify_pending_relaunch_failure(app: &AppHandle) {
    if !take_relaunch_failure() {
        return;
    }
    let text = relaunch_failure_message();
    let app = app.clone();
    let _ = app.run_on_main_thread(move || {
        dialog(&text, rfd::MessageLevel::Warning, rfd::MessageButtons::Ok);
    });
}

pub fn known_update(_app: &AppHandle) -> Option<KnownUpdate> {
    known_update_snapshot()
}

pub fn known_update_snapshot() -> Option<KnownUpdate> {
    lock(&KNOWN_UPDATE).clone()
}

pub fn publish_known(update: Option<KnownUpdate>) {
    *lock(&KNOWN_UPDATE) = update;
}

pub fn publish_known_from_status(status: &UpdateStatus) {
    publish_known(known_after_check(status));
}

/// 检查结果写回会话内的已知更新。已是最新时清掉，关于页和托盘不再提供安装。
fn known_after_check(status: &UpdateStatus) -> Option<KnownUpdate> {
    match status {
        UpdateStatus::Available { latest, url, .. } => Some(KnownUpdate {
            version: latest.clone(),
            url: url.clone(),
        }),
        UpdateStatus::UpToDate { .. } => None,
    }
}

/// 关于页展示的可安装版本；没有已知更新时不出现安装入口。
fn about_install_version(known: Option<&KnownUpdate>) -> Option<&str> {
    known.map(|known| known.version.as_str())
}

fn set_known_update(app: &AppHandle, update: Option<KnownUpdate>) {
    publish_known(update.clone());
    let version = about_install_version(update.as_ref()).map(str::to_string);
    let _ = app.emit("update-known", KnownUpdateNotice { version });
    let task = app.clone();
    let _ = app.run_on_main_thread(move || crate::tray::refresh_menu(&task));
}

/// 确认对话框文案：Windows 明确说明应用会退出，不可自更新形态打开页面。
pub fn confirm_prompt(form: InstallForm, version: &str) -> String {
    i18n::tp(
        confirm_message_key(form, current_host_os()),
        &[("version", version)],
    )
}

/// 设置页打开时读取启动检查已经记下的版本，确认前不下载。
#[tauri::command]
pub fn known_available_update(app: AppHandle) -> Option<KnownUpdateNotice> {
    let known = known_update(&app);
    let version = about_install_version(known.as_ref())?.to_string();
    Some(KnownUpdateNotice {
        version: Some(version),
    })
}

/// 设置页与托盘共用的检查 command：阻塞 HTTP 放到阻塞线程池，
/// 不占主线程与异步 worker；发现新版本时顺带更新托盘入口。
#[tauri::command]
pub async fn check_for_updates(app: AppHandle) -> Result<UpdateStatus, String> {
    let status = tauri::async_runtime::spawn_blocking(check_update_status)
        .await
        .map_err(|error| error.to_string())??;
    set_known_update(&app, known_after_check(&status));
    Ok(status)
}

/// 打开发布页：有已知新版本时开对应发布页，否则开 releases/latest。
#[tauri::command]
pub fn open_release_page(app: AppHandle) -> Result<(), String> {
    let url = known_update(&app)
        .map(|known| known.url)
        .unwrap_or_else(|| updater::RELEASES_PAGE.to_string());
    crate::system::opener::open_url(&url)
}

/// 启动静默检查：等启动路径结束再联网；失败只记日志，不打扰。
/// 发现新版本时记录并重建托盘菜单，不弹窗、不自动打开浏览器。
pub fn spawn_startup_check(app: AppHandle) {
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(4));
        if !settings::current_update(&app).check_on_startup {
            return;
        }
        match check_update_status() {
            Ok(status) => {
                match &status {
                    UpdateStatus::Available { latest, .. } => {
                        log::info!("update available latest={latest}")
                    }
                    UpdateStatus::UpToDate { .. } => log::info!("update check up to date"),
                }
                set_known_update(&app, known_after_check(&status));
            }
            Err(error) => log::warn!("update check failed: {error}"),
        }
    });
}

/// 托盘「检查更新」：后台线程查询，结果回主线程用原生对话框反馈。
/// macOS 上 rfd 对话框要求主线程，run_on_main_thread 里的模态属常规阻塞。
pub fn run_manual_check(app: &AppHandle) {
    let app = app.clone();
    std::thread::spawn(move || {
        let outcome = check_update_status();
        let task = app.clone();
        let _ = app.run_on_main_thread(move || match outcome {
            Ok(status) => {
                set_known_update(&task, known_after_check(&status));
                match status {
                    UpdateStatus::Available { .. } => begin_update_action(task),
                    UpdateStatus::UpToDate { current } => {
                        let text = i18n::tp("updates.uptodate", &[("version", &current)]);
                        dialog(&text, rfd::MessageLevel::Info, rfd::MessageButtons::Ok);
                    }
                }
            }
            Err(error) => {
                let text = i18n::tp("updates.check_failed", &[("error", &error)]);
                dialog(&text, rfd::MessageLevel::Warning, rfd::MessageButtons::Ok);
            }
        });
    });
}

static UPDATE_ACTION_RUNNING: AtomicBool = AtomicBool::new(false);

/// 托盘下载项与关于页按钮的入口：确认对话框在主线程。
pub fn start_update_action(app: &AppHandle) {
    let app = app.clone();
    let _ = app
        .clone()
        .run_on_main_thread(move || begin_update_action(app));
}

/// 关于页「下载并安装」：与托盘下载项同一条确认路径。
#[tauri::command]
pub fn confirm_available_update(app: AppHandle) -> Result<(), String> {
    start_update_action(&app);
    Ok(())
}

fn begin_update_action(app: AppHandle) {
    if UPDATE_ACTION_RUNNING.swap(true, Ordering::SeqCst) {
        return;
    }
    run_update_action(app);
}

fn run_update_action(app: AppHandle) {
    let Some(known) = known_update(&app) else {
        UPDATE_ACTION_RUNNING.store(false, Ordering::SeqCst);
        return;
    };
    let form = current_install_form();
    let prompt = confirm_prompt(form, &known.version);
    let accepted = dialog(&prompt, rfd::MessageLevel::Info, rfd::MessageButtons::YesNo)
        == rfd::MessageDialogResult::Yes;
    match action_after_confirm(form, accepted) {
        None => UPDATE_ACTION_RUNNING.store(false, Ordering::SeqCst),
        Some(ConfirmedUpdateAction::OpenReleasePage) => {
            if let Err(error) = open_release_page(app) {
                log::warn!("open release page failed: {error}");
            }
            UPDATE_ACTION_RUNNING.store(false, Ordering::SeqCst);
        }
        Some(ConfirmedUpdateAction::Install) => {
            let task = app.clone();
            let expected = known.version.clone();
            tauri::async_runtime::spawn_blocking(move || {
                let notice = install_signed_update(&task, &expected).err();
                let text = notice.as_ref().map(install_notice_text);
                let level = notice.as_ref().map(install_notice_level);
                let posted = task.clone().run_on_main_thread(move || {
                    if let (Some(text), Some(level)) = (text, level) {
                        dialog(&text, level, rfd::MessageButtons::Ok);
                    }
                    UPDATE_ACTION_RUNNING.store(false, Ordering::SeqCst);
                });
                if posted.is_err() {
                    if let Some(text) = notice.as_ref().map(install_notice_text) {
                        log::warn!("update notice: {text}");
                    }
                    UPDATE_ACTION_RUNNING.store(false, Ordering::SeqCst);
                }
            });
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ConfirmedUpdateAction {
    Install,
    OpenReleasePage,
}

enum InstallNotice {
    Busy,
    Unavailable,
    Failed(String),
}

fn install_notice_text(notice: &InstallNotice) -> String {
    match notice {
        InstallNotice::Busy => i18n::t("updates.busy"),
        InstallNotice::Unavailable => i18n::t("updates.install_unavailable"),
        InstallNotice::Failed(error) => i18n::tp("updates.install_failed", &[("error", error)]),
    }
}

fn install_notice_level(notice: &InstallNotice) -> rfd::MessageLevel {
    match notice {
        InstallNotice::Busy => rfd::MessageLevel::Info,
        InstallNotice::Unavailable | InstallNotice::Failed(_) => rfd::MessageLevel::Warning,
    }
}

fn current_update_blockers(app: &AppHandle) -> UpdateBlockers {
    UpdateBlockers {
        capture_session: crate::capture::session::capture_session_present(app),
        recording_active: crate::capture::session::recording_active(app),
        scroll_started: crate::capture::scroll::scroll_session_started(),
    }
}

/// native 壳没有 AppHandle；抓取占用从共享核心读取。
pub fn native_update_blockers() -> UpdateBlockers {
    let host = crate::capture::CaptureHost;
    UpdateBlockers {
        capture_session: crate::capture::session::capture_session_present(&host),
        recording_active: crate::capture::session::recording_active(&host),
        scroll_started: crate::capture::scroll::scroll_session_started(),
    }
}

fn install_signed_update(app: &AppHandle, expected_version: &str) -> Result<(), InstallNotice> {
    if updater::update_install_blocked(current_update_blockers(app)) {
        return Err(InstallNotice::Busy);
    }
    let form = current_install_form();
    let offer = offer_for_expected_version(expected_version, form)
        .map_err(InstallNotice::Failed)?
        .ok_or(InstallNotice::Unavailable)?;
    let entry = offer.package.ok_or(InstallNotice::Unavailable)?;
    if updater::update_install_blocked(current_update_blockers(app)) {
        return Err(InstallNotice::Busy);
    }
    let package = updater::download_and_verify(&entry).map_err(InstallNotice::Failed)?;
    if updater::update_install_blocked(current_update_blockers(app)) {
        return Err(InstallNotice::Busy);
    }
    let executable = std::env::current_exe().unwrap_or_default();
    updater::install_package(
        form,
        package,
        &executable,
        std::env::var_os("APPIMAGE").as_deref(),
    )
    .map_err(InstallNotice::Failed)?;
    // Windows 安装器与 macOS/AppImage 替换助手都要求当前进程先退出。
    app.exit(0);
    Ok(())
}

fn dialog(
    text: &str,
    level: rfd::MessageLevel,
    buttons: rfd::MessageButtons,
) -> rfd::MessageDialogResult {
    rfd::MessageDialog::new()
        .set_title("Cropmark")
        .set_level(level)
        .set_buttons(buttons)
        .set_description(text)
        .show()
}

fn current_host_os() -> updater::HostOs {
    updater::current_host_os()
}

fn confirm_message_key(form: InstallForm, os: updater::HostOs) -> &'static str {
    match form {
        InstallForm::WindowsNsis => "updates.confirm_windows",
        InstallForm::MacOsApp | InstallForm::LinuxAppImage => "updates.confirm_install",
        InstallForm::Unrecognized if os == updater::HostOs::Linux => "updates.open_linux",
        InstallForm::Unrecognized => "updates.open_prompt",
    }
}

fn action_after_confirm(form: InstallForm, accepted: bool) -> Option<ConfirmedUpdateAction> {
    if !accepted {
        return None;
    }
    match form {
        InstallForm::Unrecognized => Some(ConfirmedUpdateAction::OpenReleasePage),
        InstallForm::WindowsNsis | InstallForm::MacOsApp | InstallForm::LinuxAppImage => {
            Some(ConfirmedUpdateAction::Install)
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: &str = "https://github.com/sakullla/cropmark/releases/tag/v9.9.9";

    #[test]
    fn status_serializes_camel_case_with_discriminator() {
        let up_to_date = UpdateStatus::UpToDate {
            current: "0.3.36".into(),
        };
        let value = serde_json::to_value(&up_to_date).unwrap();
        assert_eq!(value["status"], "upToDate");
        assert_eq!(value["current"], "0.3.36");
        let available = UpdateStatus::Available {
            current: "0.3.36".into(),
            latest: "0.3.37".into(),
            url: PAGE.into(),
        };
        let value = serde_json::to_value(&available).unwrap();
        assert_eq!(value["status"], "available");
        assert_eq!(value["latest"], "0.3.37");
        assert_eq!(value["url"], PAGE);
    }

    #[test]
    fn declining_confirm_does_not_install_or_open_a_page() {
        for form in [
            InstallForm::WindowsNsis,
            InstallForm::MacOsApp,
            InstallForm::LinuxAppImage,
            InstallForm::Unrecognized,
        ] {
            assert_eq!(action_after_confirm(form, false), None);
        }
        assert_eq!(
            action_after_confirm(InstallForm::WindowsNsis, true),
            Some(ConfirmedUpdateAction::Install)
        );
        assert_eq!(
            action_after_confirm(InstallForm::MacOsApp, true),
            Some(ConfirmedUpdateAction::Install)
        );
        assert_eq!(
            action_after_confirm(InstallForm::LinuxAppImage, true),
            Some(ConfirmedUpdateAction::Install)
        );
        assert_eq!(
            action_after_confirm(InstallForm::Unrecognized, true),
            Some(ConfirmedUpdateAction::OpenReleasePage)
        );
    }

    #[test]
    fn windows_confirm_text_says_the_app_will_exit() {
        assert_eq!(
            confirm_message_key(InstallForm::WindowsNsis, updater::HostOs::Windows),
            "updates.confirm_windows"
        );
        let zh = i18n::tr(i18n::Language::ZhCn, "updates.confirm_windows");
        let en = i18n::tr(i18n::Language::En, "updates.confirm_windows");
        assert!(zh.contains("退出"), "{zh}");
        assert!(en.to_ascii_lowercase().contains("exit"), "{en}");
    }

    #[test]
    fn known_update_stays_visible_until_a_later_check_is_current() {
        let available = UpdateStatus::Available {
            current: "0.3.42".into(),
            latest: "0.3.43".into(),
            url: PAGE.into(),
        };
        let known = known_after_check(&available);
        assert_eq!(about_install_version(known.as_ref()), Some("0.3.43"));
        let current = UpdateStatus::UpToDate {
            current: "0.3.43".into(),
        };
        let known = known_after_check(&current);
        assert_eq!(about_install_version(known.as_ref()), None);
    }

    #[test]
    fn manifest_status_maps_offer_and_up_to_date() {
        let manifest = updater::parse_manifest(
            r#"{"version":"99.0.0","platforms":{"windows-x86_64-nsis":{"signature":"sig","url":"https://github.com/sakullla/cropmark/releases/download/v99.0.0/a.exe"}}}"#,
        )
        .unwrap();
        let status = evaluate_manifest_status(&manifest).unwrap();
        match status {
            UpdateStatus::Available { latest, url, .. } => {
                assert_eq!(latest, "99.0.0");
                assert_eq!(
                    url,
                    "https://github.com/sakullla/cropmark/releases/tag/v99.0.0"
                );
            }
            other => panic!("expected available, got {other:?}"),
        }
    }

    #[test]
    fn busy_blockers_cover_capture_recording_and_scroll() {
        assert!(!updater::update_install_blocked(UpdateBlockers::default()));
        for blockers in [
            UpdateBlockers {
                capture_session: true,
                ..UpdateBlockers::default()
            },
            UpdateBlockers {
                recording_active: true,
                ..UpdateBlockers::default()
            },
            UpdateBlockers {
                scroll_started: true,
                ..UpdateBlockers::default()
            },
        ] {
            assert!(updater::update_install_blocked(blockers));
        }
    }

    /// 确认后安装前重新拉清单：版本不一致时不再安装，而不是装错版本。
    #[test]
    fn install_rechecks_the_announced_version_against_the_manifest() {
        let manifest = updater::parse_manifest(
            r#"{"version":"99.0.0","platforms":{"windows-x86_64-nsis":{"signature":"sig","url":"https://github.com/sakullla/cropmark/releases/download/v99.0.0/a.exe"}}}"#,
        )
        .unwrap();
        let matched = offer_from_manifest(&manifest, "99.0.0", InstallForm::WindowsNsis)
            .unwrap()
            .expect("matching version is installable");
        assert_eq!(matched.version, "99.0.0");
        assert!(matched.package.is_some());
        assert!(
            offer_from_manifest(&manifest, "99.0.1", InstallForm::WindowsNsis)
                .unwrap()
                .is_none(),
            "changed manifest must not install a different version"
        );
        // 不支持安装的形态保留发布页 offer（package 为空），由确认流程打开发布页。
        let page_only = offer_from_manifest(&manifest, "99.0.0", InstallForm::Unrecognized)
            .unwrap()
            .expect("offer is still returned");
        assert!(page_only.package.is_none());
    }

    /// `updates.relaunch_failed` / `updates.macos_allow_open` 必须有真实文案，
    /// 助手重新启动失败时用它们提示，而不是把键名显示给用户。
    #[test]
    fn relaunch_failure_messages_are_localized() {
        for lang in [i18n::Language::ZhCn, i18n::Language::En] {
            for key in ["updates.relaunch_failed", "updates.macos_allow_open"] {
                let text = i18n::tr(lang, key);
                assert_ne!(text, key, "{key} missing in {lang:?}");
                assert!(!text.trim().is_empty(), "{key} is blank in {lang:?}");
            }
        }
        let message = relaunch_failure_message();
        assert!(!message.trim().is_empty());
        assert!(!message.contains("updates.relaunch_failed"), "{message}");
    }
}
