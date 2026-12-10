//! Windows NSIS 安装包。

use std::path::{Path, PathBuf};
use std::process::Command;

use super::{Bundle, APP_NAME};
use crate::xtask::util;

/// OCR 的 DirectML 执行提供程序（`ort`）以静态导入依赖 `DirectML.dll`；
/// Windows 会先于 PATH 从 exe 同目录加载它。`build.rs` 已把 DLL 放到
/// `target/<profile>`，打包时必须一起安装，否则应用启动或 OCR 直接失败。
pub const DIRECTML_DLL: &str = "DirectML.dll";

/// 生成与旧发布同名（`Cropmark_<version>_x64-setup.exe`）的 NSIS 安装包。
pub(super) fn nsis(bundle: &Bundle) -> Result<PathBuf, String> {
    let script = bundle.src_tauri.join("windows").join("cropmark.nsi");
    if !script.is_file() {
        return Err(format!("缺少 NSIS 脚本：{}", script.display()));
    }
    let directml = directml_dll(&bundle.binary)?;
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
        .arg(format!("-DDIRECTML_DLL={}", directml.display()))
        .arg(format!("-DOUTFILE={}", output.display()))
        .arg(&script);
    util::run(&mut command, "makensis")?;
    if !util::is_nonempty_file(&output) {
        return Err(format!("NSIS 安装包没有生成：{}", output.display()));
    }
    Ok(output)
}

/// exe 相邻的 `DirectML.dll`；缺失时给出可执行的修复提示而不是生成坏安装包。
fn directml_dll(binary: &Path) -> Result<PathBuf, String> {
    let directory = binary.parent().ok_or_else(|| {
        format!(
            "无法从二进制路径推导目录：{}；请在构建机上运行 `cargo build --bin <binary>`",
            binary.display()
        )
    })?;
    let dll = directory.join(DIRECTML_DLL);
    if !util::is_nonempty_file(&dll) {
        return Err(format!(
            "缺少 {DIRECTML_DLL}：{}。build.rs 应把它放到 exe 同目录（ort 的 DirectML 包）；\
             检查 ORT_LIB_LOCATION/LOCALAPPDATA\\ort.pyke.io 后重新构建，避免发布无法启动或 OCR 失败的安装包",
            dll.display()
        ));
    }
    Ok(dll)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requires_directml_next_to_the_binary() {
        let dir = tempfile::tempdir().expect("temp dir");
        let binary = dir.path().join("cropmark-native.exe");
        std::fs::write(&binary, b"exe").expect("binary");

        let error = directml_dll(&binary).expect_err("missing dll");
        assert!(error.contains(DIRECTML_DLL), "{error}");
        assert!(error.contains("重新构建"), "{error}");

        std::fs::write(dir.path().join(DIRECTML_DLL), b"dll").expect("dll");
        assert_eq!(
            directml_dll(&binary).expect("dll"),
            dir.path().join(DIRECTML_DLL)
        );

        std::fs::write(dir.path().join(DIRECTML_DLL), b"").expect("empty dll");
        assert!(directml_dll(&binary).is_err(), "empty dll must fail");
    }
}
