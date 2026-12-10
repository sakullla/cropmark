//! xtask 共用的小工具：文件操作、进程调用与工具查找。

use std::path::{Path, PathBuf};
use std::process::Command;

pub fn read_to_string(path: &Path) -> Result<String, String> {
    std::fs::read_to_string(path).map_err(|error| format!("读取 {} 失败: {error}", path.display()))
}

pub fn read_bytes(path: &Path) -> Result<Vec<u8>, String> {
    std::fs::read(path).map_err(|error| format!("读取 {} 失败: {error}", path.display()))
}

pub fn write(path: &Path, contents: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        ensure_dir(parent)?;
    }
    std::fs::write(path, contents).map_err(|error| format!("写入 {} 失败: {error}", path.display()))
}

pub fn ensure_dir(path: &Path) -> Result<(), String> {
    std::fs::create_dir_all(path)
        .map_err(|error| format!("创建目录 {} 失败: {error}", path.display()))
}

pub fn remove_dir(path: &Path) -> Result<(), String> {
    match std::fs::remove_dir_all(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!("删除目录 {} 失败: {error}", path.display())),
    }
}

pub fn remove_file(path: &Path) -> Result<(), String> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!("删除文件 {} 失败: {error}", path.display())),
    }
}

pub fn copy_file(from: &Path, to: &Path) -> Result<(), String> {
    if let Some(parent) = to.parent() {
        ensure_dir(parent)?;
    }
    std::fs::copy(from, to)
        .map_err(|error| format!("复制 {} -> {} 失败: {error}", from.display(), to.display()))?;
    Ok(())
}

/// 递归复制目录，保留文件权限（可执行位）。
pub fn copy_dir(from: &Path, to: &Path) -> Result<(), String> {
    ensure_dir(to)?;
    let entries = std::fs::read_dir(from)
        .map_err(|error| format!("读取 {} 失败: {error}", from.display()))?;
    for entry in entries {
        let entry = entry.map_err(|error| format!("读取 {} 失败: {error}", from.display()))?;
        let source = entry.path();
        let target = to.join(entry.file_name());
        let file_type = entry
            .file_type()
            .map_err(|error| format!("读取 {} 失败: {error}", source.display()))?;
        if file_type.is_dir() {
            copy_dir(&source, &target)?;
        } else if file_type.is_symlink() {
            copy_symlink(&source, &target)?;
        } else {
            copy_file(&source, &target)?;
        }
    }
    Ok(())
}

#[cfg(unix)]
fn copy_symlink(from: &Path, to: &Path) -> Result<(), String> {
    let target = std::fs::read_link(from)
        .map_err(|error| format!("读取符号链接 {} 失败: {error}", from.display()))?;
    remove_file(to)?;
    std::os::unix::fs::symlink(target, to)
        .map_err(|error| format!("创建符号链接 {} 失败: {error}", to.display()))
}

#[cfg(not(unix))]
fn copy_symlink(from: &Path, to: &Path) -> Result<(), String> {
    // Windows 安装包里没有需要保留的符号链接，直接复制目标内容。
    match std::fs::canonicalize(from) {
        Ok(real) => copy_file(&real, to),
        Err(_) => copy_file(from, to),
    }
}

pub fn file_size(path: &Path) -> Option<u64> {
    std::fs::metadata(path).ok().map(|metadata| metadata.len())
}

pub fn is_nonempty_file(path: &Path) -> bool {
    file_size(path).is_some_and(|size| size > 0)
}

#[cfg(unix)]
pub fn make_executable(path: &Path) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    let mut permissions = std::fs::metadata(path)
        .map_err(|error| format!("读取 {} 权限失败: {error}", path.display()))?
        .permissions();
    permissions.set_mode(permissions.mode() | 0o755);
    std::fs::set_permissions(path, permissions)
        .map_err(|error| format!("设置 {} 权限失败: {error}", path.display()))
}

#[cfg(not(unix))]
pub fn make_executable(_path: &Path) -> Result<(), String> {
    Ok(())
}

/// 运行命令并带上完整输出；失败时把 stdout/stderr 一起报给用户。
pub fn run(command: &mut Command, what: &str) -> Result<(), String> {
    let output = command
        .output()
        .map_err(|error| format!("运行 {what} 失败: {error}"))?;
    if output.status.success() {
        return Ok(());
    }
    Err(format!(
        "{what} 失败（{}）\nstdout:\n{}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout).trim_end(),
        String::from_utf8_lossy(&output.stderr).trim_end()
    ))
}

/// 在 PATH 与候选路径中查找平台工具；环境变量可显式覆盖。
pub fn find_program(env_var: &str, name: &str, fallbacks: &[&str]) -> Option<PathBuf> {
    if let Some(value) = std::env::var_os(env_var) {
        if !value.is_empty() {
            return Some(PathBuf::from(value));
        }
    }
    let names: Vec<String> = if cfg!(windows) {
        vec![format!("{name}.exe"), name.to_string()]
    } else {
        vec![name.to_string()]
    };
    if let Some(path) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path) {
            for candidate in &names {
                let path = dir.join(candidate);
                if path.is_file() {
                    return Some(path);
                }
            }
        }
    }
    for candidate in fallbacks {
        let path = PathBuf::from(candidate);
        if path.is_file() {
            return Some(path);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copy_dir_preserves_nested_files() {
        let dir = tempfile::tempdir().expect("temp dir");
        let from = dir.path().join("from");
        ensure_dir(&from.join("nested")).expect("dirs");
        write(&from.join("a.txt"), b"a").expect("write a");
        write(&from.join("nested/b.txt"), b"b").expect("write b");
        let to = dir.path().join("to");
        copy_dir(&from, &to).expect("copy");
        assert_eq!(read_to_string(&to.join("a.txt")).expect("read"), "a");
        assert_eq!(read_bytes(&to.join("nested/b.txt")).expect("read"), b"b");
    }

    #[test]
    fn find_program_uses_fallback_paths() {
        let dir = tempfile::tempdir().expect("temp dir");
        let tool = dir.path().join("fake-tool");
        write(&tool, b"#!/bin/sh\n").expect("write");
        let tool = tool.to_str().expect("utf-8 path");
        let found = find_program(
            "CROPMARK_XTASK_TEST_TOOL_UNSET",
            "definitely-not-a-real-tool",
            &[tool],
        );
        assert_eq!(found.as_deref(), Some(Path::new(tool)));
    }

    #[test]
    fn remove_dir_tolerates_missing_path() {
        let dir = tempfile::tempdir().expect("temp dir");
        remove_dir(&dir.path().join("missing")).expect("remove");
    }
}
