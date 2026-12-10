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
use std::io::Read;
use std::path::Path;
use std::time::Duration;

use base64::Engine as _;
use serde::Deserialize;
use ureq::tls::{RootCerts, TlsConfig, TlsProvider};

mod install;

pub use install::{install_package, DownloadedPackage};

/// 现有发布工作流生成的更新清单地址；与 `tauri.conf.json` 中的端点一致。
pub const MANIFEST_URL: &str =
    "https://github.com/sakullla/cropmark/releases/latest/download/latest.json";
/// 无法在应用内安装时打开的发布页。
pub const RELEASES_PAGE: &str = "https://github.com/sakullla/cropmark/releases/latest";
/// 发布页必须仍指向本仓库，防止被篡改的清单把浏览器带去任意地址。
pub const RELEASE_URL_PREFIX: &str = "https://github.com/sakullla/cropmark/";
/// 更新包只从本仓库的 release 资产下载。
pub const DOWNLOAD_URL_PREFIX: &str = "https://github.com/sakullla/cropmark/releases/download/";
/// 现有 `tauri.conf.json` 里的 minisign 公钥（base64 编码的 minisign.pub）。
pub const PUBLIC_KEY_B64: &str = "dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWduIHB1YmxpYyBrZXk6IDdBMjcyN0I1MkVFODE0QTIKUldTaUZPZ3V0U2NuZW5iWTAwK2xkYUkrNmd2SUE5TTlqSnlpSTZWcWVwRGtWUDZ2M3kzbnlNVTUK";

const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
const MANIFEST_LIMIT_BYTES: u64 = 512 * 1024;
/// 更新包上限。安装包远小于此值；异常超大响应在中途失败，避免写满磁盘。
const PACKAGE_LIMIT_BYTES: u64 = 512 * 1024 * 1024;

/// `latest.json` 平台条目。签名是 minisign `.sig` 文件的完整文本。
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
pub(crate) enum HostOs {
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
    /// 平台更新包；不支持应用内安装时为空。
    pub package: Option<PlatformEntry>,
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

pub(crate) fn current_host_os() -> HostOs {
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

/// 当前安装形态可用的清单 key，按优先级从具体到通用。
fn platform_keys(form: InstallForm) -> &'static [&'static str] {
    match form {
        InstallForm::WindowsNsis => &["windows-x86_64-nsis", "windows-x86_64"],
        InstallForm::MacOsApp => &[
            "darwin-aarch64-app",
            "darwin-aarch64",
            "darwin-x86_64-app",
            "darwin-x86_64",
        ],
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
    let keys = platform_keys(form);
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
            InstallForm::MacOsApp => "darwin-aarch64",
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
    Ok(Some(UpdateOffer {
        version: latest.to_string(),
        release_url,
        package,
    }))
}

pub fn parse_manifest(text: &str) -> Result<Manifest, String> {
    serde_json::from_str(text).map_err(|error| format!("update manifest JSON: {error}"))
}

/// ureq 的 TLS provider 默认是 Rustls，与启用的 cargo feature 无关，未选用时
/// 首个 https 请求会直接 panic，必须显式选 NativeTls；根证书走系统信任库。
fn http_agent() -> ureq::Agent {
    let tls = TlsConfig::builder()
        .provider(TlsProvider::NativeTls)
        .root_certs(RootCerts::PlatformVerifier)
        .build();
    ureq::Agent::config_builder()
        .timeout_global(Some(REQUEST_TIMEOUT))
        .tls_config(tls)
        .build()
        .new_agent()
}

fn user_agent() -> String {
    format!("Cropmark/{}", current_version())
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

/// 生产公钥：`tauri.conf.json` 中的 base64 值解码成 minisign.pub 文本。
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
    let key = minisign_public_key()?;
    let signature = minisign_verify::Signature::decode(signature)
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
            verify_bytes(&key, &bytes, &signature)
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
    validate_platform_entry(entry)?;
    let temp = tempfile::Builder::new()
        .prefix("cropmark-update-")
        .tempdir()
        .map_err(|error| format!("create update temp dir: {error}"))?;
    let path = temp.path().join("package");
    let mut file = File::create(&path).map_err(|error| format!("create update file: {error}"))?;
    let mut response = http_agent()
        .get(&entry.url)
        .header("User-Agent", &user_agent())
        .call()
        .map_err(|error| format!("download update: {error}"))?;
    let copied = {
        let mut reader = response
            .body_mut()
            .with_config()
            .limit(PACKAGE_LIMIT_BYTES)
            .reader();
        std::io::copy(&mut reader, &mut file)
    };
    if let Err(error) = copied {
        return Err(format!("download update body: {error}"));
    }
    drop(file);
    verify_file(&path, &entry.signature)?;
    Ok(DownloadedPackage::new(temp, path))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;

    const PAGE: &str = "https://github.com/sakullla/cropmark/releases/tag/v9.9.9";
    const WINDOWS_URL: &str = "https://github.com/sakullla/cropmark/releases/download/v9.9.9/Cropmark_9.9.9_x64-setup.exe";
    const LINUX_URL: &str = "https://github.com/sakullla/cropmark/releases/download/v9.9.9/Cropmark_9.9.9_amd64.AppImage";
    const MAC_URL: &str = "https://github.com/sakullla/cropmark/releases/download/v9.9.9/Cropmark_9.9.9_aarch64.app.tar.gz";

    fn manifest(version: &str) -> Manifest {
        parse_manifest(&format!(
            r#"{{
                "version": "{version}",
                "notes": "notes",
                "pub_date": "2026-12-09T00:00:00Z",
                "platforms": {{
                    "windows-x86_64": {{"signature": "sig-win", "url": "{WINDOWS_URL}"}},
                    "windows-x86_64-nsis": {{"signature": "sig-win", "url": "{WINDOWS_URL}"}},
                    "linux-x86_64": {{"signature": "sig-linux", "url": "{LINUX_URL}"}},
                    "linux-x86_64-appimage": {{"signature": "sig-linux", "url": "{LINUX_URL}"}},
                    "darwin-aarch64": {{"signature": "sig-mac", "url": "{MAC_URL}"}},
                    "darwin-aarch64-app": {{"signature": "sig-mac", "url": "{MAC_URL}"}}
                }}
            }}"#
        ))
        .unwrap()
    }

