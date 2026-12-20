//! updater 签名与 `latest.json`（ADR-8 / ADR-10）。
//!
//! - 签名使用 minisign CLI（CI 安装并记录版本），签名后立即用应用内的
//!   `minisign-verify` 与生产公钥验签，格式不兼容会在发布前失败；
//! - 清单字段与旧发布工作流一致（`version`/`notes`/`pub_date`/`platforms`），
//!   端点、URL 与密钥体系不变；
//! - 四个安装包缺一不可，签名只针对 updater 使用的三个包。

use std::collections::BTreeMap;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;

use crate::xtask::util;
use crate::xtask::Repo;

/// 发布必须存在的四个安装包（`{arch}` 由平台决定）。
const PACKAGES: [&str; 4] = [
    "x64-setup.exe",
    "aarch64.dmg",
    "amd64.deb",
    "amd64.AppImage",
];

/// 需要签名的 updater 包与它们在 `latest.json` 中的键。
const SIGNED: [(&str, &[&str]); 3] = [
    ("x64-setup.exe", &["windows-x86_64", "windows-x86_64-nsis"]),
    ("amd64.AppImage", &["linux-x86_64", "linux-x86_64-appimage"]),
    (
        "aarch64.app.tar.gz",
        &["darwin-aarch64", "darwin-aarch64-app"],
    ),
];

pub const DEFAULT_BASE_URL: &str = "https://github.com/sakullla/cropmark/releases/download";

/// 更新包只允许来自本仓库的发布资产（与 updater 的 URL 校验一致）。
pub(crate) const DOWNLOAD_URL_PREFIX: &str =
    "https://github.com/sakullla/cropmark/releases/download/";

/// 生产 minisign 公钥（base64 编码的 `minisign.pub` 文本），与
/// `src/updater/mod.rs` 的 `PUBLIC_KEY_B64` 相同；`xtask check` 会比对两处，
/// 避免打包签名与更新器验签漂移。
pub(crate) const PUBLIC_KEY_B64: &str = "dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWduIHB1YmxpYyBrZXk6IDdBMjcyN0I1MkVFODE0QTIKUldTaUZPZ3V0U2NuZW5iWTAwK2xkYUkrNmd2SUE5TTlqSnlpSTZWcWVwRGtWUDZ2M3kzbnlNVTUK";

/// 用生产公钥验签磁盘文件。
pub(crate) fn verify_file(path: &Path, signature: &str) -> Result<(), String> {
    verify_file_with_key(path, signature, &public_key()?)
}

/// 预哈希签名流式验证，旧格式回退到整文件读取；测试与生产共用。
pub(crate) fn verify_file_with_key(
    path: &Path,
    signature: &str,
    key: &minisign_verify::PublicKey,
) -> Result<(), String> {
    let signature = minisign_verify::Signature::decode(signature)
        .map_err(|error| format!("updater 签名无法解析: {error}"))?;
    let mut file = std::fs::File::open(path)
        .map_err(|error| format!("打开待验签文件 {} 失败: {error}", path.display()))?;
    match key.verify_stream(&signature) {
        Ok(mut verifier) => {
            let mut buffer = [0u8; 64 * 1024];
            loop {
                let read = file
                    .read(&mut buffer)
                    .map_err(|error| format!("读取 {} 失败: {error}", path.display()))?;
                if read == 0 {
                    break;
                }
                verifier.update(&buffer[..read]);
            }
            verifier
                .finalize()
                .map_err(|error| format!("签名验证失败: {error}"))
        }
        Err(minisign_verify::Error::UnsupportedLegacyMode) => {
            let bytes = std::fs::read(path)
                .map_err(|error| format!("读取 {} 失败: {error}", path.display()))?;
            key.verify(&bytes, &signature, true)
                .map_err(|error| format!("签名验证失败: {error}"))
        }
        Err(error) => Err(format!("updater 签名不可用: {error}")),
    }
}

pub(crate) fn public_key() -> Result<minisign_verify::PublicKey, String> {
    use base64::Engine as _;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(PUBLIC_KEY_B64.trim())
        .map_err(|error| format!("更新公钥 base64 解码失败: {error}"))?;
    let text = String::from_utf8(bytes).map_err(|error| format!("更新公钥不是 UTF-8: {error}"))?;
    minisign_verify::PublicKey::decode(&text).map_err(|error| format!("更新公钥无法解析: {error}"))
}

pub(crate) fn is_allowed_download_url(url: &str) -> bool {
    url.starts_with(DOWNLOAD_URL_PREFIX) && !url.chars().any(char::is_whitespace)
}

