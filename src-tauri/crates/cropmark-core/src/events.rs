//! 进程内事件总线。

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
