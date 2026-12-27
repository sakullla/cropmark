//! Cropmark 纯 Rust 应用库。
//!
//! 桌面入口是 `src/main.rs`（`cropmark` 二进制）；winit 事件循环、egui 视图与
//! wgpu 渲染在 [`ui`]，底层能力由 `cropmark-core` / `cropmark-imaging` /
//! `cropmark-ocr` / `cropmark-updater` / `cropmark-media` 提供。
//! 任何模块都不依赖 Tauri/WebView/前端资源或 Node 构建链。

pub(crate) use cropmark_core::autostart;
pub(crate) use cropmark_core::events;
pub(crate) use cropmark_core::filename_template;
pub(crate) use cropmark_core::front;
pub(crate) use cropmark_core::i18n;
pub(crate) use cropmark_core::logging;
pub(crate) use cropmark_core::paths;
pub(crate) use cropmark_core::single_instance;
pub(crate) use cropmark_imaging::annotate;
pub(crate) use cropmark_imaging::beautify;

mod capture;
mod clipboard;
mod context;
mod dock;
mod export;
mod export_temp;
mod history;
mod host;
mod hotkeys;
mod ocr;
mod pin;
mod pin_store;
mod platform;
mod qr;
pub mod record;
mod settings;
mod system;
mod tray;
pub mod ui;
mod updater;
mod updates;
