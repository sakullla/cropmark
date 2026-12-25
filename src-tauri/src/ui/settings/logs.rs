//! 设置/帮助页共用的日志目录与外部打开。
//!
//! 这里按平台调用系统默认程序，不经过任何 WebView 插件。
//! 日志文件名与目录沿用 0.3.48（`<log_dir>/cropmark.log`），便于升级后继续
//! 找到同一份诊断记录。

use std::path::{Path, PathBuf};
use std::process::Command;

pub const LOG_FILE_NAME: &str = "cropmark.log";

/// 当前进程的日志文件；上下文尚未安装时返回 `None`。
pub fn log_file_path() -> Option<PathBuf> {
    crate::context::get().map(|context| context.paths.log_dir.join(LOG_FILE_NAME))
}

pub fn log_display() -> Option<String> {
    log_file_path().map(|path| path.to_string_lossy().into_owned())
}

/// 打开日志目录；目录不存在时先创建。
pub fn open_log_directory() -> Result<(), String> {
    let context = crate::context::get().ok_or_else(|| "unavailable".to_string())?;
    let dir = context.paths.log_dir.clone();
    std::fs::create_dir_all(&dir).map_err(|error| error.to_string())?;
    open_path(&dir)
}

/// 用系统文件管理器打开指定目录（要求目录已存在）。
pub fn open_directory(dir: &Path) -> Result<(), String> {
    if !dir.is_dir() {
        return Err(crate::i18n::tp(
            "error.capture.quick_save_dir_missing",
            &[("path", &dir.display().to_string())],
        ));
    }
    open_path(dir)
}

/// 用系统默认浏览器打开一个 https 地址；只接受 http(s)，避免把任意字符串
/// 交给 shell。
pub fn open_url(url: &str) -> Result<(), String> {
    let trimmed = url.trim();
    if !(trimmed.starts_with("https://") || trimmed.starts_with("http://")) {
        return Err("unsupported url".to_string());
    }
    open_target(trimmed)
}

fn open_path(path: &Path) -> Result<(), String> {
    open_target(&path.to_string_lossy())
}

#[cfg(target_os = "macos")]
fn open_target(target: &str) -> Result<(), String> {
    spawn(Command::new("open").arg(target))
}

#[cfg(windows)]
fn open_target(target: &str) -> Result<(), String> {
    if target.starts_with("http://") || target.starts_with("https://") {
        spawn(
            Command::new("rundll32")
                .arg("url.dll,FileProtocolHandler")
                .arg(target),
        )
    } else {
        spawn(Command::new("explorer").arg(target))
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
fn open_target(target: &str) -> Result<(), String> {
    spawn(Command::new("xdg-open").arg(target))
}

fn spawn(command: &mut Command) -> Result<(), String> {
    command
        .spawn()
        .map(|_| ())
        .map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_non_http_urls() {
        assert!(open_url("file:///etc/passwd").is_err());
        assert!(open_url("javascript:alert(1)").is_err());
        assert!(open_url("").is_err());
    }

    #[test]
    fn log_file_name_matches_legacy_logging() {
        assert_eq!(LOG_FILE_NAME, "cropmark.log");
    }
}
