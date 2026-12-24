//! 主线程派发与 `UiHost` 适配。
//!
//! 后台线程不能直接操作窗口；它们通过 [`UiDispatcher`] 投递命令，native 宿主
//! 把命令转成 winit `UserEvent`。

use std::fmt;
use std::sync::{Arc, Mutex};

use winit::event_loop::EventLoopProxy;

use crate::capture::geometry::MonitorGeom;
use crate::events::AppEvent;
use crate::host::UiHost;
use crate::system::menu::MenuCommand;

use super::window::WindowKey;

/// 可在主线程执行的一次性任务。
pub type UiTask = Box<dyn FnOnce() + Send + 'static>;

/// 跨线程投递的 UI 命令。
pub enum UiCommand {
    Open(WindowKey),
    /// 打开（或唤出）预览窗口并优先居中锚定至目标显示器（跨屏窗口截图 R5）。
    OpenPreviewOn(Option<MonitorGeom>),
    /// 隐藏但保留窗口与视图状态；抓取前后恢复时走 `Open` 唤回。
    Hide(WindowKey),
    Close(WindowKey),
    Focus(WindowKey),
    Task(UiTask),
    Event(AppEvent),
    /// 显式语义与可选动作的 Toast 载荷（R9）。
    ShowToast(crate::ui::toast::ToastPayload),
    /// R2: 推送一条新截图成品到角落快捷浮窗（Quick Access Overlay）。
    PushQuickAccess(crate::ui::quick_access::QuickAccessItem),
    /// 静默抓取后的「贴图」动作：在 UI 线程读取保留帧并打开贴图窗口。
    PinRetained,
    /// None 调整全部贴图，Some 仅恢复再标注的来源贴图。
    PinLevel {
        key: Option<WindowKey>,
        on_top: bool,
    },
    /// R2: 截屏前彻底隐藏当前可见贴图（与用户主动隐藏隔离），结束/取消后恢复可见与置顶态。
    PinCaptureHide(bool),
    /// R6: 长截图状态或实时缩略图发生变化，事件驱动唤醒 Scroll 控制窗（消除静态态 100ms 空转）。
    ScrollStatusChanged,
    Quit,
}

impl fmt::Debug for UiCommand {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Open(key) => formatter.debug_tuple("Open").field(key).finish(),
            Self::OpenPreviewOn(monitor) => {
                formatter.debug_tuple("OpenPreviewOn").field(monitor).finish()
            }
            Self::Hide(key) => formatter.debug_tuple("Hide").field(key).finish(),
            Self::Close(key) => formatter.debug_tuple("Close").field(key).finish(),
            Self::Focus(key) => formatter.debug_tuple("Focus").field(key).finish(),
            Self::Task(_) => formatter.write_str("Task(..)"),
            Self::Event(event) => formatter.debug_tuple("Event").field(event).finish(),
            Self::ShowToast(payload) => formatter.debug_tuple("ShowToast").field(payload).finish(),
            Self::PushQuickAccess(item) => {
                formatter.debug_tuple("PushQuickAccess").field(item).finish()
            }
            Self::PinLevel { key, on_top } => formatter
                .debug_struct("PinLevel")
                .field("key", key)
                .field("on_top", on_top)
                .finish(),
            Self::PinCaptureHide(hide) => formatter.debug_tuple("PinCaptureHide").field(hide).finish(),
            Self::ScrollStatusChanged => formatter.write_str("ScrollStatusChanged"),
            Self::PinRetained => formatter.write_str("PinRetained"),
            Self::Quit => formatter.write_str("Quit"),
        }
    }
}

/// winit 事件循环收到的原生事件。
pub enum NativeEvent {
    Command(UiCommand),
    /// 托盘/Dock 产生的宿主无关菜单动作。
    Menu(MenuCommand),
    Hotkey(u32),
    AccessKit(egui_winit::accesskit_winit::Event),
    RedrawAll,
}

impl fmt::Debug for NativeEvent {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Command(command) => formatter.debug_tuple("Command").field(command).finish(),
            Self::Hotkey(id) => formatter.debug_tuple("Hotkey").field(id).finish(),
            Self::Menu(command) => formatter.debug_tuple("Menu").field(command).finish(),
            Self::AccessKit(event) => formatter
                .debug_tuple("AccessKit")
                .field(&event.window_event)
                .finish(),
            Self::RedrawAll => formatter.write_str("RedrawAll"),
        }
    }
}

impl From<egui_winit::accesskit_winit::Event> for NativeEvent {
    fn from(event: egui_winit::accesskit_winit::Event) -> Self {
        Self::AccessKit(event)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DispatchError(pub &'static str);

impl fmt::Display for DispatchError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.0)
    }
}

impl std::error::Error for DispatchError {}

/// 可跨线程克隆的主线程派发器。事件循环退出后投递返回错误，不 panic。
#[derive(Clone)]
pub struct MainThreadDispatch {
    proxy: Arc<Mutex<EventLoopProxy<NativeEvent>>>,
}

impl MainThreadDispatch {
    pub fn new(proxy: EventLoopProxy<NativeEvent>) -> Self {
        Self {
            proxy: Arc::new(Mutex::new(proxy)),
        }
    }

