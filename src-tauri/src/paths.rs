//! 应用数据目录。
//!
//! 必须与 0.3.48 的 `app_config_dir` / `app_data_dir` / `app_log_dir` 保持一致，
//! 保证旧版 `settings.json`、历史与贴图目录可直接复用。
//! 纯函数 [`AppPaths::from_roots`] 供测试注入；[`AppPaths::platform`] 读取
//! 当前平台环境变量。

use std::path::{Path, PathBuf};

/// 与安装包、单实例共用的应用标识。
pub const APP_IDENTIFIER: &str = "app.cropmark.desktop";
pub const SETTINGS_FILE: &str = "settings.json";
pub const HISTORY_DIR: &str = "history";
pub const PINS_DIR: &str = "pins";

/// 三类持久化目录。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppPaths {
    pub config_dir: PathBuf,
    pub data_dir: PathBuf,
    pub log_dir: PathBuf,
}

impl AppPaths {
    /// 当前平台的目录映射，失败时退回临时目录。
    pub fn platform() -> Self {
        #[cfg(target_os = "macos")]
        {
            let home = home_dir().unwrap_or_else(std::env::temp_dir);
            return Self {
                config_dir: home
                    .join("Library")
                    .join("Application Support")
                    .join(APP_IDENTIFIER),
                data_dir: home
                    .join("Library")
                    .join("Application Support")
                    .join(APP_IDENTIFIER),
                log_dir: home.join("Library").join("Logs").join(APP_IDENTIFIER),
            };
        }
        #[cfg(windows)]
        {
            let roaming = env_or(
                "APPDATA",
                home_dir()
                    .map(|home| home.join("AppData").join("Roaming"))
                    .unwrap_or_else(std::env::temp_dir),
            );
            let local = env_or(
                "LOCALAPPDATA",
                home_dir()
                    .map(|home| home.join("AppData").join("Local"))
                    .unwrap_or_else(std::env::temp_dir),
            );
            return Self {
                config_dir: roaming.join(APP_IDENTIFIER),
                data_dir: roaming.join(APP_IDENTIFIER),
                log_dir: local.join(APP_IDENTIFIER).join("logs"),
            };
        }
        #[cfg(not(any(target_os = "macos", windows)))]
        {
            let home = home_dir().unwrap_or_else(std::env::temp_dir);
            let config_root = env_or(
                "XDG_CONFIG_HOME",
                home.join(".config"),
            );
            let data_root = env_or(
                "XDG_DATA_HOME",
                home.join(".local").join("share"),
            );
            let data_dir = data_root.join(APP_IDENTIFIER);
            return Self {
                config_dir: config_root.join(APP_IDENTIFIER),
                data_dir: data_dir.clone(),
                log_dir: data_dir.join("logs"),
            };
        }
    }

    /// 测试与嵌入式宿主用：由显式根目录构造，不做平台查询。
    pub fn from_roots(config_root: &Path, data_root: &Path, log_root: &Path) -> Self {
        Self {
            config_dir: config_root.join(APP_IDENTIFIER),
            data_dir: data_root.join(APP_IDENTIFIER),
            log_dir: log_root.join(APP_IDENTIFIER),
        }
    }

    pub fn settings_file(&self) -> PathBuf {
        self.config_dir.join(SETTINGS_FILE)
    }

    pub fn history_dir(&self) -> PathBuf {
        self.data_dir.join(HISTORY_DIR)
    }

    pub fn pins_dir(&self) -> PathBuf {
        self.data_dir.join(PINS_DIR)
    }
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|value| !value.is_empty())
        .or_else(|| std::env::var_os("USERPROFILE").filter(|value| !value.is_empty()))
        .map(PathBuf::from)
}

fn env_or(name: &str, fallback: PathBuf) -> PathBuf {
    std::env::var_os(name)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or(fallback)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn appends_identifier_to_explicit_roots() {
        let paths = AppPaths::from_roots(
            Path::new("/tmp/config"),
            Path::new("/tmp/data"),
            Path::new("/tmp/logs"),
        );
        assert_eq!(paths.config_dir, Path::new("/tmp/config/app.cropmark.desktop"));
        assert_eq!(paths.data_dir, Path::new("/tmp/data/app.cropmark.desktop"));
        assert_eq!(paths.log_dir, Path::new("/tmp/logs/app.cropmark.desktop"));
    }

    #[test]
    fn settings_history_and_pins_live_under_documented_dirs() {
        let paths = AppPaths::from_roots(
            Path::new("/tmp/config"),
            Path::new("/tmp/data"),
            Path::new("/tmp/logs"),
        );
        assert_eq!(
            paths.settings_file(),
            Path::new("/tmp/config/app.cropmark.desktop/settings.json")
        );
        assert_eq!(
            paths.history_dir(),
            Path::new("/tmp/data/app.cropmark.desktop/history")
        );
        assert_eq!(
            paths.pins_dir(),
            Path::new("/tmp/data/app.cropmark.desktop/pins")
        );
    }

    #[test]
    fn platform_paths_are_absolute_and_share_identifier() {
        let paths = AppPaths::platform();
        assert!(paths.config_dir.is_absolute());
        assert!(paths.data_dir.is_absolute());
        assert!(paths.log_dir.is_absolute());
        assert!(paths.config_dir.ends_with(APP_IDENTIFIER));
        assert!(paths.data_dir.ends_with(APP_IDENTIFIER));
        #[cfg(target_os = "macos")]
        assert!(paths.log_dir.ends_with(APP_IDENTIFIER));
        #[cfg(not(target_os = "macos"))]
        assert!(paths
            .log_dir
            .ends_with(Path::new(APP_IDENTIFIER).join("logs")));
    }
}
