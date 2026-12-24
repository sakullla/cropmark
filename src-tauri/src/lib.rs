//! Cropmark 纯 Rust 应用库。
//!
//! 桌面入口是 `src/main.rs`（`cropmark` 二进制）；winit 事件循环、egui 视图与
//! wgpu 渲染在 [`ui`]，抓取、标注、OCR、二维码、历史、贴图与录屏是共享核心。
//! 任何模块都不依赖 Tauri/WebView/前端资源或 Node 构建链。

mod annotate;
mod autostart;
mod beautify;
mod capture;
mod clipboard;
mod context;
mod dock;
mod events;
mod export;
mod export_temp;
mod filename_template;
mod front;
mod history;
mod host;
mod hotkeys;
mod i18n;
mod logging;
mod ocr;
mod paths;
mod pin;
mod pin_store;
mod platform;
mod qr;
pub mod record;
mod settings;
mod single_instance;
mod system;
mod tray;
pub mod ui;
mod updater;
mod updates;
