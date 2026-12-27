//! 无 Tauri 依赖的更新器核心（R15 / ADR-8）。
//!
//! - 读取现有 GitHub 发布端点上的 `latest.json`，不改变端点、清单格式或
//!   minisign 公钥体系；
//! - 只接受本仓库 `releases/download/` 下的 https 包地址；
//! - 下载后先按 minisign 公钥验签，再交给平台安装助手；
//! - 抓取/录制占用由宿主传入 [`UpdateBlockers`] 判断，核心本身不依赖 UI。
//!
//! legacy Tauri 壳与 `cropmark-native` 共用这里的清单解析、版本比较、下载、
//! 验签和平台安装计划；两边只负责对话框、退出与托盘状态。

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant, SystemTime};

use base64::Engine as _;
use serde::Deserialize;
use ureq::tls::{RootCerts, TlsConfig, TlsProvider};

mod install;

pub use install::{install_package, relaunch_marker_path, DownloadedPackage};

/// 现有发布工作流生成的更新清单地址；与 0.3.48 发布配置中的端点一致。
pub const MANIFEST_URL: &str =
    "https://github.com/sakullla/cropmark/releases/latest/download/latest.json";
/// 无法在应用内安装时打开的发布页。
pub const RELEASES_PAGE: &str = "https://github.com/sakullla/cropmark/releases/latest";
/// 发布页必须仍指向本仓库，防止被篡改的清单把浏览器带去任意地址。
pub const RELEASE_URL_PREFIX: &str = "https://github.com/sakullla/cropmark/";
/// 更新包只从本仓库的 release 资产下载。
pub const DOWNLOAD_URL_PREFIX: &str = "https://github.com/sakullla/cropmark/releases/download/";
/// 0.3.48 发布配置里的 minisign 公钥（base64 编码的 minisign.pub）。
pub const PUBLIC_KEY_B64: &str = "dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWduIHB1YmxpYyBrZXk6IDdBMjcyN0I1MkVFODE0QTIKUldTaUZPZ3V0U2NuZW5iWTAwK2xkYUkrNmd2SUE5TTlqSnlpSTZWcWVwRGtWUDZ2M3kzbnlNVTUK";

const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
/// 安装包下载单独配置超时：`latest.json` 的 10 秒端到端预算只适合几十 KB 的
/// 清单，50MB 量级的安装包不能复用（正常带宽下也会超时）。
const DOWNLOAD_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const DOWNLOAD_RESPONSE_TIMEOUT: Duration = Duration::from_secs(30);
/// 512MB 上限的响应体预算；50MB 包在 300KB/s 的慢链路也只需约 3 分钟。
const DOWNLOAD_BODY_TIMEOUT: Duration = Duration::from_secs(20 * 60);
const DOWNLOAD_TOTAL_TIMEOUT: Duration = Duration::from_secs(30 * 60);
/// 单次网络读取断流保护：连续超过该时长无新字节到达即中止下载并清理临时目录，
/// 避免僵死连接静默卡住整个 20 分钟总预算。
pub const DOWNLOAD_STALL_TIMEOUT: Duration = Duration::from_secs(30);
const DOWNLOAD_CHUNK_BYTES: usize = 64 * 1024;
const DOWNLOAD_POLL_STEP: Duration = Duration::from_millis(50);
const MANIFEST_LIMIT_BYTES: u64 = 512 * 1024;
/// 更新包上限。安装包远小于此值；异常超大响应在中途失败，避免写满磁盘。
const PACKAGE_LIMIT_BYTES: u64 = 512 * 1024 * 1024;
/// 下载临时目录前缀（与 [`tempfile::Builder::prefix`] 一致）；启动清理由此前缀识别。
pub(crate) const DOWNLOAD_DIR_PREFIX: &str = "cropmark-update-";
/// 启动清理只删除明显超过安装时间的残留，避免误删正在进行的更新。
const STALE_DOWNLOAD_AGE: Duration = Duration::from_secs(6 * 60 * 60);
/// Windows 安装器需要在应用退出后继续读取安装包；成功启动新版本时的确认
/// 文件，下次启动按记录删除对应临时目录（比按时间等待更快回收）。
const CLEANUP_MARKER_FILE: &str = "update-cleanup-pending";

/// 平台条目保留旧客户端使用的 Base64 签名，也接受原始 minisign 文本。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct PlatformEntry {
    pub signature: String,
    pub url: String,
}

