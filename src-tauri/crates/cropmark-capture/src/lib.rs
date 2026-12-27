//! Cropmark 屏幕抓取、选区引擎、元素吸附、长截图拼接与平台原生选区壳。
//! 不依赖任何桌面 UI 栈（egui/winit/wgpu）或 OCR/视频编码/更新器。

use serde::Deserialize;

pub use cropmark_core::buffer;
pub use cropmark_core::error;
pub use cropmark_core::geometry;

pub mod hide;
#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
pub mod native_overlay;
pub mod platform;
pub mod scroll;
pub mod selection;
pub mod snap;
pub mod windows_list;
pub use windows_list::SourceWindowMeta;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegionSelection {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// Actions a platform shell can request on a finished selection without
/// opening a workspace (R3). R2 起「取字」不再走静默动作:它提交区域并置
/// `pending_ocr` 打开工作区覆盖层,因此这里没有 Ocr。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum QuietAction {
    Copy,
    Save,
    #[serde(alias = "quick_save")]
    QuickSave,
    Pin,
}
