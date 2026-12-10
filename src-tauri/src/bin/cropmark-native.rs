//! Cropmark 纯 Rust 原生入口。
//!
//! 迁移期与旧 Tauri 二进制并存：本二进制只使用 `cropmark_lib::ui`，不链接
//! WebView 窗口；旧壳继续用于逐视图手工对照，最终由 cutover 任务切换默认入口。

use std::process::ExitCode;

use cropmark_lib::ui::{self, NativeOptions};

fn main() -> ExitCode {
    run()
}

fn run() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args
        .iter()
        .any(|argument| argument == "--help" || argument == "-h")
    {
        println!("{}", ui::USAGE);
        return ExitCode::SUCCESS;
    }

    let options = match NativeOptions::from_args(args) {
        Ok(options) => options,
        Err(error) => {
            eprintln!("cropmark-native: {error}\n\n{}", ui::USAGE);
            return ExitCode::FAILURE;
        }
    };

    match ui::run(options) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("cropmark-native: {error}");
            ExitCode::FAILURE
        }
    }
}
