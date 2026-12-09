//! 进程级应用上下文。
//!
//! 核心模块通过这里访问路径、设置快照、事件总线与 UI 宿主，不再直接持有
//! `tauri::AppHandle`。迁移期由 Tauri setup 安装一次；native 入口后续复用
//! 同一结构。设置仍以 [`crate::settings::SessionState`] 为运行时权威，这里
//! 的副本用于无 Tauri 依赖的读取与启动快照。

use std::sync::{Arc, OnceLock, RwLock};

use crate::events::EventBus;
use crate::host::UiHost;
use crate::paths::AppPaths;
use crate::settings::StoredSettings;

pub struct AppCtx {
    pub paths: AppPaths,
    settings: RwLock<StoredSettings>,
    pub events: EventBus,
    ui: OnceLock<Box<dyn UiHost>>,
}

static APP: OnceLock<Arc<AppCtx>> = OnceLock::new();

/// 安装进程上下文；重复调用返回已安装的实例。
pub fn install(paths: AppPaths, settings: StoredSettings) -> Arc<AppCtx> {
    let ctx = Arc::new(AppCtx {
        paths,
        settings: RwLock::new(settings),
        events: EventBus::new(),
        ui: OnceLock::new(),
    });
    APP.get_or_init(|| ctx.clone()).clone()
}

/// 当前进程上下文；测试或极端早期路径可能尚未安装。
pub fn get() -> Option<&'static Arc<AppCtx>> {
    APP.get()
}

/// 安装 UI 宿主；只允许一次。
pub fn set_ui(host: Box<dyn UiHost>) -> bool {
    get().is_some_and(|ctx| ctx.ui.set(host).is_ok())
}

/// 当前 UI 宿主。
pub fn ui() -> Option<&'static dyn UiHost> {
    get().and_then(|ctx| ctx.ui.get()).map(|host| host.as_ref())
}

impl AppCtx {
    pub fn settings(&self) -> StoredSettings {
        self.settings
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub fn replace_settings(&self, settings: StoredSettings) {
        *self
            .settings
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = settings;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paths::AppPaths;

    #[test]
    fn settings_roundtrip() {
        let ctx = AppCtx {
            paths: AppPaths::from_roots(
                std::path::Path::new("/tmp/config"),
                std::path::Path::new("/tmp/data"),
                std::path::Path::new("/tmp/logs"),
            ),
            settings: RwLock::new(StoredSettings::default()),
            events: EventBus::new(),
            ui: OnceLock::new(),
        };
        let mut next = ctx.settings();
        next.language = "en".into();
        ctx.replace_settings(next);
        assert_eq!(ctx.settings().language, "en");
    }
}
