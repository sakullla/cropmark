//! `xtask`：Cropmark 构建与发布任务（R16 / ADR-10）。
//!
//! 这是独立 package（`src-tauri/xtask/Cargo.toml`），不依赖主 crate 的
//! tauri/wry，因此 `cargo run -p xtask` 在未安装 WebKitGTK 的干净环境里也能
//! 完成版本与发布资产校验。实现位于同目录的 `mod.rs` 及子模块。

#[path = "mod.rs"]
mod xtask;

use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match xtask::run(args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("xtask: {error}");
            ExitCode::FAILURE
        }
    }
}
