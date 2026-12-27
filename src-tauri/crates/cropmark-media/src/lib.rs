//! Cropmark 流式录屏编码内核（GIF / 动画 WebP / H.264 MP4）。
//! 不依赖任何桌面 UI 栈（egui/winit/wgpu）。

pub mod encoder;

pub use cropmark_core::record::{RecordConfig, RecordError, RecordFormat, RecordRegion};
pub use encoder::{
    check_webp_riff_bounds, open, qp_range_for_quality, validate_region, FrameEncoder,
    TEMP_FILE_PREFIX,
};
