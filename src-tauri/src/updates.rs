//! 检查更新与安装确认（R13 / R15）。
//!
//! 清单解析、版本比较、流式下载、minisign 验签与平台安装由 [`crate::updater`]
//! 完成；本模块维护进程级统一异步更新状态机（防重入、代际隔离、逐块取消、
//! `EventLoopProxy` 事件推送）以及托盘与设置关于页共用的确认文案和已知更新。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::Serialize;

use crate::i18n;
use crate::updater::{self, DownloadError, DownloadStage, InstallForm, UpdateBlockers};

pub use crate::updater::current_version;

const PROGRESS_NOTIFY_INTERVAL: Duration = Duration::from_millis(50);

/// 已发现的新版本（版本号 + 发布页）；随会话存续，不持久化——重启后重新检查。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KnownUpdate {
    pub version: String,
    pub url: String,
}

/// 进程级已知更新；native 托盘与设置页共用。
static KNOWN_UPDATE: Mutex<Option<KnownUpdate>> = Mutex::new(None);

/// 可展示的新版本元数据（供设置→关于页更新卡片与内联确认使用）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseInfo {
    pub current: String,
    pub latest: String,
    pub url: String,
    pub pub_date: Option<String>,
    pub notes: Option<String>,
    pub install_form: InstallForm,
}

impl ReleaseInfo {
    pub fn can_install_in_app(&self) -> bool {
        self.install_form != InstallForm::Unrecognized
    }
}

/// 更新失败分类：用于决定卡片「重试」按钮的动作（重新检查 vs 重新下载安装 vs 打开发布页）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureKind {
    Check,
    Busy,
    Unavailable,
    Download,
    Verify,
    Install,
    OpenPage,
}

/// 统一进程级更新状态机阶段。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum UpdatePhase {
    #[default]
    Idle,
    Checking,
    UpToDate {
        current: String,
    },
    Available(ReleaseInfo),
    Downloading {
        release: ReleaseInfo,
        downloaded: u64,
        total: Option<u64>,
    },
    Verifying {
        release: ReleaseInfo,
    },
    Installing {
        release: ReleaseInfo,
    },
    Failed {
        kind: FailureKind,
        message: String,
        release: Option<ReleaseInfo>,
    },
}

/// 推送给 UI 层的只读更新状态快照。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateSnapshot {
    pub generation: u64,
    pub phase: UpdatePhase,
    pub relaunch_notice: Option<String>,
}

impl Default for UpdateSnapshot {
    fn default() -> Self {
        Self {
            generation: 0,
            phase: UpdatePhase::Idle,
            relaunch_notice: None,
        }
    }
}

impl UpdateSnapshot {
    pub fn is_busy(&self) -> bool {
        matches!(
            self.phase,
            UpdatePhase::Checking
                | UpdatePhase::Downloading { .. }
                | UpdatePhase::Verifying { .. }
                | UpdatePhase::Installing { .. }
        )
    }

    pub fn release(&self) -> Option<&ReleaseInfo> {
        match &self.phase {
            UpdatePhase::Available(release)
            | UpdatePhase::Downloading { release, .. }
            | UpdatePhase::Verifying { release }
            | UpdatePhase::Installing { release } => Some(release),
            UpdatePhase::Failed { release, .. } => release.as_ref(),
            UpdatePhase::Idle | UpdatePhase::Checking | UpdatePhase::UpToDate { .. } => None,
        }
    }

    pub fn release_url(&self) -> &str {
        self.release()
            .map(|release| release.url.as_str())
            .filter(|url| updater::is_release_url(url))
            .unwrap_or(updater::RELEASES_PAGE)
    }
}

/// 进程级更新状态机协调器：内置防重入、代际隔离与取消句柄。
#[derive(Default)]
pub(crate) struct UpdateCoordinator {
    generation: u64,
    phase: UpdatePhase,
    active_cancel: Option<Arc<AtomicBool>>,
    relaunch_notice: Option<String>,
    pending_toast: Option<String>,
    quit_requested: bool,
}

impl UpdateCoordinator {
    pub(crate) fn snapshot(&self) -> UpdateSnapshot {
        UpdateSnapshot {
            generation: self.generation,
            phase: self.phase.clone(),
            relaunch_notice: self.relaunch_notice.clone(),
        }
    }