#[derive(Debug, Clone)]
pub struct SignOptions {
    pub artifacts: PathBuf,
    pub tag: String,
    pub base_url: Option<String>,
    pub notes_file: Option<PathBuf>,
    pub secret_key: Option<PathBuf>,
    pub minisign: Option<PathBuf>,
    /// 仅供本地验证：用指定公钥替代内嵌生产公钥做签名自检。
    pub public_key: Option<PathBuf>,
}

#[derive(Debug, Serialize)]
struct Entry {
    signature: String,
    url: String,
}

#[derive(Debug, Serialize)]
struct Manifest {
    version: String,
    notes: String,
    pub_date: String,
    platforms: BTreeMap<&'static str, Entry>,
}

pub fn run(repo: &Repo, options: &SignOptions) -> Result<String, String> {
    let release = repo.version()?;
    let version = release.version.to_string();
    let expected_tag = format!("v{version}");
    if options.tag != expected_tag {
        return Err(format!(
            "发布标签必须是 {expected_tag}（以 src-tauri/Cargo.toml 为版本源），实际 {}",
            options.tag
        ));
    }
    let dir = &options.artifacts;
    if !dir.is_dir() {
        return Err(format!("--artifacts 不是目录：{}", dir.display()));
    }

    // 缺一不发布：四个安装包都在才生成签名与清单。
    for suffix in PACKAGES {
        let path = dir.join(format!("Cropmark_{version}_{suffix}"));
        if !util::is_nonempty_file(&path) {
            return Err(format!("缺少安装包：{}", path.display()));
        }
    }

    let key = SecretKey::resolve(options.secret_key.as_deref())?;
    let minisign = find_minisign(options.minisign.as_deref())?;
    let verify_key = match &options.public_key {
        Some(path) => Some(
            minisign_verify::PublicKey::decode(&util::read_to_string(path)?)
                .map_err(|error| format!("--public-key 无法解析: {error}"))?,
        ),
        None => None,
    };
    let notes = match &options.notes_file {
        Some(path) => util::read_to_string(path)?,
        None => String::new(),
    };
    let notes = notes.trim().to_string();
    let base_url = options
        .base_url
        .clone()
        .unwrap_or_else(|| format!("{DEFAULT_BASE_URL}/{}", options.tag));
    let base_url = base_url.trim_end_matches('/').to_string();
    let pub_date = rfc3339_utc(now_epoch()?);
    let stamp = now_epoch()?;

    let mut platforms = BTreeMap::new();
    let mut lines = Vec::new();
    for (suffix, keys) in SIGNED {
        let path = dir.join(format!("Cropmark_{version}_{suffix}"));
        let signature_path = path.with_file_name(format!(
            "{}.sig",
            path.file_name()
                .and_then(|name| name.to_str())
                .ok_or_else(|| format!("非法文件名：{}", path.display()))?
        ));
        sign(&minisign, &key, &path, &signature_path, stamp)?;
        let signature = util::read_to_string(&signature_path)?;
        let verify = |path: &Path, signature: &str| match &verify_key {
            Some(key) => verify_file_with_key(path, signature, key),
            None => verify_file(path, signature),
        };
        verify(&path, &signature).map_err(|error| {
            format!(
                "签名自检失败（updater 无法用生产公钥验证 {}）：{error}",
                path.display()
            )
        })?;
        // Keep both the sidecar and the manifest readable by pre-migration clients.
        let encoded = encode_signature(&signature);
        util::write(&signature_path, encoded.as_bytes())?;
        let url = format!("{base_url}/{}", file_name(&path)?);
        if !is_allowed_download_url(&url) {
            return Err(format!(
                "更新包地址不在允许的发布端点下：{url}；用 --base-url 指定 https://github.com/sakullla/cropmark/releases/download"
            ));
        }
        for key in keys {
            platforms.insert(
                *key,
                Entry {
                    signature: encoded.clone(),
                    url: url.clone(),
                },
            );
        }
        lines.push(format!(
            "{} -> {}",
            file_name(&path)?,
            file_name(&signature_path)?
        ));
    }

    let manifest = Manifest {
        version: version.clone(),
        notes,
        pub_date,
        platforms,
    };
    let json = serde_json::to_string_pretty(&manifest)
        .map_err(|error| format!("序列化 latest.json 失败: {error}"))?;
    let manifest_path = dir.join("latest.json");
    util::write(&manifest_path, format!("{json}\n").as_bytes())?;
    lines.push(format!("latest.json -> {}", manifest_path.display()));
    Ok(format!(
        "已签名 Cropmark {version}（{} 个安装包，{} 个平台条目）：\n{}",
        SIGNED.len(),
        manifest.platforms.len(),
        lines.join("\n")
    ))
}

fn encode_signature(signature: &str) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(signature.as_bytes())
}