/// GitHub 发布工作流生成的更新清单。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Manifest {
    pub version: String,
    #[serde(default)]
    pub notes: Option<String>,
    #[serde(default)]
    pub pub_date: Option<String>,
    pub platforms: BTreeMap<String, PlatformEntry>,
}

/// 当前安装形态。只由操作系统、调试构建、可执行文件路径和 `APPIMAGE` 决定，
/// 不新增用户设置。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallForm {
    WindowsNsis,
    MacOsApp,
    LinuxAppImage,
    /// 无法在应用内替换（例如 DEB 安装、开发构建）；确认后打开发布页。
    Unrecognized,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostOs {
    Windows,
    MacOs,
    Linux,
    Other,
}

/// 用户确认后的安装目标。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateOffer {
    pub version: String,
    /// 发布页地址；`package` 为空时回退到这里。
    pub release_url: String,
    /// 可选发布日期（来自清单 `pub_date`）。
    pub pub_date: Option<String>,
    /// 可选更新说明（来自清单 `notes`）。
    pub notes: Option<String>,
    /// 平台更新包；不支持应用内安装时为空。
    pub package: Option<PlatformEntry>,
}

/// 流式下载与验签阶段回调事件。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DownloadStage {
    Downloading {
        downloaded: u64,
        total: Option<u64>,
    },
    Verifying,
}

/// 流式下载与验签的结构化错误。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DownloadError {
    Cancelled,
    Stalled(Duration),
    VerifyFailed(String),
    Failed(String),
}

impl DownloadError {
    pub fn into_message(self) -> String {
        match self {
            Self::Cancelled => "update download cancelled".into(),
            Self::Stalled(timeout) => {
                format!("update download stalled after {}s", timeout.as_secs())
            }
            Self::VerifyFailed(error) | Self::Failed(error) => error,
        }
    }
}

/// 抓取占用。任一为真就拒绝下载和安装。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct UpdateBlockers {
    pub capture_session: bool,
    pub recording_active: bool,
    pub scroll_started: bool,
}

impl UpdateBlockers {
    pub fn any(self) -> bool {
        self.capture_session || self.recording_active || self.scroll_started
    }
}

pub fn current_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// 发布 tag/版本 → 语义化版本：去掉单个 v/V 前缀；无法解析返回 None。
pub fn parse_release_tag(tag: &str) -> Option<semver::Version> {
    let trimmed = tag.trim();
    let stripped = trimmed.strip_prefix(['v', 'V']).unwrap_or(trimmed);
    semver::Version::parse(stripped).ok()
}

/// 发布页必须仍落在本仓库。
pub fn is_release_url(url: &str) -> bool {
    let url = url.trim();
    url.starts_with(RELEASE_URL_PREFIX) && !url.chars().any(char::is_whitespace)
}

/// 更新包地址必须是本仓库 release 资产上的 https 地址。
pub fn is_allowed_download_url(url: &str) -> bool {
    let url = url.trim();
    url.starts_with(DOWNLOAD_URL_PREFIX) && !url.chars().any(char::is_whitespace)
}

/// 由版本构造对应 tag 的发布页。
pub fn release_page_for(version: &semver::Version) -> String {
    format!("https://github.com/sakullla/cropmark/releases/tag/v{version}")
}

/// 稳定版安装不接收预发布标记；其余仍按语义化版本「更高才提供」。
pub fn release_offered(current: &semver::Version, latest: &semver::Version) -> bool {
    if !latest.pre.is_empty() && current.pre.is_empty() {
        return false;
    }
    latest > current
}

pub fn update_install_blocked(blockers: UpdateBlockers) -> bool {
    blockers.any()
}

pub fn current_host_os() -> HostOs {
    if cfg!(windows) {
        HostOs::Windows
    } else if cfg!(target_os = "macos") {
        HostOs::MacOs
    } else if cfg!(target_os = "linux") {
        HostOs::Linux
    } else {
        HostOs::Other
    }
}

/// 运行中的可执行文件所在 `.app` 根目录。
pub(crate) fn app_bundle_root(executable: &Path) -> Option<&Path> {
    executable.ancestors().skip(1).find(|ancestor| {
        ancestor.file_name().is_some_and(|name| {
            Path::new(name)
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("app"))
        })
    })
}

