//! UI 宿主抽象。
//!
//! 核心模块只声明“要打开什么/提示什么”；迁移期由 [`TauriUi`] 调用现有
//! WebView 窗口，native 入口实现自己的宿主。方法必须可在后台线程调用，
//! 具体宿主负责切回 UI 线程。

use tauri::AppHandle;

pub trait UiHost: Send + Sync {
    fn open_settings(&self) -> Result<(), String>;
    fn open_history(&self) -> Result<(), String>;
    fn open_guide(&self) -> Result<(), String>;
    fn show_toast(&self, message: &str);
    fn run_on_ui(&self, task: Box<dyn FnOnce() + Send>);
}

/// 迁移期适配器：继续使用现有 WebView 窗口与主线程派发。
#[derive(Clone)]
pub struct TauriUi {
    app: AppHandle,
}

impl TauriUi {
    pub fn new(app: AppHandle) -> Self {
        Self { app }
    }
}

impl UiHost for TauriUi {
    fn open_settings(&self) -> Result<(), String> {
        crate::settings::open_settings(&self.app)
    }

    fn open_history(&self) -> Result<(), String> {
        crate::history::open_window(&self.app)
    }

    fn open_guide(&self) -> Result<(), String> {
        crate::settings::open_guide_window(&self.app)
    }

    fn show_toast(&self, message: &str) {
        crate::capture::ui::show_toast(&self.app, message);
    }

    fn run_on_ui(&self, task: Box<dyn FnOnce() + Send>) {
        let _ = self.app.run_on_main_thread(task);
    }
}
