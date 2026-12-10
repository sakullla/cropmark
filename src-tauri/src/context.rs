//! 进程级应用上下文。
//!
//! 核心模块通过这里访问路径、设置快照、事件总线与 UI 宿主，不再直接持有
//! `tauri::AppHandle`。迁移期由 Tauri setup 安装一次；native 入口后续复用
//! 同一结构。设置仍以 [`crate::settings::SessionState`] 为运行时权威，这里
//! 的副本用于无 Tauri 依赖的读取与启动快照。native 壳没有 `SessionState`，
//! 热键注册结果与托盘可用性放在 [`RuntimeFeedback`]，供设置窗口显示可见反馈
//! （legacy 仍写 `SessionState`，两者互不影响）。

use std::sync::{Arc, OnceLock, RwLock};

use crate::events::EventBus;
use crate::host::UiHost;
use crate::hotkeys::{HotkeyErrors, Hotkeys};
use crate::paths::AppPaths;
use crate::settings::StoredSettings;

/// 最近一次 OS 注册使用的热键与失败项。保存快照是为了只在草稿未被修改时
/// 展示注册失败，避免用户改键后仍看到旧组合的错误。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HotkeyRegistration {
    pub hotkeys: Hotkeys,
    pub errors: HotkeyErrors,
}

/// native 宿主的运行时反馈。托盘默认可用；启动安装失败时由运行时标记。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeFeedback {
    pub hotkey: HotkeyRegistration,
    pub tray_available: bool,
}

impl Default for RuntimeFeedback {
    fn default() -> Self {
        Self {
            hotkey: HotkeyRegistration::default(),
            tray_available: true,
        }
    }
}

pub struct AppCtx {
    pub paths: AppPaths,
    settings: RwLock<StoredSettings>,
    feedback: RwLock<RuntimeFeedback>,
    pub events: EventBus,
    ui: OnceLock<Box<dyn UiHost>>,
}

static APP: OnceLock<Arc<AppCtx>> = OnceLock::new();

/// 安装进程上下文；重复调用返回已安装的实例。
pub fn install(paths: AppPaths, settings: StoredSettings) -> Arc<AppCtx> {
    let ctx = Arc::new(AppCtx {
        paths,
        settings: RwLock::new(settings),
        feedback: RwLock::new(RuntimeFeedback::default()),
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

/// native 运行时反馈；上下文尚未安装时返回默认值（托盘可用、无热键错误）。
pub fn feedback() -> RuntimeFeedback {
    get().map(|ctx| ctx.feedback()).unwrap_or_default()
}

/// 供原生设置窗口取回最近一次注册结果。
pub fn hotkey_registration() -> HotkeyRegistration {
    feedback().hotkey
}

/// 记录 OS 注册结果；上下文尚未安装时静默丢弃（纯视图测试路径）。
pub fn set_hotkey_registration(hotkeys: Hotkeys, errors: HotkeyErrors) {
    if let Some(ctx) = get() {
        ctx.set_hotkey_registration(hotkeys, errors);
    }
}

/// 托盘是否可用；设置窗口据此常驻无托盘提示。
pub fn tray_available() -> bool {
    feedback().tray_available
}

pub fn mark_tray_unavailable() {
    if let Some(ctx) = get() {
        ctx.set_tray_available(false);
    }
}

pub fn mark_tray_available() {
    if let Some(ctx) = get() {
        ctx.set_tray_available(true);
    }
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

    pub fn feedback(&self) -> RuntimeFeedback {
        self.feedback
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub fn set_hotkey_registration(&self, hotkeys: Hotkeys, errors: HotkeyErrors) {
        let mut feedback = self
            .feedback
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        feedback.hotkey = HotkeyRegistration { hotkeys, errors };
    }

    pub fn set_tray_available(&self, available: bool) {
        self.feedback
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .tray_available = available;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paths::AppPaths;

    #[test]
    fn settings_roundtrip() {
        let ctx = test_context();
        let mut next = ctx.settings();
        next.language = "en".into();
        ctx.replace_settings(next);
        assert_eq!(ctx.settings().language, "en");
    }

    fn test_context() -> AppCtx {
        AppCtx {
            paths: AppPaths::from_roots(
                std::path::Path::new("/tmp/config"),
                std::path::Path::new("/tmp/data"),
                std::path::Path::new("/tmp/logs"),
            ),
            settings: RwLock::new(StoredSettings::default()),
            feedback: RwLock::new(RuntimeFeedback::default()),
            events: EventBus::new(),
            ui: OnceLock::new(),
        }
    }

    #[test]
    fn feedback_defaults_to_available_tray_and_no_hotkey_errors() {
        let ctx = test_context();
        let feedback = ctx.feedback();
        assert!(feedback.tray_available);
        assert!(feedback.hotkey.errors.region.is_none());
        assert_eq!(feedback.hotkey.hotkeys, Hotkeys::default());
    }

    #[test]
    fn feedback_keeps_hotkey_registration_and_tray_state() {
        let ctx = test_context();
        ctx.set_hotkey_registration(
            Hotkeys::default(),
            HotkeyErrors {
                region: Some("error.hotkey.register".into()),
                ..HotkeyErrors::default()
            },
        );
        ctx.set_tray_available(false);

        let feedback = ctx.feedback();
        assert!(!feedback.tray_available);
        assert_eq!(feedback.hotkey.hotkeys, Hotkeys::default());
        assert_eq!(
            feedback.hotkey.errors.region.as_deref(),
            Some("error.hotkey.register")
        );

        ctx.set_tray_available(true);
        assert!(ctx.feedback().tray_available);
    }
}