pub(crate) fn classify_install_form(
    os: HostOs,
    debug_build: bool,
    executable: &Path,
    appimage: Option<&OsStr>,
) -> InstallForm {
    match os {
        HostOs::Windows if !debug_build => InstallForm::WindowsNsis,
        HostOs::MacOs if app_bundle_root(executable).is_some() => InstallForm::MacOsApp,
        HostOs::Linux if appimage.is_some_and(|value| !value.is_empty()) => {
            InstallForm::LinuxAppImage
        }
        _ => InstallForm::Unrecognized,
    }
}

pub fn current_install_form() -> InstallForm {
    let executable = std::env::current_exe().unwrap_or_default();
    classify_install_form(
        current_host_os(),
        cfg!(debug_assertions),
        &executable,
        std::env::var_os("APPIMAGE").as_deref(),
    )
}

/// macOS 进程架构：清单 key 必须与运行中的二进制一致，Intel Mac 不能优先
/// 拿到 aarch64 的 `.app`。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)] // 单平台构建只构造一个变体；测试覆盖其余排序。
pub(crate) enum MacArch {
    Aarch64,
    X86_64,
    Other,
}

pub(crate) fn current_mac_arch() -> MacArch {
    #[cfg(target_arch = "aarch64")]
    {
        MacArch::Aarch64
    }
    #[cfg(target_arch = "x86_64")]
    {
        MacArch::X86_64
    }
    #[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
    {
        MacArch::Other
    }
}

/// 当前安装形态可用的清单 key，按优先级从具体到通用。
fn platform_keys(form: InstallForm, arch: MacArch) -> &'static [&'static str] {
    match form {
        InstallForm::WindowsNsis => &["windows-x86_64-nsis", "windows-x86_64"],
        InstallForm::MacOsApp => match arch {
            MacArch::X86_64 => &["darwin-x86_64-app", "darwin-x86_64"],
            MacArch::Aarch64 | MacArch::Other => &[
                "darwin-aarch64-app",
                "darwin-aarch64",
                "darwin-x86_64-app",
                "darwin-x86_64",
            ],
        },
        InstallForm::LinuxAppImage => &["linux-x86_64-appimage", "linux-x86_64"],
        InstallForm::Unrecognized => &[],
    }
}

fn validate_platform_entry(entry: &PlatformEntry) -> Result<(), String> {
    if !is_allowed_download_url(&entry.url) {
        return Err(format!(
            "update url is not an allowed release asset: {}",
            entry.url
        ));
    }
    if entry.signature.trim().is_empty() {
        return Err("update manifest has an empty signature".into());
    }
    Ok(())
}

/// 选择当前安装形态对应的平台条目并校验地址/签名存在。
pub fn platform_entry(
    form: InstallForm,
    manifest: &Manifest,
) -> Result<Option<PlatformEntry>, String> {
    platform_entry_for_arch(form, manifest, current_mac_arch())
}

fn platform_entry_for_arch(
    form: InstallForm,
    manifest: &Manifest,
    arch: MacArch,
) -> Result<Option<PlatformEntry>, String> {
    let keys = platform_keys(form, arch);
    if keys.is_empty() {
        return Ok(None);
    }
    for key in keys {
        if let Some(entry) = manifest.platforms.get(*key) {
            validate_platform_entry(entry)?;
            return Ok(Some(entry.clone()));
        }
    }
    Err(format!(
        "update manifest has no package for {}",
        match form {
            InstallForm::WindowsNsis => "windows-x86_64",
            InstallForm::MacOsApp => match arch {
                MacArch::X86_64 => "darwin-x86_64",
                _ => "darwin-aarch64",
            },
            InstallForm::LinuxAppImage => "linux-x86_64",
            InstallForm::Unrecognized => "unsupported",
        }
    ))
}

/// 解析并比较清单。`Ok(None)` 表示无需更新；返回的 offer 在支持的安装形态
/// 下一定带已经过地址校验的 `package`。
pub fn evaluate_manifest(
    manifest: &Manifest,
    current: &semver::Version,
    form: InstallForm,
) -> Result<Option<UpdateOffer>, String> {
    let latest = parse_release_tag(&manifest.version)
        .ok_or_else(|| format!("unrecognized update version: {}", manifest.version))?;
    if !release_offered(current, &latest) {
        return Ok(None);
    }
    let release_url = release_page_for(&latest);
    if !is_release_url(&release_url) {
        return Err(format!(
            "update release page is outside the repository: {release_url}"
        ));
    }
    let package = platform_entry(form, manifest)?;
    let pub_date = manifest
        .pub_date
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned);
    let notes = manifest
        .notes
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned);
    Ok(Some(UpdateOffer {
        version: latest.to_string(),
        release_url,
        pub_date,
        notes,
        package,
    }))
}

