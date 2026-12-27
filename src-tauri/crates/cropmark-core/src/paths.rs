//! 应用数据目录。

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
            Self {
                config_dir: home
                    .join("Library")
                    .join("Application Support")
                    .join(APP_IDENTIFIER),
                data_dir: home
                    .join("Library")
                    .join("Application Support")
                    .join(APP_IDENTIFIER),
                log_dir: home.join("Library").join("Logs").join(APP_IDENTIFIER),
            }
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
            Self {
                config_dir: roaming.join(APP_IDENTIFIER),
                data_dir: roaming.join(APP_IDENTIFIER),
                log_dir: local.join(APP_IDENTIFIER).join("logs"),
            }
        }
        #[cfg(not(any(target_os = "macos", windows)))]
        {
            let home = home_dir().unwrap_or_else(std::env::temp_dir);
            let config_root = env_or("XDG_CONFIG_HOME", home.join(".config"));
            let data_root = env_or("XDG_DATA_HOME", home.join(".local").join("share"));
            let data_dir = data_root.join(APP_IDENTIFIER);
            Self {
                config_dir: config_root.join(APP_IDENTIFIER),
                data_dir: data_dir.clone(),
                log_dir: data_dir.join("logs"),
            }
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

#[cfg(not(target_os = "macos"))]
fn env_or(name: &str, fallback: PathBuf) -> PathBuf {
    std::env::var_os(name)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or(fallback)
}