    fn is_busy(&self) -> bool {
        matches!(
            self.phase,
            UpdatePhase::Checking
                | UpdatePhase::Downloading { .. }
                | UpdatePhase::Verifying { .. }
                | UpdatePhase::Installing { .. }
        )
    }

    /// 发起手动检查更新；若当前已有进行中的检查/下载/验签/安装则防重入返回 `None`。
    pub(crate) fn begin_check(&mut self) -> Option<u64> {
        if self.is_busy() {
            return None;
        }
        self.generation = self.generation.wrapping_add(1);
        self.active_cancel = None;
        self.phase = UpdatePhase::Checking;
        Some(self.generation)
    }

    /// 完成一次检查；仅当 `generation` 与当前活跃检查匹配时生效。
    pub(crate) fn finish_check(
        &mut self,
        generation: u64,
        result: Result<Option<ReleaseInfo>, String>,
    ) -> bool {
        if self.generation != generation || !matches!(self.phase, UpdatePhase::Checking) {
            return false;
        }
        match result {
            Ok(Some(release)) => {
                publish_known(Some(KnownUpdate {
                    version: release.latest.clone(),
                    url: release.url.clone(),
                }));
                self.phase = UpdatePhase::Available(release);
            }
            Ok(None) => {
                publish_known(None);
                self.phase = UpdatePhase::UpToDate {
                    current: current_version().to_string(),
                };
            }
            Err(error) => {
                publish_known(None);
                self.phase = UpdatePhase::Failed {
                    kind: FailureKind::Check,
                    message: i18n::tp("updates.check_failed", &[("error", &error)]),
                    release: None,
                };
            }
        }
        true
    }

    /// 启动静默检查发现新版本：仅在空闲态写入，不打断用户已触发的检查或安装。
    pub(crate) fn apply_startup_available(&mut self, release: ReleaseInfo) -> bool {
        if !matches!(self.phase, UpdatePhase::Idle) {
            return false;
        }
        publish_known(Some(KnownUpdate {
            version: release.latest.clone(),
            url: release.url.clone(),
        }));
        self.generation = self.generation.wrapping_add(1);
        self.phase = UpdatePhase::Available(release);
        true
    }

    /// 查找当前可安装的发布信息（允许在 `Available` 或保留了版本信息的 `Failed` 态重试）。
    fn installable_release(&self, expected_version: &str) -> Option<ReleaseInfo> {
        let candidate = match &self.phase {
            UpdatePhase::Available(release) => Some(release),
            UpdatePhase::Failed {
                release: Some(release),
                ..
            } => Some(release),
            _ => None,
        }?;
        if candidate.latest == expected_version && candidate.can_install_in_app() {
            Some(candidate.clone())
        } else {
            None
        }
    }

    /// 开始下载并安装指定版本；内置防重入与取消令牌创建。
    pub(crate) fn begin_install(
        &mut self,
        expected_version: &str,
    ) -> Option<(u64, ReleaseInfo, Arc<AtomicBool>)> {
        if self.is_busy() {
            return None;
        }
        let release = self.installable_release(expected_version)?;
        self.generation = self.generation.wrapping_add(1);
        let cancel = Arc::new(AtomicBool::new(false));
        self.active_cancel = Some(Arc::clone(&cancel));
        self.phase = UpdatePhase::Downloading {
            release: release.clone(),
            downloaded: 0,
            total: None,
        };
        Some((self.generation, release, cancel))
    }

    /// 开始安装前命中抓取/录制占用：保留版本信息并转入可读的 `Failed(Busy)` 供稍后重试。
    pub(crate) fn fail_busy_before_start(&mut self, expected_version: &str) -> bool {
        if self.is_busy() {
            return false;
        }
        let release = self.installable_release(expected_version);
        if release.is_none() {
            return false;
        }
        let message = i18n::t("updates.busy");
        self.generation = self.generation.wrapping_add(1);
        self.phase = UpdatePhase::Failed {
            kind: FailureKind::Busy,
            message,
            release,
        };
        true
    }