pub fn parse_manifest(text: &str) -> Result<Manifest, String> {
    serde_json::from_str(text).map_err(|error| format!("update manifest JSON: {error}"))
}

/// ureq 的 TLS provider 默认是 Rustls，与启用的 cargo feature 无关，未选用时
/// 首个 https 请求会直接 panic，必须显式选 NativeTls；根证书走系统信任库。
fn tls_config() -> TlsConfig {
    TlsConfig::builder()
        .provider(TlsProvider::NativeTls)
        .root_certs(RootCerts::PlatformVerifier)
        .build()
}

/// 清单请求：小响应，10 秒端到端预算足够，也避免启动检查长时间挂起。
fn http_agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(Some(REQUEST_TIMEOUT))
        .tls_config(tls_config())
        .build()
        .new_agent()
}

/// 安装包下载：连接/响应头短超时，响应体与整体预算按安装包大小放宽。
/// 不复用 [`http_agent`] 的 10 秒全局超时。
fn download_agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_connect(Some(DOWNLOAD_CONNECT_TIMEOUT))
        .timeout_recv_response(Some(DOWNLOAD_RESPONSE_TIMEOUT))
        .timeout_recv_body(Some(DOWNLOAD_BODY_TIMEOUT))
        .timeout_global(Some(DOWNLOAD_TOTAL_TIMEOUT))
        .tls_config(tls_config())
        .build()
        .new_agent()
}

fn user_agent() -> String {
    format!("Cropmark/{}", current_version())
}

/// 下载临时目录里用的文件名：保留发布资产的 URL 后缀。
///
/// Windows 的 `CreateProcess` 对无扩展名的可执行文件会自行追加 `.exe`，
/// 把 NSIS 安装包写成 `package` 会让安装器启动失败；因此至少保留 `.exe`。
/// URL 末段只接受安全字符，异常/无扩展名时按平台回退。
pub(crate) fn package_file_name(url: &str, host: HostOs) -> String {
    let without_query = url.split(['?', '#']).next().unwrap_or(url);
    if let Some(name) = without_query.rsplit('/').next() {
        let name = name.trim();
        if is_safe_package_name(name) {
            return name.to_string();
        }
    }
    fallback_package_name(host).to_string()
}

fn is_safe_package_name(name: &str) -> bool {
    if name.is_empty() || name.len() > 128 || name == "." || name == ".." {
        return false;
    }
    let mut chars = name.chars();
    let has_extension = name
        .rsplit_once('.')
        .is_some_and(|(stem, extension)| !stem.is_empty() && !extension.is_empty());
    has_extension
        && chars.all(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '.' | '-' | '_' | '+')
        })
}

fn fallback_package_name(host: HostOs) -> &'static str {
    match host {
        HostOs::Windows => "cropmark-update.exe",
        HostOs::MacOs => "cropmark-update.app.tar.gz",
        HostOs::Linux => "cropmark-update.AppImage",
        HostOs::Other => "cropmark-update.bin",
    }
}

/// 下载目标路径：临时目录 + 保留后缀的文件名。
fn download_path(temp_root: &Path, url: &str, host: HostOs) -> PathBuf {
    temp_root.join(package_file_name(url, host))
}

/// 启动时清理异常退出遗留的更新下载目录（Windows 安装器需要文件在进程退出后
/// 继续存在）。先删除上次更新明确留下的目录，再按时间清理崩溃残留。
pub fn sweep_stale_downloads() {
    let temp = std::env::temp_dir();
    let mut removed = sweep_pending_removals_in(&cleanup_marker_path(), &temp);
    removed += sweep_stale_downloads_in(&temp, STALE_DOWNLOAD_AGE, SystemTime::now());
    if removed > 0 {
        log::info!("removed {removed} stale update download(s)");
    }
}

fn cleanup_marker_path() -> PathBuf {
    cropmark_core::paths::AppPaths::platform()
        .data_dir
        .join(CLEANUP_MARKER_FILE)
}

/// 记录下载临时目录，供下次启动删除。仅用于 Windows 安装器：启动后写入，
/// 安装器读取完毕、新版本启动时清理。
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn remember_download_dir(dir: &Path) {
    let marker = cleanup_marker_path();
    if let Some(parent) = marker.parent() {
        if let Err(error) = std::fs::create_dir_all(parent) {
            log::warn!("create update cleanup marker dir failed: {error}");
            return;
        }
    }
    let line = format!("{}\n", dir.display());
    if let Err(error) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&marker)
        .and_then(|mut file| std::io::Write::write_all(&mut file, line.as_bytes()))
    {
        log::warn!("record update cleanup marker failed: {error}");
    }
}

