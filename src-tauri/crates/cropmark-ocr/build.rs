fn main() {
    match std::env::var("CARGO_CFG_TARGET_OS").as_deref() {
        Ok("windows") => stage_directml(),
        Ok("macos") => compile_macos_vision(),
        _ => {}
    }
}

fn compile_macos_vision() {
    println!("cargo:rustc-link-lib=framework=Vision");
    println!("cargo:rustc-link-lib=framework=CoreGraphics");
    println!("cargo:rustc-link-lib=framework=Foundation");
    println!("cargo:rerun-if-changed=src/macos_vision.m");
    cc::Build::new()
        .file("src/macos_vision.m")
        .flag("-fobjc-arc")
        .compile("cropmark_vision");
}

/// Cargo 1.100 的构建目录是 `target/<profile>/build/<package>/<hash>/out`。
/// 测试可执行文件在各自的 `out` 里，而 Windows 会先于 PATH 加载 exe 旁边的
/// `DirectML.dll`。这里把 ort 下载的 DLL 放到 profile 目录；测试启动前由
/// `windows/directml-runner.ps1` 再拷到 exe 旁边。
fn stage_directml() {
    let source = ensure_directml_dll();
    let profile = profile_dir_from(&std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap()));
    let staged = profile.join("DirectML.dll");
    place_dll(&source, &staged);
    for extra in ["deps", "examples"] {
        let directory = profile.join(extra);
        std::fs::create_dir_all(&directory).unwrap_or_else(|error| {
            panic!("failed to create {}: {error}", directory.display());
        });
        place_dll(&source, &directory.join("DirectML.dll"));
    }
    println!("cargo:rerun-if-changed={}", source.display());
}

/// 沿 `OUT_DIR` 向上定位 `build` 目录并取其父目录（`target/<triple?>/<profile>`），
/// 兼容 Cargo 1.100 前后所有目录布局且不硬编码包名。
fn profile_dir_from(out_dir: &std::path::Path) -> std::path::PathBuf {
    out_dir
        .ancestors()
        .find(|dir| dir.file_name().and_then(|name| name.to_str()) == Some("build"))
        .and_then(|build_dir| build_dir.parent())
        .expect("OUT_DIR should sit under target/<profile>/build")
        .to_path_buf()
}

/// ort-sys 2.0.0-rc.10、feature `none` 的 Windows 预编译包。
const ORT_WIN_TARGET: &str = "x86_64-pc-windows-msvc";
const ORT_WIN_URL: &str = "https://cdn.pyke.io/0/pyke:ort-rs/ms@1.22.0/x86_64-pc-windows-msvc.tgz";
const ORT_WIN_SHA256: &str = "540D19B3379FDA6FB8F7280D8C15EFDE20ED225A67A357A6DAE38C4300FE190D";

fn ensure_directml_dll() -> std::path::PathBuf {
    if let Some(dll) = directml_from_env().or_else(pinned_directml_dll) {
        return dll;
    }
    restore_pinned_ort_binaries();
    pinned_directml_dll()
        .or_else(find_cached_directml)
        .unwrap_or_else(|| {
            panic!(
                "DirectML.dll was not found. Looked in ORT_LIB_LOCATION, ORT_LIB_PATH, \
                 and %LOCALAPPDATA%\\ort.pyke.io\\dfbin. The pinned archive is {ORT_WIN_URL}."
            )
        })
}

fn pinned_hash_dir(local_app_data: &std::path::Path, target: &str) -> Option<std::path::PathBuf> {
    if target != ORT_WIN_TARGET {
        return None;
    }
    Some(
        local_app_data
            .join("ort.pyke.io")
            .join("dfbin")
            .join(target)
            .join(ORT_WIN_SHA256),
    )
}

fn pinned_directml_dll() -> Option<std::path::PathBuf> {
    let local = std::env::var_os("LOCALAPPDATA")?;
    let target = std::env::var("TARGET").ok()?;
    let lib_dir = pinned_hash_dir(std::path::Path::new(&local), &target)?
        .join("onnxruntime")
        .join("lib");
    let dll = lib_dir.join("DirectML.dll");
    if dll.is_file() && lib_dir.join("onnxruntime.lib").is_file() {
        Some(dll)
    } else {
        None
    }
}

