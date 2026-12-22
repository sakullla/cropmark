//! 标注工具注册表、编辑状态与实时绘制（R4/R21）。
//!
//! 预览窗口与后续覆盖层工作区共用这一层：工具语义、撤销/重做与帧坐标
//! 契约都在这里，导出仍由 `crate::annotate` 栅格化。

mod editor;
pub mod registry;
mod ui;

pub use editor::{
    bounds_of, handle_points, AnnotationEditor, AnnotationStyle, PointerFlow, ResizeHandle,
    TextDraft, TextTarget,
};
pub use registry::{ToolId, ToolKind, ToolMode};
pub use ui::{
    annotation_toolbar_ui, color, note_label, paint_annotations, paint_annotations_with_options,
    style_panel_ui, FrameView,
};