/// 删除确认文件里记录、且仍位于系统临时目录下带下载前缀的目录。
fn sweep_pending_removals_in(marker: &Path, allowed_root: &Path) -> usize {
    let Ok(text) = std::fs::read_to_string(marker) else {
        return 0;
    };
    let mut removed = 0;
    for line in text.lines().map(str::trim).filter(|line| !line.is_empty()) {
        let path = Path::new(line);
        let allowed = path.parent() == Some(allowed_root)
            && path
                .file_name()
                .is_some_and(|name| name.to_string_lossy().starts_with(DOWNLOAD_DIR_PREFIX));
        if !allowed {
            continue;
        }
        let result = if path.is_dir() {
            std::fs::remove_dir_all(path)
        } else {
            std::fs::remove_file(path)
        };
        if result.is_ok() {
            removed += 1;
        }
    }
    let _ = std::fs::remove_file(marker);
    removed
}

fn sweep_stale_downloads_in(root: &Path, max_age: Duration, now: SystemTime) -> usize {
    let Ok(entries) = std::fs::read_dir(root) else {
        return 0;
    };
    let mut removed = 0;
    for entry in entries.flatten() {
        if !entry
            .file_name()
            .to_string_lossy()
            .starts_with(DOWNLOAD_DIR_PREFIX)
        {
            continue;
        }
        let path = entry.path();
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        let age = metadata
            .modified()
            .ok()
            .and_then(|modified| now.duration_since(modified).ok())
            .unwrap_or_default();
        if age < max_age {
            continue;
        }
        let result = if metadata.is_dir() {
            std::fs::remove_dir_all(&path)
        } else {
            std::fs::remove_file(&path)
        };
        if result.is_ok() {
            removed += 1;
        }
    }
    removed
}

/// 查询并解析 `latest.json`。清单读取上限 512KB，避免异常响应耗尽内存。
pub fn fetch_manifest() -> Result<Manifest, String> {
    let mut response = http_agent()
        .get(MANIFEST_URL)
        .header("User-Agent", &user_agent())
        .call()
        .map_err(|error| format!("update manifest: {error}"))?;
    let text = response
        .body_mut()
        .with_config()
        .limit(MANIFEST_LIMIT_BYTES)
        .read_to_string()
        .map_err(|error| format!("update manifest body: {error}"))?;
    parse_manifest(&text)
}

/// 生产公钥：历史发布配置中的 base64 值解码成 minisign.pub 文本。
pub fn minisign_public_key() -> Result<minisign_verify::PublicKey, String> {
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(PUBLIC_KEY_B64.trim())
        .map_err(|error| format!("update public key base64: {error}"))?;
    let text =
        String::from_utf8(decoded).map_err(|error| format!("update public key utf8: {error}"))?;
    minisign_verify::PublicKey::decode(&text).map_err(|error| format!("update public key: {error}"))
}

/// 验签一个已下载文件。优先流式验证（预哈希签名），旧格式回退到整文件读取。
pub fn verify_file(path: &Path, signature: &str) -> Result<(), String> {
    verify_file_with_key(path, signature, &minisign_public_key()?)
}

/// 用给定公钥验签磁盘文件；测试与旧格式回退共用。
pub fn verify_file_with_key(
    path: &Path,
    signature: &str,
    key: &minisign_verify::PublicKey,
) -> Result<(), String> {
    let signature = signature.trim();
    let decoded;
    let text = if signature.starts_with("untrusted comment:") {
        signature
    } else {
        decoded = base64::engine::general_purpose::STANDARD
            .decode(signature)
            .map_err(|error| format!("update signature base64: {error}"))?;
        std::str::from_utf8(&decoded).map_err(|error| format!("update signature: {error}"))?
    };
    let signature = minisign_verify::Signature::decode(text)
        .map_err(|error| format!("update signature: {error}"))?;
    let mut file = File::open(path).map_err(|error| format!("open downloaded update: {error}"))?;
    match key.verify_stream(&signature) {
        Ok(mut verifier) => {
            let mut buffer = [0u8; 64 * 1024];
            loop {
                let read = file
                    .read(&mut buffer)
                    .map_err(|error| format!("read downloaded update: {error}"))?;
                if read == 0 {
                    break;
                }
                verifier.update(&buffer[..read]);
            }
            verifier
                .finalize()
                .map_err(|error| format!("update signature verification failed: {error}"))
        }
        Err(minisign_verify::Error::UnsupportedLegacyMode) => {
            let bytes =
                std::fs::read(path).map_err(|error| format!("read downloaded update: {error}"))?;
            verify_bytes(key, &bytes, &signature)
        }
        Err(error) => Err(format!("update signature: {error}")),
    }
}

