//! 窗口生命周期状态机。
//!
//! 这里不持有 `winit::Window`，只回答“现在应该创建、唤出还是关闭/隐藏”，
//! 因此 legacy Tauri 宿主与 native 事件循环可以共用同一套键和语义。

use std::collections::BTreeMap;

use super::window::{CloseBehavior, WindowKey};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowStatus {
    /// 窗口已创建且可见（或正在执行创建）。
    Created,
    /// 窗口仍存在但已隐藏，下次打开应唤出而不是重建。
    Hidden,
    /// 已收到关闭请求，等待宿主销毁/隐藏。
    CloseRequested,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenAction {
    Create(WindowKey),
    Reveal(WindowKey),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseAction {
    Hide(WindowKey),
    Destroy(WindowKey),
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct WindowRecord {
    status: WindowStatus,
    opens: u32,
}

/// 进程内窗口表。重复打开只提升/唤出已有窗口，不创建副本。
#[derive(Debug, Default)]
pub struct WindowManager {
    windows: BTreeMap<WindowKey, WindowRecord>,
    focused: Option<WindowKey>,
}

impl WindowManager {
    pub fn new() -> Self {
        Self::default()
    }

    /// 打开或唤出。已有窗口返回 `Reveal`，没有窗口才返回 `Create`。
    pub fn request_open(&mut self, key: WindowKey) -> OpenAction {
        match self.windows.get_mut(&key) {
            Some(record) => {
                record.opens = record.opens.saturating_add(1);
                record.status = WindowStatus::Created;
                self.focused = Some(key);
                OpenAction::Reveal(key)
            }
            None => {
                self.windows.insert(
                    key,
                    WindowRecord {
                        status: WindowStatus::Created,
                        opens: 1,
                    },
                );
                self.focused = Some(key);
                OpenAction::Create(key)
            }
        }
    }

    /// 宿主完成创建后确认。重复调用幂等。
    pub fn created(&mut self, key: WindowKey) {
        self.windows.insert(
            key,
            WindowRecord {
                status: WindowStatus::Created,
                opens: self
                    .windows
                    .get(&key)
                    .map_or(1, |record| record.opens.max(1)),
            },
        );
        self.focused = Some(key);
    }

    /// 窗口被隐藏并等待复用。
    pub fn hidden(&mut self, key: WindowKey) {
        if let Some(record) = self.windows.get_mut(&key) {
            record.status = WindowStatus::Hidden;
        }
        if self.focused == Some(key) {
            self.focused = None;
        }
    }

    /// 收到关闭请求（标题栏关闭、Alt+F4、Esc 等）。按窗口规格决定销毁还是隐藏。
    pub fn request_close(&mut self, key: WindowKey) -> CloseAction {
        let Some(record) = self.windows.get_mut(&key) else {
            return CloseAction::None;
        };
        record.status = WindowStatus::CloseRequested;
        if self.focused == Some(key) {
            self.focused = None;
        }
        match key.spec().close_behavior {
            CloseBehavior::Hide => CloseAction::Hide(key),
            CloseBehavior::Destroy => CloseAction::Destroy(key),
        }
    }

    /// 宿主完成销毁后移除记录。
    pub fn closed(&mut self, key: WindowKey) {
        self.windows.remove(&key);
        if self.focused == Some(key) {
            self.focused = None;
        }
    }

    /// 进程退出前清空全部窗口记录，返回需要宿主销毁的键。
    pub fn close_all(&mut self) -> Vec<WindowKey> {
        let keys = self.windows.keys().copied().collect();
        self.windows.clear();
        self.focused = None;
        keys
    }

    pub fn is_open(&self, key: WindowKey) -> bool {
        self.windows.contains_key(&key)
    }

    pub fn status(&self, key: WindowKey) -> Option<WindowStatus> {
        self.windows.get(&key).map(|record| record.status)
    }

    pub fn open_keys(&self) -> Vec<WindowKey> {
        self.windows.keys().copied().collect()
    }

    pub fn focused(&self) -> Option<WindowKey> {
        self.focused
    }

    pub fn is_empty(&self) -> bool {
        self.windows.is_empty()
    }

    pub fn len(&self) -> usize {
        self.windows.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn second_open_reveals_instead_of_duplicating() {
        let mut manager = WindowManager::new();
        assert_eq!(
            manager.request_open(WindowKey::Settings),
            OpenAction::Create(WindowKey::Settings)
        );
        assert_eq!(
            manager.request_open(WindowKey::Settings),
            OpenAction::Reveal(WindowKey::Settings)
        );
        assert_eq!(manager.len(), 1);
        assert_eq!(manager.open_keys(), vec![WindowKey::Settings]);
    }

    #[test]
    fn destroy_behavior_removes_and_hide_behavior_keeps() {
        let mut manager = WindowManager::new();
        manager.request_open(WindowKey::History);
        assert_eq!(
            manager.request_close(WindowKey::History),
            CloseAction::Destroy(WindowKey::History)
        );
        manager.closed(WindowKey::History);
        assert!(manager.is_empty());

        manager.request_open(WindowKey::Pin(1));
        assert_eq!(
            manager.request_close(WindowKey::Pin(1)),
            CloseAction::Hide(WindowKey::Pin(1))
        );
        manager.hidden(WindowKey::Pin(1));
        assert_eq!(
            manager.status(WindowKey::Pin(1)),
            Some(WindowStatus::Hidden)
        );
        assert_eq!(
            manager.request_open(WindowKey::Pin(1)),
            OpenAction::Reveal(WindowKey::Pin(1))
        );
    }

    #[test]
    fn close_all_reports_every_live_window() {
        let mut manager = WindowManager::new();
        for key in [WindowKey::Settings, WindowKey::Preview, WindowKey::Toast] {
            manager.request_open(key);
        }
        let mut closed = manager.close_all();
        closed.sort();
        assert_eq!(
            closed,
            vec![WindowKey::Settings, WindowKey::Preview, WindowKey::Toast]
        );
        assert!(manager.is_empty());
        assert_eq!(manager.focused(), None);
    }

    #[test]
    fn unknown_close_is_noop_and_focus_tracks_last_open() {
        let mut manager = WindowManager::new();
        assert_eq!(manager.request_close(WindowKey::Guide), CloseAction::None);
        manager.request_open(WindowKey::Settings);
        manager.request_open(WindowKey::History);
        assert_eq!(manager.focused(), Some(WindowKey::History));
        manager.closed(WindowKey::History);
        assert_eq!(manager.focused(), None);
        manager.created(WindowKey::Settings);
        assert_eq!(manager.focused(), Some(WindowKey::Settings));
    }
}
