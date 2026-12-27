//! 单实例运行(R1,ADR-1)。

#[cfg(unix)]
mod unix;
#[cfg(target_os = "windows")]
mod windows;

#[cfg(unix)]
use unix as platform;
#[cfg(target_os = "windows")]
use windows as platform;

use std::sync::Arc;

use serde::{Deserialize, Serialize};

/// 应用标识:与安装包/数据目录使用的 identifier 一致。仅用于派生实例名,
/// 不含版本号(实例判定不随版本变化)。
pub const INSTANCE_ID: &str = "app.cropmark.desktop";

/// 第二实例转发给首实例的启动上下文。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SecondLaunch {
    pub args: Vec<String>,
    pub cwd: Option<String>,
}

impl SecondLaunch {
    pub fn current() -> Self {
        Self {
            args: std::env::args_os()
                .skip(1)
                .map(|arg| arg.to_string_lossy().into_owned())
                .collect(),
            cwd: std::env::current_dir()
                .ok()
                .map(|path| path.to_string_lossy().into_owned()),
        }
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        serde_json::to_vec(self).unwrap_or_default()
    }

    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        serde_json::from_slice(bytes).ok()
    }
}

pub type LaunchHandler = Arc<dyn Fn(SecondLaunch) + Send + Sync + 'static>;

pub fn settings_handler<F>(open_settings: F) -> LaunchHandler
where
    F: Fn() + Send + Sync + 'static,
{
    Arc::new(move |_launch| open_settings())
}

pub enum Acquire {
    Primary(Primary),
    Forwarded,
}

#[cfg(unix)]
pub use unix::Primary;
#[cfg(target_os = "windows")]
pub use windows::Primary;

pub fn instance_key(app_id: &str) -> String {
    format!("cropmark-{app_id}")
}

pub fn acquire(app_id: &str, handler: LaunchHandler) -> Result<Acquire, String> {
    platform::acquire(app_id, handler)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn single_instance_key_payload_and_settings_handler() {
        assert_eq!(INSTANCE_ID, crate::paths::APP_IDENTIFIER);
        let key = instance_key(INSTANCE_ID);
        assert!(key.contains(INSTANCE_ID));
        assert!(!key.contains(env!("CARGO_PKG_VERSION")));

        let launch = SecondLaunch {
            args: vec!["--flag".into(), "带空格 参数".into()],
            cwd: Some("C:\\工作 目录".into()),
        };
        assert_eq!(SecondLaunch::from_bytes(&launch.to_bytes()), Some(launch.clone()));
        assert_eq!(SecondLaunch::from_bytes(b"not-json"), None);

        let hits = Arc::new(AtomicUsize::new(0));
        let hits_clone = Arc::clone(&hits);
        let handler = settings_handler(move || {
            hits_clone.fetch_add(1, Ordering::SeqCst);
        });
        handler(launch);
        assert_eq!(hits.load(Ordering::SeqCst), 1);
    }
}