    pub(crate) fn report_download_progress(
        &mut self,
        generation: u64,
        downloaded: u64,
        total: Option<u64>,
    ) -> bool {
        if self.generation != generation {
            return false;
        }
        match &mut self.phase {
            UpdatePhase::Downloading {
                downloaded: current_downloaded,
                total: current_total,
                ..
            } => {
                if *current_downloaded == downloaded && *current_total == total {
                    return false;
                }
                *current_downloaded = downloaded;
                *current_total = total;
                true
            }
            _ => false,
        }
    }

    pub(crate) fn enter_verifying(&mut self, generation: u64) -> bool {
        if self.generation != generation {
            return false;
        }
        let UpdatePhase::Downloading { release, .. } = &self.phase else {
            return false;
        };
        self.phase = UpdatePhase::Verifying {
            release: release.clone(),
        };
        true
    }

    pub(crate) fn enter_installing(&mut self, generation: u64) -> bool {
        if self.generation != generation {
            return false;
        }
        let UpdatePhase::Verifying { release } = &self.phase else {
            return false;
        };
        self.active_cancel = None;
        self.phase = UpdatePhase::Installing {
            release: release.clone(),
        };
        true
    }

    /// 取消进行中的下载：立即置位取消令牌、推进代际并回到 `Available`，
    /// 旧下载线程后续的进度或取消错误均被代际隔离忽略。
    pub(crate) fn cancel_download(&mut self) -> bool {
        let UpdatePhase::Downloading { release, .. } = &self.phase else {
            return false;
        };
        let release = release.clone();
        if let Some(cancel) = self.active_cancel.take() {
            cancel.store(true, Ordering::SeqCst);
        }
        self.generation = self.generation.wrapping_add(1);
        self.phase = UpdatePhase::Available(release);
        true
    }

    pub(crate) fn fail_install(
        &mut self,
        generation: u64,
        kind: FailureKind,
        message: String,
        queue_toast: bool,
    ) -> bool {
        if self.generation != generation {
            return false;
        }
        let release = match &self.phase {
            UpdatePhase::Downloading { release, .. }
            | UpdatePhase::Verifying { release }
            | UpdatePhase::Installing { release } => Some(release.clone()),
            _ => return false,
        };
        self.active_cancel = None;
        if queue_toast {
            self.pending_toast = Some(message.clone());
        }
        self.phase = UpdatePhase::Failed {
            kind,
            message,
            release,
        };
        true
    }

    pub(crate) fn mark_quit_requested(&mut self, generation: u64) -> bool {
        if self.generation != generation {
            return false;
        }
        self.active_cancel = None;
        self.quit_requested = true;
        true
    }

    pub(crate) fn record_relaunch_notice(&mut self, message: String) {
        self.relaunch_notice = Some(message);
    }

    pub(crate) fn dismiss_relaunch_notice(&mut self) -> bool {
        self.relaunch_notice.take().is_some()
    }
}

static COORDINATOR: Mutex<UpdateCoordinator> = Mutex::new(UpdateCoordinator {
    generation: 0,
    phase: UpdatePhase::Idle,
    active_cancel: None,
    relaunch_notice: None,
    pending_toast: None,
    quit_requested: false,
});

type UpdateNotifier = Arc<dyn Fn() + Send + Sync>;
static NOTIFIER: Mutex<Option<UpdateNotifier>> = Mutex::new(None);

/// 注册事件循环唤醒回调；更新状态机每次状态变化即零轮询推送通知。
pub fn set_notifier(notifier: UpdateNotifier) {
    *lock(&NOTIFIER) = Some(notifier);
}

fn notify_listeners() {
    let notifier = lock(&NOTIFIER).clone();
    if let Some(notifier) = notifier {
        notifier();
    }
}

/// 读取当前进程级更新状态快照。
pub fn snapshot() -> UpdateSnapshot {
    lock(&COORDINATOR).snapshot()
}

/// 取走后台更新失败产生的非阻塞 Toast 提示（若有）。
pub fn take_pending_toast() -> Option<String> {
    lock(&COORDINATOR).pending_toast.take()
}

/// 安装助手已启动并要求当前进程退出时返回 `true`。
pub fn take_quit_requested() -> bool {
    std::mem::take(&mut lock(&COORDINATOR).quit_requested)
}

