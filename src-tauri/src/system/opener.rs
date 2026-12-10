//! 使用系统默认程序打开 URL/目录（R6）。
//!
//! 取代 `tauri-plugin-opener`：URL 只接受 http(s)，路径交给 `open` crate，
//! 由各平台调用 `open` / `ShellExecuteW` / `xdg-open`。不经过 shell 拼接，
//! 也不依赖 Tauri 运行时。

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
}
