//! 使用系统默认程序打开 URL/目录/文件定位与系统权限设置（R6 / R9）。
//!
//! URL 只接受 http(s)，路径交给 `open` crate 或原生系统命令，
//! 由各平台调用 `open` / `explorer.exe` / `ShellExecuteW` / `xdg-open`。
//! 不经过 shell 拼接，也不依赖 WebView 运行时。

use std::path::Path;

/// 打开一个 http(s) 地址；其它 scheme 拒绝，避免把任意字符串交给系统。
pub fn open_url(url: &str) -> Result<(), String> {
    let url = validate_url(url)?;
    open::that_detached(url).map_err(|error| error.to_string())
}

/// 打开目录或文件。目录不存在时由调用方创建；这里不做隐式创建。
pub fn open_path(path: &Path) -> Result<(), String> {
    open::that_detached(path).map_err(|error| error.to_string())
}

/// 在系统文件管理器中定位并选中指定文件（若为目录则直接打开目录）。
/// 文件不存在时返回本地化提示错误，避免触发无效的系统默认窗口。
pub fn reveal_file(path: &Path) -> Result<(), String> {
    if !path.exists() {
        return Err(crate::i18n::t("toast.reveal_missing"));
    }
    if path.is_dir() {
        return open_path(path);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let resolved = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
        let raw = windows_reveal_arg(&resolved)?;
        std::process::Command::new("explorer.exe")
            .raw_arg(raw)
            .spawn()
            .map(|_| ())
            .map_err(|error| error.to_string())
    }
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open")
            .arg("-R")
            .arg(path)
            .spawn()
            .map(|_| ())
            .map_err(|error| error.to_string())
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let dir = path.parent().unwrap_or(path);
        open_path(dir)
    }
}

/// 当前平台是否支持一键直达系统隐私/截屏权限设置页。
pub fn system_permissions_supported() -> bool {
    cfg!(any(target_os = "macos", windows))
}

/// 打开系统隐私/屏幕录制权限设置页；不支持的平台返回可读的降级说明。
pub fn open_system_permissions() -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open")
            .arg("x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture")
            .spawn()
            .map(|_| ())
            .map_err(|error| error.to_string())
    }
    #[cfg(windows)]
    {
        open::that_detached("ms-settings:privacy").map_err(|error| error.to_string())
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        Err(crate::i18n::t("error.permission.open_unsupported"))
    }
}

#[cfg(any(windows, test))]
fn windows_reveal_arg(path: &Path) -> Result<String, String> {
    let raw = path.to_string_lossy();
    let stripped = if let Some(unc) = raw.strip_prefix(r"\\?\UNC\") {
        std::borrow::Cow::Owned(format!(r"\\{unc}"))
    } else {
        std::borrow::Cow::Borrowed(raw.strip_prefix(r"\\?\").unwrap_or(&raw))
    };
    if stripped.is_empty() || stripped.contains('"') || stripped.contains('\0') {
        return Err("invalid file path".to_string());
    }
    Ok(format!("/select,\"{stripped}\""))
}

/// URL 校验单独暴露，便于测试与设置页复用。
pub fn validate_url(url: &str) -> Result<&str, String> {
    let trimmed = url.trim();
    if trimmed.starts_with("https://") || trimmed.starts_with("http://") {
        Ok(trimmed)
    } else {
        Err("unsupported url".to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_only_http_and_https_urls() {
        assert_eq!(
            validate_url("https://github.com/sakullla/cropmark").unwrap(),
            "https://github.com/sakullla/cropmark"
        );
        assert_eq!(
            validate_url(" http://example.com ").unwrap(),
            "http://example.com"
        );
        for rejected in [
            "",
            "file:///etc/passwd",
            "javascript:alert(1)",
            "mailto:user@example.com",
            "C:\\Windows\\notepad.exe",
        ] {
            assert!(validate_url(rejected).is_err(), "{rejected}");
        }
    }

    #[test]
    fn reveal_file_rejects_missing_path_cleanly() {
        let missing = std::env::temp_dir().join(format!(
            "cropmark-missing-reveal-{}.png",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&missing);
        let error = reveal_file(&missing).unwrap_err();
        assert_eq!(error, crate::i18n::t("toast.reveal_missing"));
    }

    #[test]
    fn windows_reveal_arg_strips_verbatim_prefix_and_rejects_quotes() {
        assert_eq!(
            windows_reveal_arg(Path::new(r"\\?\C:\Users\Demo\shot 1.png")).unwrap(),
            r#"/select,"C:\Users\Demo\shot 1.png""#
        );
        assert_eq!(
            windows_reveal_arg(Path::new(r"\\?\UNC\server\share\dir\shot 1.png")).unwrap(),
            r#"/select,"\\server\share\dir\shot 1.png""#
        );
        assert_eq!(
            windows_reveal_arg(Path::new(r"C:\Temp\out.mp4")).unwrap(),
            r#"/select,"C:\Temp\out.mp4""#
        );
        assert!(windows_reveal_arg(Path::new("bad\"path.png")).is_err());
        assert!(windows_reveal_arg(Path::new("")).is_err());
    }

    #[test]
    fn system_permissions_support_matches_host_platform() {
        #[cfg(any(target_os = "macos", windows))]
        assert!(system_permissions_supported());
        #[cfg(not(any(target_os = "macos", windows)))]
        {
            assert!(!system_permissions_supported());
            assert!(open_system_permissions().is_err());
        }
    }
}
