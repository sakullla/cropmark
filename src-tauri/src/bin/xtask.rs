//! `xtask`：Cropmark 构建与发布任务（R16 / ADR-10）。
//!
//! 实现位于 `src-tauri/xtask/`，与 bin 一起编译/测试；这样 `cargo test` 能覆盖
//! 版本、资产、签名清单与打包模板，而入口本身保持最小。

#[path = "../../xtask/mod.rs"]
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
