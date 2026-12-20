//! Cropmark 桌面入口。
//!
//! 纯 Rust 原生应用：启动参数只用于调试/验收（打开指定窗口、无窗口常驻等），
//! 正式运行时由托盘常驻；不创建 WebView，也不读取前端资源。

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::process::ExitCode;

use cropmark_lib::ui::{self, NativeOptions};

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args
        .iter()
        .any(|argument| argument == "--help" || argument == "-h")
    {
        println!("{}", ui::USAGE);
        return ExitCode::SUCCESS;
    }

    if args.first().is_some_and(|arg| arg == "--render-ui") {
        return match ui::runtime::render_ui(&args[1..]) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("cropmark: {error}");
                ExitCode::FAILURE
            }
        };
    }

    let options = match NativeOptions::from_args(args) {
        Ok(options) => options,
        Err(error) => {
            eprintln!("cropmark: {error}\n\n{}", ui::USAGE);
            return ExitCode::FAILURE;
        }
    };

    match ui::run(options) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("cropmark: {error}");
            ExitCode::FAILURE
        }
    }
}