    #[test]
    fn manifest_parses_platform_entries() {
        let parsed = manifest("0.3.49");
        assert_eq!(parsed.version, "0.3.49");
        assert_eq!(parsed.notes.as_deref(), Some("notes"));
        assert_eq!(parsed.platforms.len(), 6);
        assert_eq!(
            parsed.platforms.get("linux-x86_64").unwrap().signature,
            "sig-linux"
        );
    }

    #[test]
    fn malformed_manifest_is_rejected() {
        assert!(parse_manifest("{").is_err());
        assert!(parse_manifest(r#"{"version":"1.2.3","platforms":{}}"#).is_ok());
        assert!(parse_manifest(r#"{"platforms":{}}"#).is_err());
    }

    #[test]
    fn platform_selection_uses_specific_key_then_fallback() {
        let mut parsed = manifest("0.3.49");
        parsed.platforms.remove("windows-x86_64-nsis");
        assert_eq!(
            platform_entry(InstallForm::WindowsNsis, &parsed)
                .unwrap()
                .unwrap()
                .signature,
            "sig-win"
        );
        parsed.platforms.remove("windows-x86_64");
        assert!(platform_entry(InstallForm::WindowsNsis, &parsed).is_err());
        assert_eq!(
            platform_entry(InstallForm::MacOsApp, &parsed)
                .unwrap()
                .unwrap()
                .url,
            MAC_URL
        );
        assert_eq!(
            platform_entry(InstallForm::LinuxAppImage, &parsed)
                .unwrap()
                .unwrap()
                .url,
            LINUX_URL
        );
        assert!(platform_entry(InstallForm::Unrecognized, &parsed)
            .unwrap()
            .is_none());
    }

    #[test]
    fn download_urls_must_stay_inside_the_release_assets() {
        assert!(is_allowed_download_url(WINDOWS_URL));
        assert!(is_allowed_download_url(LINUX_URL));
        assert!(is_allowed_download_url(MAC_URL));
        assert!(!is_allowed_download_url(PAGE));
        assert!(!is_allowed_download_url(
            "http://github.com/sakullla/cropmark/releases/download/v1/a.exe"
        ));
        assert!(!is_allowed_download_url(
            "https://evil.example/releases/download/v1/a.exe"
        ));
        assert!(!is_allowed_download_url(
            "https://github.com/sakullla/cropmark/releases/download/v1/a b.exe"
        ));
        assert!(!is_allowed_download_url(""));
    }

    #[test]
    fn release_pages_must_stay_inside_the_repository() {
        assert!(is_release_url(PAGE));
        assert!(is_release_url(RELEASES_PAGE));
        assert!(!is_release_url("https://evil.example/download"));
        assert!(!is_release_url(
            "http://github.com/sakullla/cropmark/releases"
        ));
        assert!(!is_release_url(""));
    }

    #[test]
    fn release_tags_parse_with_optional_v_prefix() {
        assert_eq!(
            parse_release_tag("v0.3.36"),
            Some(semver::Version::new(0, 3, 36))
        );
        assert_eq!(
            parse_release_tag("0.4.0"),
            Some(semver::Version::new(0, 4, 0))
        );
        assert_eq!(
            parse_release_tag("V1.0.0-rc.1"),
            semver::Version::parse("1.0.0-rc.1").ok()
        );
        assert_eq!(
            parse_release_tag(" v0.3.36 "),
            Some(semver::Version::new(0, 3, 36))
        );
        assert_eq!(parse_release_tag("release-1"), None);
        assert_eq!(parse_release_tag(""), None);
        assert_eq!(parse_release_tag("vv1.0.0"), None);
    }

    #[test]
    fn newer_release_is_offered_and_equal_or_older_is_not() {
        let current = semver::Version::new(1, 2, 3);
        let offered = evaluate_manifest(&manifest("1.2.4"), &current, InstallForm::WindowsNsis)
            .unwrap()
            .expect("newer release");
        assert_eq!(offered.version, "1.2.4");
        assert_eq!(
            offered.release_url,
            "https://github.com/sakullla/cropmark/releases/tag/v1.2.4"
        );
        assert!(offered.package.is_some());

        assert!(
            evaluate_manifest(&manifest("1.2.3"), &current, InstallForm::WindowsNsis)
                .unwrap()
                .is_none()
        );
        assert!(
            evaluate_manifest(&manifest("1.2.2"), &current, InstallForm::WindowsNsis)
                .unwrap()
                .is_none()
        );
        assert!(
            evaluate_manifest(&manifest("1.2.4-rc.1"), &current, InstallForm::WindowsNsis)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn unsupported_install_form_returns_release_page_without_package() {
        let current = semver::Version::new(1, 2, 3);
        let offer = evaluate_manifest(&manifest("1.2.4"), &current, InstallForm::Unrecognized)
            .unwrap()
            .expect("newer release");
        assert!(offer.package.is_none());
        assert_eq!(
            offer.release_url,
            "https://github.com/sakullla/cropmark/releases/tag/v1.2.4"
        );
    }

    #[test]
    fn manifest_rejects_a_tampered_download_url() {
        let mut parsed = manifest("0.3.49");
        parsed.platforms.remove("windows-x86_64-nsis");
        parsed.platforms.get_mut("windows-x86_64").unwrap().url =
            "https://evil.example/Cropmark.exe".into();
        assert!(platform_entry(InstallForm::WindowsNsis, &parsed).is_err());
    }

    #[test]
    fn install_form_follows_the_running_package() {
        let bundled = Path::new("/Applications/Cropmark.app/Contents/MacOS/cropmark");
        let loose = Path::new("/tmp/cropmark");
        let bundle_itself = Path::new("/Applications/Cropmark.app");
        let appimage = Some(OsStr::new("/home/me/Cropmark.AppImage"));

        assert_eq!(
            classify_install_form(HostOs::Windows, false, loose, None),
            InstallForm::WindowsNsis
        );
        assert_eq!(
            classify_install_form(HostOs::Windows, true, loose, None),
            InstallForm::Unrecognized
        );
        assert_eq!(
            classify_install_form(HostOs::MacOs, false, bundled, None),
            InstallForm::MacOsApp
        );
        assert_eq!(
            classify_install_form(HostOs::MacOs, true, bundled, None),
            InstallForm::MacOsApp
        );
        assert_eq!(
            classify_install_form(HostOs::MacOs, false, loose, None),
            InstallForm::Unrecognized
        );
        assert_eq!(
            classify_install_form(HostOs::MacOs, false, bundle_itself, None),
            InstallForm::Unrecognized
        );
        assert_eq!(
            app_bundle_root(bundled)
                .and_then(|path| path.file_name())
                .map(|name| name.to_string_lossy().into_owned())
                .as_deref(),
            Some("Cropmark.app")
        );
        assert_eq!(
            classify_install_form(HostOs::Linux, false, loose, appimage),
            InstallForm::LinuxAppImage
        );
        assert_eq!(
            classify_install_form(HostOs::Linux, true, loose, appimage),
            InstallForm::LinuxAppImage
        );
        assert_eq!(
            classify_install_form(HostOs::Linux, false, loose, None),
            InstallForm::Unrecognized
        );
        assert_eq!(
            classify_install_form(HostOs::Linux, false, loose, Some(OsStr::new(""))),
            InstallForm::Unrecognized
        );
        assert_eq!(
            classify_install_form(HostOs::Other, false, bundled, appimage),
            InstallForm::Unrecognized
        );
    }

    #[test]
    fn install_is_refused_when_any_capture_is_busy() {
        let clear = UpdateBlockers::default();
        assert!(!update_install_blocked(clear));
        assert!(update_install_blocked(UpdateBlockers {
            capture_session: true,
            ..clear
        }));
        assert!(update_install_blocked(UpdateBlockers {
            recording_active: true,
            ..clear
        }));
        assert!(update_install_blocked(UpdateBlockers {
            scroll_started: true,
            ..clear
        }));
    }

    #[test]
    fn production_public_key_decodes() {
        let key = minisign_public_key().expect("existing minisign public key must decode");
        assert_eq!(
            key.untrusted_comment(),
            Some("untrusted comment: minisign public key: 7A2727B52EE814A2")
        );
    }

    #[test]
    fn signature_rejects_tampered_bytes() {
        let key = minisign_verify::PublicKey::from_base64(
            "RWQf6LRCGA9i53mlYecO4IzT51TGPpvWucNSCh1CBM0QTaLn73Y7GFO3",
        )
        .unwrap();
        let signature = minisign_verify::Signature::decode(
            "untrusted comment: signature from minisign secret key
RWQf6LRCGA9i59SLOFxz6NxvASXDJeRtuZykwQepbDEGt87ig1BNpWaVWuNrm73YiIiJbq71Wi+dP9eKL8OC351vwIasSSbXxwA=
trusted comment: timestamp:1555779966\tfile:test
QtKMXWyYcwdpZAlPF7tE2ENJkRd1ujvKjlj1m9RtHTBnZPa5WKU5uWRs5GoP5M/VqE81QFuMKI5k/SfNQUaOAA==",
        )
        .unwrap();

        verify_bytes(&key, b"test", &signature).expect("fixture signature verifies");
        let error = verify_bytes(&key, b"Test", &signature).expect_err("tampered bytes rejected");
        assert!(error.contains("verification failed"), "{error}");
    }

    #[test]
    fn malformed_signature_is_rejected() {
        assert!(minisign_verify::Signature::decode("not a minisign signature").is_err());
        assert!(verify_file(Path::new("/does/not/exist"), "").is_err());
    }

    /// 回归：本地端口接受后立即断开，https 请求应走到 TLS 握手并返回错误；
    /// TLS provider 未配置时这里会 panic。
    #[test]
    fn https_requests_use_an_enabled_tls_provider() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || drop(listener.accept()));
        let result = http_agent()
            .get(format!("https://127.0.0.1:{port}/"))
            .call();
        server.join().unwrap();
        assert!(result.is_err());
    }
}