fn file_name(path: &Path) -> Result<String, String> {
    path.file_name()
        .and_then(|name| name.to_str())
        .map(str::to_string)
        .ok_or_else(|| format!("非法文件名：{}", path.display()))
}

/// minisign 私钥：优先 `--secret-key`，否则读 `TAURI_SIGNING_PRIVATE_KEY`
/// （base64 编码的密钥文件，或直接是 minisign 文本）。
struct SecretKey {
    path: PathBuf,
    _temp: Option<tempfile::NamedTempFile>,
}

impl SecretKey {
    fn resolve(explicit: Option<&Path>) -> Result<Self, String> {
        if let Some(path) = explicit {
            if !util::is_nonempty_file(path) {
                return Err(format!("密钥文件不存在：{}", path.display()));
            }
            return Ok(Self {
                path: path.to_path_buf(),
                _temp: None,
            });
        }
        let raw = std::env::var("TAURI_SIGNING_PRIVATE_KEY").map_err(|_| {
            "缺少签名密钥：用 --secret-key <file> 或设置 TAURI_SIGNING_PRIVATE_KEY".to_string()
        })?;
        let raw = raw.trim();
        if raw.is_empty() {
            return Err("TAURI_SIGNING_PRIVATE_KEY 为空".to_string());
        }
        let text = if raw.contains("untrusted comment:") {
            raw.to_string()
        } else {
            use base64::Engine as _;
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(raw)
                .map_err(|error| format!("TAURI_SIGNING_PRIVATE_KEY 不是 base64: {error}"))?;
            String::from_utf8(bytes).map_err(|error| {
                format!("TAURI_SIGNING_PRIVATE_KEY 解码后不是 UTF-8 密钥文件: {error}")
            })?
        };
        if !text.contains("untrusted comment:") {
            return Err(
                "密钥内容不是 minisign secret key（缺少 untrusted comment 行）".to_string(),
            );
        }
        let mut temp = tempfile::Builder::new()
            .prefix("cropmark-minisign-")
            .suffix(".key")
            .tempfile()
            .map_err(|error| format!("创建临时密钥文件失败: {error}"))?;
        {
            use std::io::Write as _;
            temp.write_all(text.as_bytes())
                .map_err(|error| format!("写入临时密钥失败: {error}"))?;
            temp.flush()
                .map_err(|error| format!("写入临时密钥失败: {error}"))?;
        }
        restrict_permissions(temp.path())?;
        Ok(Self {
            path: temp.path().to_path_buf(),
            _temp: Some(temp),
        })
    }
}

#[cfg(unix)]
fn restrict_permissions(path: &Path) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
        .map_err(|error| format!("设置密钥权限失败: {error}"))
}

#[cfg(not(unix))]
fn restrict_permissions(_path: &Path) -> Result<(), String> {
    Ok(())
}

fn find_minisign(explicit: Option<&Path>) -> Result<PathBuf, String> {
    if let Some(path) = explicit {
        return Ok(path.to_path_buf());
    }
    util::find_program("MINISIGN", "minisign", &["/usr/bin/minisign", "/usr/local/bin/minisign"])
        .ok_or_else(|| {
            "找不到 minisign：安装 minisign（Linux: apt-get install minisign；macOS: brew install minisign）或用 --minisign 指定路径".to_string()
        })
}

fn sign(
    tool: &Path,
    key: &SecretKey,
    artifact: &Path,
    signature: &Path,
    timestamp: u64,
) -> Result<(), String> {
    // 重跑发布时会下载到旧的 .sig；先删除，避免 minisign 版本间的覆盖行为差异。
    util::remove_file(signature)?;
    let mut command = std::process::Command::new(tool);
    command
        .arg("-S")
        .arg("-s")
        .arg(&key.path)
        .arg("-x")
        .arg(signature)
        .arg("-t")
        .arg(format!("timestamp:{timestamp}"))
        .arg("-m")
        .arg(artifact);
    // Legacy CI keys may have an empty passphrase. minisign reads one line
    // for these and consumes no input for a passwordless key.
    use std::io::Write as _;
    use std::process::Stdio;
    let mut child = command
        .stdin(Stdio::piped())
        .spawn()
        .map_err(|error| format!("启动 minisign 失败: {error}"))?;
    if let Some(mut input) = child.stdin.take() {
        let _ = input.write_all(b"\n");
    }
    let status = child
        .wait()
        .map_err(|error| format!("等待 minisign 失败: {error}"))?;
    if !status.success() {
        return Err(format!(
            "minisign 签名 {} 失败（{status}）",
            artifact.display()
        ));
    }
    Ok(())
}

fn now_epoch() -> Result<u64, String> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .map_err(|error| format!("系统时间早于 Unix epoch: {error}"))
}