/// 记录上次更新替换后未能自动重启的横幅提示，返回同一份可读文案供非阻塞 Toast 展示。
pub fn record_relaunch_failure() -> String {
    let message = relaunch_failure_message();
    lock(&COORDINATOR).record_relaunch_notice(message.clone());
    notify_listeners();
    message
}

pub fn dismiss_relaunch_notice() {
    if lock(&COORDINATOR).dismiss_relaunch_notice() {
        notify_listeners();
    }
}

/// 发起非阻塞更新检查（统一状态机入口，供托盘与设置关于页共用）。
pub fn start_check() -> bool {
    let Some(generation) = lock(&COORDINATOR).begin_check() else {
        return false;
    };
    notify_listeners();
    std::thread::Builder::new()
        .name("cropmark-update-check".into())
        .spawn(move || {
            let result = fetch_release_info(current_install_form());
            let changed = lock(&COORDINATOR).finish_check(generation, result);
            if changed {
                notify_listeners();
            }
        })
        .map_err(|error| {
            let _ = lock(&COORDINATOR).finish_check(generation, Err(error.to_string()));
            notify_listeners();
        })
        .is_ok()
}

/// 启动静默检查：4 秒延迟后复核开关，仅在发现新版本且状态机空闲时更新状态，失败仅记日志。
pub fn start_startup_check() {
    let _ = std::thread::Builder::new()
        .name("cropmark-update-startup".into())
        .spawn(move || {
            std::thread::sleep(Duration::from_secs(4));
            if let Some(context) = crate::context::get() {
                if !context.settings().update.check_on_startup {
                    return;
                }
            }
            match fetch_release_info(current_install_form()) {
                Ok(Some(release)) => {
                    log::info!("update available latest={}", release.latest);
                    if lock(&COORDINATOR).apply_startup_available(release) {
                        notify_listeners();
                    }
                }
                Ok(None) => log::info!("update check up to date"),
                Err(error) => log::warn!("update check failed: {error}"),
            }
        });
}

/// 在应用内联二次确认后发起后台流式下载、验签与安装；零阻塞、防重入、支持中途取消。
pub fn start_install(expected_version: String) -> bool {
    if updater::update_install_blocked(native_update_blockers()) {
        if lock(&COORDINATOR).fail_busy_before_start(&expected_version) {
            notify_listeners();
        }
        return false;
    }
    let Some((generation, release, cancel)) = lock(&COORDINATOR).begin_install(&expected_version)
    else {
        return false;
    };
    notify_listeners();
    let form = release.install_form;
    let spawn = std::thread::Builder::new()
        .name("cropmark-update-install".into())
        .spawn(move || {
            run_install_worker(generation, expected_version, form, cancel);
        });
    if let Err(error) = spawn {
        let message = i18n::tp("updates.install_failed", &[("error", &error.to_string())]);
        if lock(&COORDINATOR).fail_install(generation, FailureKind::Install, message, true) {
            notify_listeners();
        }
        return false;
    }
    true
}

/// 立即取消正在进行的更新下载并回到可安装状态。
pub fn cancel_download() -> bool {
    let cancelled = lock(&COORDINATOR).cancel_download();
    if cancelled {
        notify_listeners();
    }
    cancelled
}

/// 打开本仓库发布页；保留仓库 URL 白名单校验。
pub fn open_release_page(url: Option<&str>) -> Result<(), String> {
    let target = url
        .map(str::trim)
        .filter(|candidate| updater::is_release_url(candidate))
        .unwrap_or(updater::RELEASES_PAGE);
    crate::system::opener::open_url(target)
        .map_err(|error| i18n::tp("updates.check_failed", &[("error", &error)]))
}

