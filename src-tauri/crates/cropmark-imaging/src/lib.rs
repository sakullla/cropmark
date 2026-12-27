//! Cropmark 图像处理与离线识别基础库：标注光栅化、模糊/马赛克、贴纸、美化合成、
//! 纯本地二维码解码与 SVG 图标蒙版栅格化。不依赖任何桌面 UI 栈（egui/winit/wgpu）。

pub mod annotate;
pub mod beautify;
pub mod icons;
pub mod qr;