    pub fn send(&self, event: NativeEvent) -> Result<(), DispatchError> {
        self.proxy
            .lock()
            .map_err(|_| DispatchError("UI dispatch lock poisoned"))?
            .send_event(event)
            .map_err(|_| DispatchError("UI event loop is closed"))
    }
}

impl UiDispatcher for MainThreadDispatch {
    fn dispatch(&self, command: UiCommand) -> Result<(), DispatchError> {
        self.send(NativeEvent::Command(command))
    }
}

/// 任意宿主可实现的 UI 命令接口。
pub trait UiDispatcher: Send + Sync {
    fn dispatch(&self, command: UiCommand) -> Result<(), DispatchError>;
}

/// native 的 `UiHost`：把核心模块的窗口请求转成主线程事件。
#[derive(Clone)]
pub struct NativeUi {
    dispatch: Arc<dyn UiDispatcher>,
}

impl NativeUi {
    pub fn new(dispatch: Arc<dyn UiDispatcher>) -> Self {
        crate::host::install_native_dispatch(dispatch.clone());
        Self { dispatch }
    }

    /// 直接投递命令；`UiHost` 之外的原生入口也可复用。
    pub fn dispatch(&self, command: UiCommand) -> Result<(), String> {
        self.dispatch
            .dispatch(command)
            .map_err(|error| error.to_string())
    }
}

impl UiHost for NativeUi {
    fn open_settings(&self) -> Result<(), String> {
        self.dispatch(UiCommand::Open(WindowKey::Settings))
    }

    fn open_history(&self) -> Result<(), String> {
        self.dispatch(UiCommand::Open(WindowKey::History))
    }

    fn open_guide(&self) -> Result<(), String> {
        self.dispatch(UiCommand::Open(WindowKey::Guide))
    }

    fn show_toast(&self, message: &str) {
        let _ = self
            .dispatch
            .dispatch(UiCommand::Event(AppEvent::Toast(message.to_owned())));
    }

    fn show_toast_payload(&self, payload: crate::ui::toast::ToastPayload) {
        let _ = self.dispatch.dispatch(UiCommand::ShowToast(payload));
    }

    fn run_on_ui(&self, task: Box<dyn FnOnce() + Send>) {
        let _ = self.dispatch.dispatch(UiCommand::Task(task));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex as StdMutex;

    #[derive(Default)]
    struct RecordingDispatcher {
        commands: StdMutex<Vec<String>>,
    }

    impl UiDispatcher for RecordingDispatcher {
        fn dispatch(&self, command: UiCommand) -> Result<(), DispatchError> {
            self.commands
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push(format!("{:?}", command));
            Ok(())
        }
    }

    #[test]
    fn native_ui_maps_host_calls_to_window_commands() {
        let recorder = Arc::new(RecordingDispatcher::default());
        let ui = NativeUi::new(recorder.clone());
        ui.open_settings().unwrap();
        ui.open_history().unwrap();
        ui.open_guide().unwrap();
        ui.show_toast("saved");
        ui.show_toast_payload(crate::ui::toast::ToastPayload::new(
            "failed",
            crate::ui::toast::ToastTone::Danger,
        ));
        let commands = recorder
            .commands
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        assert_eq!(
            commands,
            vec![
                "Open(Settings)".to_string(),
                "Open(History)".to_string(),
                "Open(Guide)".to_string(),
                "Event(Toast(\"saved\"))".to_string(),
                "ShowToast(ToastPayload { message: \"failed\", tone: Danger, action: None })"
                    .to_string(),
            ]
        );
    }

    #[test]
    fn quit_and_task_commands_are_debuggable() {
        assert_eq!(format!("{:?}", UiCommand::Quit), "Quit");
        assert_eq!(format!("{:?}", UiCommand::PinRetained), "PinRetained");
        assert_eq!(
            format!("{:?}", UiCommand::PinCaptureHide(true)),
            "PinCaptureHide(true)"
        );
        assert_eq!(
            format!("{:?}", UiCommand::PinCaptureHide(false)),
            "PinCaptureHide(false)"
        );
        assert_eq!(
            format!("{:?}", UiCommand::ScrollStatusChanged),
            "ScrollStatusChanged"
        );
        let task: UiTask = Box::new(|| {});
        assert_eq!(format!("{:?}", UiCommand::Task(task)), "Task(..)");
    }

    #[test]
    fn hide_is_distinct_from_close_and_reveal_reuses_open() {
        assert_eq!(
            format!("{:?}", UiCommand::Hide(WindowKey::Preview)),
            "Hide(Preview)"
        );
        assert_eq!(
            format!("{:?}", UiCommand::Close(WindowKey::Preview)),
            "Close(Preview)"
        );
        // 恢复走 Open：已隐藏窗口的记录仍在，native 会唤出而不是重建。
        assert_eq!(
            format!("{:?}", UiCommand::Open(WindowKey::Preview)),
            "Open(Preview)"
        );
        let monitor = MonitorGeom::from_physical("display-2", 1920, 0, 1920, 1080, 1.0);
        assert!(format!("{:?}", UiCommand::OpenPreviewOn(Some(monitor))).contains("display-2"));
        assert_eq!(
            format!("{:?}", UiCommand::OpenPreviewOn(None)),
            "OpenPreviewOn(None)"
        );
    }
}