fn run_install_worker(
    generation: u64,
    expected_version: String,
    form: InstallForm,
    cancel: Arc<AtomicBool>,
) {
    let fail = |kind: FailureKind, message: String| {
        if lock(&COORDINATOR).fail_install(generation, kind, message, true) {
            notify_listeners();
        }
    };

    if form == InstallForm::Unrecognized {
        fail(
            FailureKind::Unavailable,
            i18n::t("updates.install_unavailable"),
        );
        return;
    }
    if updater::update_install_blocked(native_update_blockers()) {
        fail(FailureKind::Busy, i18n::t("updates.busy"));
        return;
    }
    if cancel.load(Ordering::Relaxed) {
        return;
    }

    let offer = match offer_for_expected_version(&expected_version, form) {
        Ok(Some(offer)) => offer,
        Ok(None) => {
            fail(
                FailureKind::Unavailable,
                i18n::t("updates.install_unavailable"),
            );
            return;
        }
        Err(error) => {
            fail(
                FailureKind::Download,
                i18n::tp("updates.install_failed", &[("error", &error)]),
            );
            return;
        }
    };
    if cancel.load(Ordering::Relaxed) {
        return;
    }
    let Some(entry) = offer.package else {
        fail(
            FailureKind::Unavailable,
            i18n::t("updates.install_unavailable"),
        );
        return;
    };
    if updater::update_install_blocked(native_update_blockers()) {
        fail(FailureKind::Busy, i18n::t("updates.busy"));
        return;
    }

    let mut last_notify: Option<Instant> = None;
    let package = match updater::download_and_verify_with_progress(&entry, &cancel, |stage| {
        match stage {
            DownloadStage::Downloading { downloaded, total } => {
                let is_complete = total.is_some_and(|expected| downloaded >= expected);
                let should_push = last_notify
                    .is_none_or(|previous| previous.elapsed() >= PROGRESS_NOTIFY_INTERVAL)
                    || is_complete;
                if should_push
                    && lock(&COORDINATOR).report_download_progress(generation, downloaded, total)
                {
                    last_notify = Some(Instant::now());
                    notify_listeners();
                }
            }
            DownloadStage::Verifying => {
                if lock(&COORDINATOR).enter_verifying(generation) {
                    notify_listeners();
                }
            }
        }
    }) {
        Ok(package) => package,
        Err(DownloadError::Cancelled) => return,
        Err(DownloadError::Stalled(timeout)) => {
            fail(
                FailureKind::Download,
                i18n::tp(
                    "updates.download_stalled",
                    &[("seconds", &timeout.as_secs().to_string())],
                ),
            );
            return;
        }
        Err(DownloadError::VerifyFailed(error)) => {
            fail(
                FailureKind::Verify,
                i18n::tp("updates.install_failed", &[("error", &error)]),
            );
            return;
        }
        Err(DownloadError::Failed(error)) => {
            fail(
                FailureKind::Download,
                i18n::tp("updates.install_failed", &[("error", &error)]),
            );
            return;
        }
    };

    if cancel.load(Ordering::Relaxed) {
        drop(package);
        return;
    }
    if updater::update_install_blocked(native_update_blockers()) {
        drop(package);
        fail(FailureKind::Busy, i18n::t("updates.busy"));
        return;
    }

    if !lock(&COORDINATOR).enter_installing(generation) {
        drop(package);
        return;
    }
    notify_listeners();

    let executable = match std::env::current_exe() {
        Ok(path) => path,
        Err(error) => {
            drop(package);
            fail(
                FailureKind::Install,
                i18n::tp("updates.install_failed", &[("error", &error.to_string())]),
            );
            return;
        }
    };

    if let Err(error) = updater::install_package(
        form,
        package,
        &executable,
        std::env::var_os("APPIMAGE").as_deref(),
    ) {
        fail(
            FailureKind::Install,
            i18n::tp("updates.install_failed", &[("error", &error)]),
        );
        return;
    }

    if lock(&COORDINATOR).mark_quit_requested(generation) {
        notify_listeners();
    }
}

fn fetch_release_info(form: InstallForm) -> Result<Option<ReleaseInfo>, String> {
    let manifest = updater::fetch_manifest()?;
    release_info_from_manifest(&manifest, form)
}

fn release_info_from_manifest(
    manifest: &updater::Manifest,
    form: InstallForm,
) -> Result<Option<ReleaseInfo>, String> {
    let current = semver::Version::parse(current_version()).expect("app version is semver");
    let offer = updater::evaluate_manifest(manifest, &current, form)?;
    Ok(offer.map(|offer| ReleaseInfo {
        current: current.to_string(),
        latest: offer.version,
        url: offer.release_url,
        pub_date: offer.pub_date,
        notes: offer.notes,
        install_form: form,
    }))
}

