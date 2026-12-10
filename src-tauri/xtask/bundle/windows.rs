//! Windows NSIS 安装包。

use std::path::PathBuf;
use std::process::Command;

use super::{Bundle, APP_NAME};
use crate::xtask::util;

/// 生成与旧发布同名（`Cropmark_<version>_x64-setup.exe`）的 NSIS 安装包。
pub(super) fn nsis(bundle: &Bundle) -> Result<PathBuf, String> {
    let script = bundle.src_tauri.join("windows").join("cropmark.nsi");
    if !script.is_file() {
        return Err(format!("缺少 NSIS 脚本：{}", script.display()));
    }
    let makensis = util::find_program(
        "MAKENSIS",
        "makensis",
        &[
            r"C:\Program Files (x86)\NSIS\makensis.exe",
            r"C:\Program Files\NSIS\makensis.exe",
        ],
    )
    .ok_or_else(|| {
        "找不到 makensis：安装 NSIS（Windows 可用 choco install nsis），或用环境变量 MAKENSIS 指定路径"
            .to_string()
    })?;

    let arch = bundle.arch("windows");
    let file_name = format!("{APP_NAME}_{}_{}-setup.exe", bundle.version, arch);
    let output = bundle.output("nsis", &file_name);
    if let Some(parent) = output.parent() {
        util::ensure_dir(parent)?;
    }
    util::remove_file(&output)?;

    // VIProductVersion 需要 4 段纯数字；预发布后缀不能出现在文件版本里。
    let numeric = format!(
        "{}.0",
        bundle.version.split(['-', '+']).next().unwrap_or("0.0.0")
    );
    let mut command = Command::new(makensis);
    command
        .arg("-NOCD")
        .arg(format!("-DAPP_VERSION={}", bundle.version))
        .arg(format!("-DAPP_VERSION_NUMERIC={numeric}"))
        .arg(format!("-DAPP_EXE={}", bundle.exe_name()))
        .arg(format!("-DARCH={arch}"))
        .arg(format!("-DBINARY={}", bundle.binary.display()))
        .arg(format!("-DICON={}", bundle.icon("icon.ico").display()))
        .arg(format!("-DMODELS_DIR={}", bundle.models_dir().display()))
        .arg(format!(
            "-DLICENSE_FILE={}",
            bundle.repo_root.join("LICENSE").display()
        ))
        .arg(format!("-DOUTFILE={}", output.display()))
        .arg(&script);
    util::run(&mut command, "makensis")?;
    if !util::is_nonempty_file(&output) {
        return Err(format!("NSIS 安装包没有生成：{}", output.display()));
    }
    Ok(output)
}