/// 用给定公钥验证内存数据；测试与旧格式回退共用。
pub fn verify_bytes(
    public_key: &minisign_verify::PublicKey,
    data: &[u8],
    signature: &minisign_verify::Signature,
) -> Result<(), String> {
    public_key
        .verify(data, signature, true)
        .map_err(|error| format!("update signature verification failed: {error}"))
}

/// 下载更新包到临时目录并验签。返回对象在 drop 时清理临时目录；安装时通过
/// [`DownloadedPackage::into_path`] 保留文件给安装助手。
pub fn download_and_verify(entry: &PlatformEntry) -> Result<DownloadedPackage, String> {
    let never_cancel = AtomicBool::new(false);
    download_and_verify_with_progress(entry, &never_cancel, |_| {})
        .map_err(DownloadError::into_message)
}

/// 支持流式进度回调、逐块即时取消（自动清理临时目录）与单次读取断流超时的
/// 下载并验签入口。保留 URL 白名单、大小上限与 `minisign` 离线验签安全边界。
pub fn download_and_verify_with_progress<F>(
    entry: &PlatformEntry,
    cancel: &AtomicBool,
    mut on_stage: F,
) -> Result<DownloadedPackage, DownloadError>
where
    F: FnMut(DownloadStage),
{
    validate_platform_entry(entry).map_err(DownloadError::Failed)?;
    if cancel.load(Ordering::Relaxed) {
        return Err(DownloadError::Cancelled);
    }
    let temp = tempfile::Builder::new()
        .prefix(DOWNLOAD_DIR_PREFIX)
        .tempdir()
        .map_err(|error| DownloadError::Failed(format!("create update temp dir: {error}")))?;
    let path = download_path(temp.path(), &entry.url, current_host_os());
    let mut file = File::create(&path)
        .map_err(|error| DownloadError::Failed(format!("create update file: {error}")))?;
    let response = download_agent()
        .get(&entry.url)
        .header("User-Agent", &user_agent())
        .call()
        .map_err(|error| DownloadError::Failed(format!("download update: {error}")))?;
    if cancel.load(Ordering::Relaxed) {
        return Err(DownloadError::Cancelled);
    }
    let body = response.into_body();
    let total = body.content_length().filter(|size| *size > 0);
    on_stage(DownloadStage::Downloading {
        downloaded: 0,
        total,
    });
    let reader = body.into_with_config().limit(PACKAGE_LIMIT_BYTES).reader();
    stream_reader_to_file(
        reader,
        &mut file,
        total,
        PACKAGE_LIMIT_BYTES,
        DOWNLOAD_STALL_TIMEOUT,
        cancel,
        &mut on_stage,
    )?;
    drop(file);
    if cancel.load(Ordering::Relaxed) {
        return Err(DownloadError::Cancelled);
    }
    on_stage(DownloadStage::Verifying);
    verify_file(&path, &entry.signature).map_err(DownloadError::VerifyFailed)?;
    if cancel.load(Ordering::Relaxed) {
        return Err(DownloadError::Cancelled);
    }
    Ok(DownloadedPackage::new(temp, path))
}