/// 格式化下载字节数为易读单位（B / KB / MB / GB）。
pub fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let value = bytes as f64;
    if value >= GB {
        format!("{:.2} GB", value / GB)
    } else if value >= MB {
        format!("{:.1} MB", value / MB)
    } else if value >= KB {
        format!("{:.0} KB", value / KB)
    } else {
        format!("{bytes} B")
    }
}

/// 提取 ISO-8601 发布日期的 `YYYY-MM-DD` 紧凑展示形式。
pub fn format_pub_date(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some((date, _)) = trimmed.split_once('T') {
        if date.len() == 10 {
            return date.to_owned();
        }
    }
    trimmed.to_owned()
}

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

/// 确认提示文案：Windows 明确说明应用会退出，不可自更新形态提示打开发布页。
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

    /// 串行化读写进程级 `KNOWN_UPDATE` 的单元测试，避免并行测试互相污染。
    static KNOWN_TEST_GUARD: Mutex<()> = Mutex::new(());

    fn sample_release(form: InstallForm) -> ReleaseInfo {
        ReleaseInfo {
            current: "0.4.2".into(),
            latest: "9.9.9".into(),
            url: PAGE.into(),
            pub_date: Some("2026-12-20T10:00:00Z".into()),
            notes: Some("Performance and UI improvements".into()),
            install_form: form,
        }
    }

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
        let _guard = lock(&KNOWN_TEST_GUARD);
        publish_known(None);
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

    #[test]
    fn coordinator_prevents_reentrant_checks_and_installs() {
        let _guard = lock(&KNOWN_TEST_GUARD);
        let mut coord = UpdateCoordinator::default();
        let gen1 = coord.begin_check().expect("initial check allowed");
        assert_eq!(coord.begin_check(), None, "duplicate check must be rejected");
        assert!(coord
            .finish_check(gen1, Ok(Some(sample_release(InstallForm::WindowsNsis)))));

        let (dl_gen, _, _cancel) = coord
            .begin_install("9.9.9")
            .expect("install from available allowed");
        assert_eq!(
            coord.begin_check(),
            None,
            "check during download must be rejected"
        );
        assert!(
            coord.begin_install("9.9.9").is_none(),
            "duplicate install must be rejected"
        );

        assert!(coord.enter_verifying(dl_gen));
        assert_eq!(
            coord.begin_check(),
            None,
            "check during verify must be rejected"
        );
        assert!(coord.enter_installing(dl_gen));
        assert_eq!(
            coord.begin_check(),
            None,
            "check during install must be rejected"
        );
    }

    #[test]
    fn coordinator_cancel_sets_flag_advances_generation_and_isolates_stale_events() {
        let _guard = lock(&KNOWN_TEST_GUARD);
        let mut coord = UpdateCoordinator::default();
        let check_gen = coord.begin_check().unwrap();
        let release = sample_release(InstallForm::WindowsNsis);
        assert!(coord.finish_check(check_gen, Ok(Some(release.clone()))));

        let (dl_gen, _, cancel) = coord.begin_install("9.9.9").unwrap();
        assert!(coord.report_download_progress(dl_gen, 1024, Some(4096)));
        assert!(!cancel.load(Ordering::Relaxed));

        assert!(coord.cancel_download());
        assert!(cancel.load(Ordering::Relaxed), "cancel flag must be set");
        assert_eq!(coord.snapshot().phase, UpdatePhase::Available(release.clone()));
        assert!(
            coord.snapshot().generation > dl_gen,
            "cancel must advance generation"
        );

        // 旧代际的进度与失败回执必须被彻底隔离忽略。
        assert!(!coord.report_download_progress(dl_gen, 2048, Some(4096)));
        assert!(!coord.enter_verifying(dl_gen));
        assert!(!coord.fail_install(dl_gen, FailureKind::Download, "stale".into(), true));
        assert_eq!(coord.snapshot().phase, UpdatePhase::Available(release));
        assert!(coord.pending_toast.is_none());
    }

    #[test]
    fn coordinator_preserves_release_on_failure_and_allows_retry() {
        let _guard = lock(&KNOWN_TEST_GUARD);
        let mut coord = UpdateCoordinator::default();
        let check_gen = coord.begin_check().unwrap();
        let release = sample_release(InstallForm::MacOsApp);
        assert!(coord.finish_check(check_gen, Ok(Some(release.clone()))));

        assert!(coord.fail_busy_before_start("9.9.9"));
        assert!(matches!(
            coord.snapshot().phase,
            UpdatePhase::Failed {
                kind: FailureKind::Busy,
                release: Some(_),
                ..
            }
        ));

        // 失败后仍可直接重试安装同一版本。
        let (retry_gen, retried, _) = coord.begin_install("9.9.9").expect("retry allowed");
        assert_eq!(retried, release);
        assert!(coord.fail_install(retry_gen, FailureKind::Verify, "bad sig".into(), true));
        assert_eq!(coord.pending_toast.as_deref(), Some("bad sig"));
        assert_eq!(coord.snapshot().release(), Some(&release));
    }

    #[test]
    fn coordinator_unrecognized_install_form_cannot_begin_in_app_install() {
        let _guard = lock(&KNOWN_TEST_GUARD);
        let mut coord = UpdateCoordinator::default();
        let check_gen = coord.begin_check().unwrap();
        let release = sample_release(InstallForm::Unrecognized);
        assert!(!release.can_install_in_app());
        assert!(coord.finish_check(check_gen, Ok(Some(release))));
        assert!(coord.begin_install("9.9.9").is_none());
    }

    #[test]
    fn coordinator_startup_update_does_not_override_active_check() {
        let _guard = lock(&KNOWN_TEST_GUARD);
        publish_known(None);
        let mut coord = UpdateCoordinator::default();
        let active = coord.begin_check().unwrap();
        assert!(!coord.apply_startup_available(sample_release(InstallForm::WindowsNsis)));
        assert_eq!(coord.snapshot().phase, UpdatePhase::Checking);
        assert_eq!(
            known_update_snapshot(),
            None,
            "rejected startup update must not pollute known_update_snapshot"
        );

        // 手动检查失败后，启动检查同样不得覆盖或污染托盘已知更新。
        assert!(coord.finish_check(active, Err("network offline".into())));
        assert!(!coord.apply_startup_available(sample_release(InstallForm::WindowsNsis)));
        assert!(matches!(
            coord.snapshot().phase,
            UpdatePhase::Failed {
                kind: FailureKind::Check,
                release: None,
                ..
            }
        ));
        assert_eq!(known_update_snapshot(), None);
    }

    #[test]
    fn coordinator_failed_recheck_clears_stale_known_update() {
        let _guard = lock(&KNOWN_TEST_GUARD);
        publish_known(None);
        let mut coord = UpdateCoordinator::default();
        let release = sample_release(InstallForm::WindowsNsis);
        assert!(coord.apply_startup_available(release.clone()));
        assert_eq!(
            known_update_snapshot(),
            Some(KnownUpdate {
                version: release.latest.clone(),
                url: release.url.clone(),
            })
        );

        let recheck = coord.begin_check().unwrap();
        assert!(coord.finish_check(recheck, Err("timeout".into())));
        assert_eq!(
            known_update_snapshot(),
            None,
            "failed manual check must clear stale known_update so tray matches About card"
        );
    }

    #[test]
    fn coordinator_relaunch_notice_records_and_dismisses() {
        let mut coord = UpdateCoordinator::default();
        assert_eq!(coord.snapshot().relaunch_notice, None);
        coord.record_relaunch_notice("relaunch failed".into());
        assert_eq!(
            coord.snapshot().relaunch_notice.as_deref(),
            Some("relaunch failed")
        );
        assert!(coord.dismiss_relaunch_notice());
        assert_eq!(coord.snapshot().relaunch_notice, None);
        assert!(!coord.dismiss_relaunch_notice());
    }

    #[test]
    fn format_helpers_produce_clean_output() {
        assert_eq!(format_bytes(0), "0 B");
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(1024), "1 KB");
        assert_eq!(format_bytes(15 * 1024 * 1024 + 512 * 1024), "15.5 MB");
        assert_eq!(format_pub_date("2026-12-20T16:30:00Z"), "2026-12-20");
        assert_eq!(format_pub_date("2026-12-20"), "2026-12-20");
    }
}
