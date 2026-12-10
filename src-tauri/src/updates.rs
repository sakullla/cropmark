//! 检查更新与安装确认（R15）。
//!
//! 清单解析、版本比较、下载、minisign 验签与平台安装由 [`crate::updater`]
//! 完成；这里只保留无宿主状态、托盘与设置页共用的确认文案和进程级已知更新。
//! native runtime 负责后台线程、对话框与托盘刷新。

use std::sync::Mutex;

use serde::Serialize;

use crate::i18n;
use crate::updater::{self, InstallForm, UpdateBlockers};

pub use crate::updater::current_version;

/// 已发现的新版本（版本号 + 发布页）；随会话存续，不持久化——重启后重新检查。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KnownUpdate {
    pub version: String,
    pub url: String,
}

/// 进程级已知更新；native 与设置页共用。
static KNOWN_UPDATE: Mutex<Option<KnownUpdate>> = Mutex::new(None);

/// 检查结果：设置页与 native 托盘按 `status` 判别并展示。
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

/// 确认与安装之间重新拉取清单并复核版本，避免确认的版本与实际安装的包不一致。
/// `Ok(None)` 表示版本已变化或不再提供。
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

/// 确认对话框文案：Windows 明确说明应用会退出，不可自更新形态打开页面。
pub fn confirm_prompt(form: InstallForm, version: &str) -> String {
    i18n::tp(
        confirm_message_key(form, current_host_os()),
        &[("version", version)],
    )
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
        let serialized = serde_json::to_value(&up_to_date).unwrap();
        assert_eq!(serialized["status"], "upToDate");
        assert_eq!(serialized["current"], "0.3.36");
        assert!(serialized.get("latest").is_none());

        let available = UpdateStatus::Available {
            current: "0.3.36".into(),
            latest: "0.4.0".into(),
            url: PAGE.into(),
        };
        let serialized = serde_json::to_value(&available).unwrap();
        assert_eq!(serialized["status"], "available");
        assert_eq!(serialized["latest"], "0.4.0");
        assert_eq!(serialized["url"], PAGE);
    }

    #[test]
    fn known_update_is_cleared_when_already_current() {
        publish_known_from_status(&UpdateStatus::Available {
            current: "0.3.36".into(),
            latest: "0.4.0".into(),
            url: PAGE.into(),
        });
        assert_eq!(
            known_update_snapshot(),
            Some(KnownUpdate {
                version: "0.4.0".into(),
                url: PAGE.into()
            })
        );
        publish_known_from_status(&UpdateStatus::UpToDate {
            current: "0.4.0".into(),
        });
        assert_eq!(known_update_snapshot(), None);
    }

    #[test]
    fn confirm_prompt_mentions_the_version() {
        let prompt = confirm_prompt(InstallForm::WindowsNsis, "0.4.0");
        assert!(prompt.contains("0.4.0"));
    }
}