fn stream_reader_to_file<R, F>(
    mut reader: R,
    file: &mut File,
    total: Option<u64>,
    limit: u64,
    stall_timeout: Duration,
    cancel: &AtomicBool,
    on_stage: &mut F,
) -> Result<u64, DownloadError>
where
    R: Read + Send + 'static,
    F: FnMut(DownloadStage),
{
    if cancel.load(Ordering::Relaxed) {
        return Err(DownloadError::Cancelled);
    }
    let (tx, rx) = mpsc::sync_channel::<Result<Vec<u8>, std::io::Error>>(4);
    std::thread::Builder::new()
        .name("cropmark-update-reader".into())
        .spawn(move || {
            let mut buf = vec![0u8; DOWNLOAD_CHUNK_BYTES];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) => {
                        let _ = tx.send(Ok(Vec::new()));
                        break;
                    }
                    Ok(read) => {
                        if tx.send(Ok(buf[..read].to_vec())).is_err() {
                            break;
                        }
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(error) => {
                        let _ = tx.send(Err(error));
                        break;
                    }
                }
            }
        })
        .map_err(|error| DownloadError::Failed(format!("spawn update reader: {error}")))?;

    let poll_step = DOWNLOAD_POLL_STEP.min(stall_timeout.max(Duration::from_millis(1)));
    let mut downloaded = 0u64;
    let mut last_progress = Instant::now();

    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(DownloadError::Cancelled);
        }
        match rx.recv_timeout(poll_step) {
            Ok(Ok(chunk)) => {
                if chunk.is_empty() {
                    break;
                }
                if cancel.load(Ordering::Relaxed) {
                    return Err(DownloadError::Cancelled);
                }
                downloaded = downloaded.saturating_add(chunk.len() as u64);
                if downloaded > limit {
                    return Err(DownloadError::Failed(format!(
                        "download update exceeded limit of {limit} bytes"
                    )));
                }
                file.write_all(&chunk).map_err(|error| {
                    DownloadError::Failed(format!("write update file: {error}"))
                })?;
                last_progress = Instant::now();
                on_stage(DownloadStage::Downloading { downloaded, total });
            }
            Ok(Err(error)) => {
                return Err(DownloadError::Failed(format!(
                    "download update body: {error}"
                )));
            }
            Err(RecvTimeoutError::Timeout) => {
                if cancel.load(Ordering::Relaxed) {
                    return Err(DownloadError::Cancelled);
                }
                if last_progress.elapsed() >= stall_timeout {
                    return Err(DownloadError::Stalled(stall_timeout));
                }
            }
            Err(RecvTimeoutError::Disconnected) => {
                if cancel.load(Ordering::Relaxed) {
                    return Err(DownloadError::Cancelled);
                }
                return Err(DownloadError::Failed(
                    "update download stream disconnected unexpectedly".into(),
                ));
            }
        }
    }
    if cancel.load(Ordering::Relaxed) {
        return Err(DownloadError::Cancelled);
    }
    file.flush()
        .map_err(|error| DownloadError::Failed(format!("flush update file: {error}")))?;
    Ok(downloaded)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    const WIN_URL: &str = "https://github.com/sakullla/cropmark/releases/download/v9.9.9/Cropmark_9.9.9_x64-setup.exe";

    #[test]
    fn updater_url_allowlist_manifest_and_semver_offer() {
        assert!(is_release_url("https://github.com/sakullla/cropmark/releases/tag/v1.0.0"));
        assert!(!is_release_url("https://evil.example/sakullla/cropmark"));
        assert!(is_allowed_download_url(WIN_URL));
        assert!(!is_allowed_download_url("http://github.com/sakullla/cropmark/releases/download/v1/a.exe"));
        assert!(!is_allowed_download_url("https://github.com/sakullla/cropmark/releases/download/v1/a.exe bad"));

        let manifest = parse_manifest(&format!(
            r#"{{"version":"v1.3.0","notes":"Fixes","platforms":{{"windows-x86_64":{{"signature":"sig","url":"{WIN_URL}"}}}}}}"#
        ))
        .expect("parse manifest");
        let current = semver::Version::new(1, 2, 3);
        let offer = evaluate_manifest(&manifest, &current, InstallForm::WindowsNsis)
            .expect("evaluate")
            .expect("offer available");
        assert_eq!(offer.version, "1.3.0");
        assert_eq!(offer.package.as_ref().map(|p| p.url.as_str()), Some(WIN_URL));

        // Same or older version produces no offer
        assert!(evaluate_manifest(&manifest, &semver::Version::new(1, 3, 0), InstallForm::WindowsNsis)
            .expect("same")
            .is_none());
    }

    #[test]
    fn updater_minisign_verification_and_embedded_public_key() {
        let embedded = minisign_public_key().expect("embedded public key decodes");
        assert_eq!(
            embedded.untrusted_comment(),
            Some("untrusted comment: minisign public key: 7A2727B52EE814A2")
        );

        let key = minisign_verify::PublicKey::from_base64(
            "RWQf6LRCGA9i53mlYecO4IzT51TGPpvWucNSCh1CBM0QTaLn73Y7GFO3",
        )
        .unwrap();
        let raw_sig = "untrusted comment: signature from minisign secret key\n\
RWQf6LRCGA9i59SLOFxz6NxvASXDJeRtuZykwQepbDEGt87ig1BNpWaVWuNrm73YiIiJbq71Wi+dP9eKL8OC351vwIasSSbXxwA=\n\
trusted comment: timestamp:1555779966\tfile:test\n\
QtKMXWyYcwdpZAlPF7tE2ENJkRd1ujvKjlj1m9RtHTBnZPa5WKU5uWRs5GoP5M/VqE81QFuMKI5k/SfNQUaOAA==";
        let b64_sig = base64::engine::general_purpose::STANDARD.encode(raw_sig.as_bytes());

        let dir = tempfile::tempdir().expect("temp dir");
        let file = dir.path().join("payload.bin");
        std::fs::write(&file, b"test").unwrap();
        verify_file_with_key(&file, raw_sig, &key).expect("raw sig");
        verify_file_with_key(&file, &b64_sig, &key).expect("base64 sig");

        std::fs::write(&file, b"Test").unwrap();
        assert!(verify_file_with_key(&file, raw_sig, &key).is_err());
        assert!(verify_file(&file, "malformed").is_err());
    }

    #[test]
    fn updater_streaming_download_limit_cancel_and_stall() {
        let dir = tempfile::tempdir().expect("temp dir");
        let out = dir.path().join("pkg.bin");
        let mut file = File::create(&out).unwrap();
        let cancel = AtomicBool::new(false);
        let mut stages = Vec::new();
        let written = stream_reader_to_file(
            Cursor::new(b"hello cropmark".to_vec()),
            &mut file,
            Some(14),
            64,
            Duration::from_secs(2),
            &cancel,
            &mut |stage| stages.push(stage),
        )
        .expect("stream ok");
        assert_eq!(written, 14);
        assert!(stages.contains(&DownloadStage::Downloading { downloaded: 14, total: Some(14) }));

        // Exceeding byte limit aborts
        let mut file2 = File::create(dir.path().join("big.bin")).unwrap();
        let err = stream_reader_to_file(
            Cursor::new(vec![0u8; 32]),
            &mut file2,
            None,
            16,
            Duration::from_secs(2),
            &cancel,
            &mut |_| {},
        )
        .unwrap_err();
        assert!(matches!(err, DownloadError::Failed(_)));

        // Pre-cancelled aborts immediately
        cancel.store(true, Ordering::Relaxed);
        let mut file3 = File::create(dir.path().join("cancel.bin")).unwrap();
        let err = stream_reader_to_file(
            Cursor::new(vec![1u8; 8]),
            &mut file3,
            None,
            64,
            Duration::from_secs(2),
            &cancel,
            &mut |_| {},
        )
        .unwrap_err();
        assert_eq!(err, DownloadError::Cancelled);
    }

    #[test]
    fn updater_install_form_blockers_and_stale_cleanup() {
        assert!(!update_install_blocked(UpdateBlockers::default()));
        assert!(update_install_blocked(UpdateBlockers { capture_session: true, ..Default::default() }));
        assert!(update_install_blocked(UpdateBlockers { recording_active: true, ..Default::default() }));

        assert_eq!(
            classify_install_form(HostOs::Windows, false, Path::new(r"C:\Cropmark\cropmark.exe"), None),
            InstallForm::WindowsNsis
        );
        assert_eq!(
            classify_install_form(HostOs::Windows, true, Path::new(r"C:\Cropmark\cropmark.exe"), None),
            InstallForm::Unrecognized
        );
        assert_eq!(
            classify_install_form(
                HostOs::MacOs,
                false,
                Path::new("/Applications/Cropmark.app/Contents/MacOS/cropmark"),
                None,
            ),
            InstallForm::MacOsApp
        );
        assert_eq!(
            classify_install_form(
                HostOs::Linux,
                false,
                Path::new("/tmp/.mount/usr/bin/cropmark"),
                Some(OsStr::new("/home/u/Cropmark.AppImage")),
            ),
            InstallForm::LinuxAppImage
        );

        let dir = tempfile::tempdir().expect("temp dir");
        let stale = dir.path().join(format!("{DOWNLOAD_DIR_PREFIX}old"));
        let keep = dir.path().join("unrelated-dir");
        std::fs::create_dir_all(&stale).unwrap();
        std::fs::create_dir_all(&keep).unwrap();
        let future = SystemTime::now() + STALE_DOWNLOAD_AGE + Duration::from_secs(60);
        let removed = sweep_stale_downloads_in(dir.path(), STALE_DOWNLOAD_AGE, future);
        assert_eq!(removed, 1);
        assert!(!stale.exists());
        assert!(keep.exists());
    }
}