fn restore_pinned_ort_binaries() {
    let Ok(target) = std::env::var("TARGET") else {
        return;
    };
    let Some(local) = std::env::var_os("LOCALAPPDATA") else {
        return;
    };
    let Some(hash_dir) = pinned_hash_dir(std::path::Path::new(&local), &target) else {
        return;
    };
    if std::env::var("CARGO_NET_OFFLINE").as_deref() == Ok("true") {
        panic!(
            "DirectML.dll is missing from {} and CARGO_NET_OFFLINE=true",
            hash_dir.display()
        );
    }
    if hash_dir.exists() {
        std::fs::remove_dir_all(&hash_dir).unwrap_or_else(|error| {
            panic!(
                "failed to remove incomplete ONNX Runtime cache {}: {error}",
                hash_dir.display()
            );
        });
    }
    let parent = hash_dir.parent().expect("ort cache parent");
    std::fs::create_dir_all(parent).unwrap_or_else(|error| {
        panic!("failed to create {}: {error}", parent.display());
    });
    let archive = parent.join(format!("cropmark-ort-{}.tgz", std::process::id()));
    let extract = parent.join(format!("cropmark-ort-extract-{}", std::process::id()));
    let _ = std::fs::remove_file(&archive);
    let _ = std::fs::remove_dir_all(&extract);
    println!(
        "cargo:warning=restoring ONNX Runtime Windows binaries into {}",
        hash_dir.display()
    );
    download_file(ORT_WIN_URL, &archive);
    let actual = file_sha256(&archive);
    if !actual.eq_ignore_ascii_case(ORT_WIN_SHA256) {
        panic!("ONNX Runtime archive hash {actual} does not match {ORT_WIN_SHA256}");
    }
    extract_tgz(&archive, &extract);
    std::fs::rename(&extract, &hash_dir).unwrap_or_else(|error| {
        panic!(
            "failed to move extracted ONNX Runtime into {}: {error}",
            hash_dir.display()
        );
    });
    let _ = std::fs::remove_file(&archive);
    let dll = hash_dir
        .join("onnxruntime")
        .join("lib")
        .join("DirectML.dll");
    let static_lib = hash_dir
        .join("onnxruntime")
        .join("lib")
        .join("onnxruntime.lib");
    if !dll.is_file() || !static_lib.is_file() {
        panic!(
            "ONNX Runtime archive did not contain {} and {}",
            dll.display(),
            static_lib.display()
        );
    }
}

fn download_file(url: &str, dest: &std::path::Path) {
    let status = std::process::Command::new("curl.exe")
        .args([
            "--proto",
            "=https",
            "--tlsv1.2",
            "--retry",
            "5",
            "--retry-connrefused",
            "--fail",
            "--location",
            "--silent",
            "--show-error",
            "--output",
        ])
        .arg(dest)
        .arg(url)
        .status()
        .unwrap_or_else(|error| panic!("curl.exe failed to start: {error}"));
    if !status.success() {
        panic!("failed to download {url}: curl exited {status}");
    }
}

fn file_sha256(path: &std::path::Path) -> String {
    let output = std::process::Command::new("certutil.exe")
        .args(["-hashfile"])
        .arg(path)
        .arg("SHA256")
        .output()
        .unwrap_or_else(|error| panic!("certutil.exe failed to start: {error}"));
    if !output.status.success() {
        panic!(
            "certutil.exe failed for {}: {}",
            path.display(),
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let text = String::from_utf8_lossy(&output.stdout);
    sha256_from_certutil_output(&text)
        .unwrap_or_else(|| panic!("certutil.exe returned no SHA256 for {}", path.display()))
}

fn sha256_from_certutil_output(text: &str) -> Option<String> {
    text.lines()
        .map(|line| {
            line.chars()
                .filter(|character| !character.is_whitespace())
                .collect::<String>()
        })
        .find(|line| {
            line.len() == 64 && line.chars().all(|character| character.is_ascii_hexdigit())
        })
}

fn extract_tgz(archive: &std::path::Path, dest: &std::path::Path) {
    std::fs::create_dir_all(dest).unwrap_or_else(|error| {
        panic!("failed to create {}: {error}", dest.display());
    });
    let status = std::process::Command::new("tar.exe")
        .arg("-xzf")
        .arg(archive)
        .arg("-C")
        .arg(dest)
        .status()
        .unwrap_or_else(|error| panic!("tar.exe failed to start: {error}"));
    if !status.success() {
        panic!(
            "failed to extract {}: tar exited {status}",
            archive.display()
        );
    }
}

fn directml_from_env() -> Option<std::path::PathBuf> {
    for variable in ["ORT_LIB_LOCATION", "ORT_LIB_PATH"] {
        if let Some(location) = std::env::var_os(variable) {
            let location = std::path::PathBuf::from(location);
            for candidate in [
                location.join("DirectML.dll"),
                location.join("lib").join("DirectML.dll"),
            ] {
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }
    None
}

fn find_cached_directml() -> Option<std::path::PathBuf> {
    let local = std::env::var_os("LOCALAPPDATA")?;
    let root = std::path::PathBuf::from(local)
        .join("ort.pyke.io")
        .join("dfbin");
    find_named_file(&root, "DirectML.dll", 6)
}

fn find_named_file(dir: &std::path::Path, name: &str, depth: usize) -> Option<std::path::PathBuf> {
    if depth == 0 || !dir.is_dir() {
        return None;
    }
    let entries = std::fs::read_dir(dir).ok()?;
    let mut subdirs = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_file() && path.file_name().and_then(|file| file.to_str()) == Some(name) {
            return Some(path);
        }
        if path.is_dir() {
            subdirs.push(path);
        }
    }
    for subdir in subdirs {
        if let Some(found) = find_named_file(&subdir, name, depth - 1) {
            return Some(found);
        }
    }
    None
}

fn place_dll(source: &std::path::Path, dest: &std::path::Path) {
    if let Ok(meta) = std::fs::symlink_metadata(dest) {
        if meta.file_type().is_symlink() {
            std::fs::remove_file(dest).unwrap_or_else(|error| {
                panic!("failed to replace {}: {error}", dest.display());
            });
        } else if meta.is_file()
            && std::fs::metadata(source)
                .map(|source_meta| source_meta.len() == meta.len())
                .unwrap_or(false)
        {
            return;
        }
    }
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent).unwrap_or_else(|error| {
            panic!("failed to create {}: {error}", parent.display());
        });
    }
    std::fs::copy(source, dest).unwrap_or_else(|error| {
        panic!(
            "failed to copy {} to {}: {error}",
            source.display(),
            dest.display()
        );
    });
}
