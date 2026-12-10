//! 与 Tauri 无关的系统集成实现（R6）。
//!
//! 托盘、Dock、热键、单实例、自启、日志与打开链接在迁移期同时服务
//! legacy Tauri 壳与 `cropmark-native`：
//! - [`menu`] 只描述菜单结构、菜单 id 与动作，不创建任何平台对象；
//! - [`opener`] 用系统默认程序打开 URL/目录，不经过 `tauri-plugin-opener`；
//! - `tray_linux` 在 Linux 上以 StatusNotifierItem（ksni）实现原生托盘，
//!   不需要 GTK 主循环；Windows/macOS 仍由 `tray.rs` 的 tray-icon 路径渲染。

pub mod menu;
pub mod opener;

#[cfg(target_os = "linux")]
pub mod tray_linux;
