//! 发布构建的路径脱敏（与 `src-tauri/.cargo/config.toml` 的意图一致）。
//!
//! 旧脚本只导出 `CROPMARK_REMAP_*` 并依赖 config 的 `${VAR:default}` 插值；
//! 当前 Cargo 不会展开 `[build] rustflags` 里的这种占位符，于是它把字面量传给
//! rustc，实际没有脱敏。xtask 自己启动 cargo，直接把完整参数写进
//! `CARGO_ENCODED_RUSTFLAGS`（0x1F 分隔，路径含空格也安全），发布产物不会
//! 再带构建机绝对路径。
//!
//! `rustc` 保留最后匹配的 `--remap-path-prefix`，顺序固定为
//! verbatim → alt → plain。

use std::path::Path;

const UNSET: &str = "CROPMARK_REMAP_UNSET";
const SEPARATOR: char = '\u{1f}';

/// 需要注入 cargo 子进程的 `(变量, 值)`；`windows` 控制 Windows 专属前缀。
pub fn release_env(
    root: &Path,
    home: &Path,
    cargo_home: &Path,
    rustup_home: &Path,
    windows: bool,
) -> Vec<(String, String)> {
    let mut vars = Vec::new();
    let mut prefixes = Vec::new();
    for (prefix, target, path) in [
        ("CROPMARK_REMAP_HOME", "/home", home),
        ("CROPMARK_REMAP_RUSTUP_HOME", "/rustup", rustup_home),
        ("CROPMARK_REMAP_CARGO_HOME", "/cargo", cargo_home),
        ("CROPMARK_REMAP_REPO", "/cropmark", root),
    ] {
        let native = path.to_string_lossy().into_owned();
        let verbatim = if windows {
            match native.strip_prefix(r"\\?\") {
                Some(stripped) => format!(r"\\?\{stripped}"),
                None if native.len() > 2 && native.as_bytes()[1] == b':' => {
                    format!(r"\\?\{native}")
                }
                None => UNSET.to_string(),
            }
        } else {
            UNSET.to_string()
        };
        let alt = native.replace('\\', "/");
        // 环境变量仍导出：`.cargo/config.toml` 的占位符保持可读，也方便排查。
        vars.push((format!("{prefix}_VERBATIM"), verbatim.clone()));
        vars.push((format!("{prefix}_ALT"), alt.clone()));
        vars.push((prefix.to_string(), native.clone()));
        prefixes.push((verbatim, alt, native, target));
    }

    let mut flags = vec!["--remap-path-scope=all".to_string()];
    for (verbatim, alt, native, target) in prefixes {
        flags.push(format!("--remap-path-prefix={verbatim}={target}"));
        flags.push(format!("--remap-path-prefix={alt}={target}"));
        flags.push(format!("--remap-path-prefix={native}={target}"));
    }
    if windows {
        // MSVC 的 PDB 替代路径；与旧 scripts/build-windows.ps1 一致。
        flags.push("-Clink-arg=/PDBALTPATH:%_PDB%".to_string());
    }
    vars.push((
        "CARGO_ENCODED_RUSTFLAGS".to_string(),
        flags.join(&SEPARATOR.to_string()),
    ));
    vars
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn env(windows: bool) -> Vec<(String, String)> {
        release_env(
            &PathBuf::from("/work/cropmark"),
            &PathBuf::from("/home/user"),
            &PathBuf::from("/home/user/.cargo"),
            &PathBuf::from("/home/user/.rustup"),
            windows,
        )
    }

    fn encoded(vars: &[(String, String)]) -> Vec<String> {
        vars.iter()
            .find(|(name, _)| name == "CARGO_ENCODED_RUSTFLAGS")
            .map(|(_, value)| value.split(SEPARATOR).map(str::to_string).collect())
            .expect("encoded flags")
    }

    #[test]
    fn unix_remap_sets_three_variants_per_prefix() {
        let vars = env(false);
        assert!(vars.contains(&(
            "CROPMARK_REMAP_REPO".to_string(),
            "/work/cropmark".to_string()
        )));
        assert!(vars.contains(&(
            "CROPMARK_REMAP_REPO_ALT".to_string(),
            "/work/cropmark".to_string()
        )));
        assert!(vars.contains(&(
            "CROPMARK_REMAP_REPO_VERBATIM".to_string(),
            UNSET.to_string()
        )));
    }

    #[test]
    fn encoded_flags_remap_every_prefix() {
        let flags = encoded(&env(false));
        assert_eq!(flags[0], "--remap-path-scope=all");
        for target in ["/home", "/rustup", "/cargo", "/cropmark"] {
            assert!(
                flags
                    .iter()
                    .any(|flag| flag.ends_with(&format!("={target}"))),
                "missing remap for {target}: {flags:?}"
            );
        }
        assert!(flags.contains(&"--remap-path-prefix=/work/cropmark=/cropmark".to_string()));
        assert!(!flags.iter().any(|flag| flag.contains("PDBALTPATH")));
    }

    #[test]
    fn windows_remap_adds_verbatim_and_pdb_alt_path() {
        let vars = release_env(
            &PathBuf::from(r"C:\work\cropmark"),
            &PathBuf::from(r"C:\Users\runneradmin"),
            &PathBuf::from(r"C:\Users\runneradmin\.cargo"),
            &PathBuf::from(r"C:\Users\runneradmin\.rustup"),
            true,
        );
        assert!(vars.contains(&(
            "CROPMARK_REMAP_REPO_VERBATIM".to_string(),
            r"\\?\C:\work\cropmark".to_string()
        )));
        assert!(vars.contains(&(
            "CROPMARK_REMAP_REPO_ALT".to_string(),
            "C:/work/cropmark".to_string()
        )));
        let flags = encoded(&vars);
        assert!(flags
            .iter()
            .any(|flag| flag.contains(r"\\?\C:\work\cropmark") && flag.ends_with("=/cropmark")));
        assert_eq!(
            flags.last().map(String::as_str),
            Some("-Clink-arg=/PDBALTPATH:%_PDB%")
        );
    }

    #[test]
    fn remap_order_matches_rustc_last_match_wins() {
        let flags = encoded(&env(false));
        let repo_alt = flags
            .iter()
            .position(|flag| flag == "--remap-path-prefix=/work/cropmark=/cropmark")
            .expect("repo plain");
        let verbatim = flags
            .iter()
            .position(|flag| flag.contains(UNSET))
            .expect("verbatim");
        assert!(verbatim < repo_alt, "specific prefixes must come last");
    }
}
