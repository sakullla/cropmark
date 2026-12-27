//! Cropmark 底层共享核心库：像素缓冲、多屏几何、错误分类、i18n、字体、配色、
//! 路径、日志、文件名模板、事件总线、单实例、开机自启与共享基础类型。
//! 不依赖任何桌面 UI 栈（egui/winit/wgpu）。

pub mod autostart;
pub mod buffer;
pub mod error;
pub mod events;
pub mod filename_template;
pub mod fonts;
pub mod front;
pub mod geometry;
pub mod i18n;
pub mod logging;
pub mod paths;
pub mod record;
pub mod single_instance;
pub mod theme;

/// 贴图窗口最低允许透明度（供贴图持久层与窗口特效层共享）。
pub const PIN_MIN_OPACITY: f32 = 0.05;
/// 序号标注起点允许范围（供设置层、标注编辑器与选区壳共享）。
pub const MIN_NUMBER_START: u32 = 1;
pub const MAX_NUMBER_START: u32 = 999;