/// Unix 秒 → RFC3339 UTC（`latest.json` 的 `pub_date`）。
pub fn rfc3339_utc(seconds: u64) -> String {
    let days = (seconds / 86_400) as i64;
    let rest = seconds % 86_400;
    let (year, month, day) = civil_from_days(days);
    let (hour, minute, second) = (rest / 3_600, (rest % 3_600) / 60, rest % 60);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

/// Howard Hinnant 的 `civil_from_days`；处理 1970 之后的日期即可。
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let mut year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    if month <= 2 {
        year += 1;
    }
    (year, month as u32, day as u32)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Deserialize;

    #[test]
    fn timestamps_are_rfc3339_utc() {
        assert_eq!(rfc3339_utc(0), "1970-01-01T00:00:00Z");
        assert_eq!(rfc3339_utc(1_700_000_000), "2023-11-14T22:13:20Z");
        assert_eq!(rfc3339_utc(1_735_689_600), "2025-01-01T00:00:00Z");
    }

    #[test]
    fn manifest_matches_updater_expectations() {
        let mut platforms = BTreeMap::new();
        platforms.insert(
            "windows-x86_64",
            Entry {
                signature: "sig".to_string(),
                url: "https://github.com/sakullla/cropmark/releases/download/v0.3.48/Cropmark_0.3.48_x64-setup.exe".to_string(),
            },
        );
        let manifest = Manifest {
            version: "0.3.48".to_string(),
            notes: "notes".to_string(),
            pub_date: rfc3339_utc(1_700_000_000),
            platforms,
        };
        let json = serde_json::to_string(&manifest).expect("json");
        // 字段名与序列化结构必须与更新器 `Manifest` 的反序列化结构一致。
        #[derive(Deserialize)]
        struct ParsedManifest {
            version: String,
            notes: Option<String>,
            pub_date: Option<String>,
            platforms: BTreeMap<String, ParsedEntry>,
        }
        #[derive(Deserialize)]
        struct ParsedEntry {
            signature: String,
            url: String,
        }
        let parsed: ParsedManifest = serde_json::from_str(&json).expect("manifest");
        assert_eq!(parsed.version, "0.3.48");
        assert_eq!(parsed.notes.as_deref(), Some("notes"));
        assert_eq!(parsed.pub_date.as_deref(), Some("2023-11-14T22:13:20Z"));
        assert_eq!(parsed.platforms["windows-x86_64"].signature, "sig");
        assert!(parsed.platforms["windows-x86_64"].url.ends_with(".exe"));
    }

    #[test]
    fn verifies_minisign_cli_signature_fixture() {
        // 固定夹具：minisign CLI（Ed25519、预哈希）对固定文本的签名。
        // 验证签名工具与更新器使用的 minisign-verify 格式兼容。
        let dir = tempfile::tempdir().expect("temp dir");
        let payload = dir.path().join("payload.txt");
        std::fs::write(&payload, include_bytes!("fixtures/payload.txt")).expect("payload");
        let key = minisign_verify::PublicKey::decode(include_str!("fixtures/minisign-test.pub"))
            .expect("fixture public key");
        let signature = include_str!("fixtures/payload.txt.sig");
        use base64::Engine as _;
        let wire = encode_signature(signature);
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(wire)
            .unwrap();
        assert_eq!(bytes, signature.as_bytes());
        verify_file_with_key(&payload, signature, &key).expect("fixture signature verifies");

        std::fs::write(&payload, b"tampered payload\n").expect("tamper");
        assert!(
            verify_file_with_key(&payload, signature, &key).is_err(),
            "tampered payload must fail"
        );
    }

    #[test]
    fn base_url_join_produces_allowed_url() {
        let base = format!("{DEFAULT_BASE_URL}/v0.3.48");
        let url = format!("{base}/Cropmark_0.3.48_amd64.AppImage");
        assert!(is_allowed_download_url(&url));
        let local = "file:///tmp/Cropmark_0.3.48_amd64.AppImage".to_string();
        assert!(!is_allowed_download_url(&local));
    }

    #[test]
    fn secret_key_rejects_missing_input() {
        // 不影响并行测试：显式传入不存在的文件即可覆盖错误分支。
        let error = SecretKey::resolve(Some(Path::new("/definitely/missing.key")))
            .err()
            .expect("missing key");
        assert!(error.contains("密钥文件不存在"), "{error}");
    }

    #[test]
    fn secret_key_accepts_plain_text_file() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("minisign.key");
        std::fs::write(
            &path,
            "untrusted comment: minisign encrypted secret key\nRWQ=\n",
        )
        .expect("write key");
        let key = SecretKey::resolve(Some(&path)).expect("key");
        assert_eq!(key.path, path);
    }
}
