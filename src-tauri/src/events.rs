//! 进程内事件总线。
//!
//! 取代 WebView 的 `emit`/`listen`：核心模块发布事件，原生窗口、托盘与
//! 设置页订阅。迁移期 Tauri 适配器可以把事件继续转发到旧前端，native
//! 宿主则转为 winit 用户事件。

use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Mutex;

/// 需要跨窗口/托盘同步的应用事件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppEvent {
    SettingsChanged,
    LanguageChanged,
    ThemeChanged,
    CaptureRequested,
    OpenSettings,
    OpenHistory,
    OpenGuide,
    Toast(String),
    Quit,
}

/// 多订阅者广播；发送失败（接收端已销毁）的订阅会被移除。
#[derive(Debug, Default)]
pub struct EventBus {
    subscribers: Mutex<Vec<Sender<AppEvent>>>,
}

impl EventBus {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn subscribe(&self) -> Receiver<AppEvent> {
        let (sender, receiver) = mpsc::channel();
        self.subscribers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(sender);
        receiver
    }

    pub fn emit(&self, event: AppEvent) {
        let mut subscribers = self
            .subscribers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        subscribers.retain(|sender| sender.send(event.clone()).is_ok());
    }

    pub fn subscriber_count(&self) -> usize {
        self.subscribers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_subscriber_receives_each_event() {
        let bus = EventBus::new();
        let first = bus.subscribe();
        let second = bus.subscribe();
        bus.emit(AppEvent::OpenSettings);
        assert_eq!(first.recv().unwrap(), AppEvent::OpenSettings);
        assert_eq!(second.recv().unwrap(), AppEvent::OpenSettings);
    }

    #[test]
    fn dropped_subscriber_is_removed() {
        let bus = EventBus::new();
        let receiver = bus.subscribe();
        drop(receiver);
        bus.emit(AppEvent::Quit);
        assert_eq!(bus.subscriber_count(), 0);
    }
}
