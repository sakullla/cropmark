//! 纯 Rust 原生窗口体系（R2/R13）。
//!
//! `winit` 负责事件循环与窗口，`egui` 负责即时模式 UI，`wgpu` 负责渲染；
//! 本模块只服务普通窗口，全屏覆盖层仍由 `capture::selection` 的原生壳承担。
//! legacy Tauri 宿主通过 `UiHost`/`UiDispatcher` 共享窗口键与主线程派发语义，
//! 不链接这里的 winit 窗口实现。

mod design;
pub mod dispatch;
pub mod fonts;
pub mod guide;
pub mod history;
pub mod hub;
pub mod icons;
pub mod manager;
pub mod pin;
pub mod record;
pub mod runtime;
pub mod scroll;
pub mod settings;
pub mod theme;
pub mod views;
pub mod window;

pub mod annotation;
pub mod color_picker;
pub mod delay;
pub mod error;
pub mod ocr;
pub mod preview;
pub mod qr;
pub mod quick_access;
pub mod toast;
pub mod video;

pub use dispatch::{
    DispatchError, MainThreadDispatch, NativeEvent, NativeUi, UiCommand, UiDispatcher, UiTask,
};
pub use manager::{CloseAction, OpenAction, WindowManager, WindowStatus};
pub use runtime::{centered_origin, run, NativeError, NativeOptions, USAGE};
pub use theme::{Accent, Palette, Theme, ThemeMode};
pub use window::{CloseBehavior, WindowKey, WindowSpec};
