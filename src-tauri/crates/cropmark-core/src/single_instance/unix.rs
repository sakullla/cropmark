//! Unix(macOS/Linux)单实例:flock 锁文件 + Unix socket(ADR-1)。

use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::io::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use super::{LaunchHandler, SecondLaunch};

const WRITE_TIMEOUT: Duration = Duration::from_millis(1000);
const READ_TIMEOUT: Duration = Duration::from_millis(1000);
const ACCEPT_POLL: Duration = Duration::from_millis(50);

pub struct Primary {
    _lock: File,
    socket_path: PathBuf,
    stop: Arc<AtomicBool>,
}

impl Drop for Primary {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        let _ = std::fs::remove_file(&self.socket_path);
    }
}

pub fn acquire(_app_id: &str, handler: LaunchHandler) -> Result<super::Acquire, String> {
    let uid = unsafe { libc::getuid() };
    let directory = runtime_dir();
    std::fs::create_dir_all(&directory)
        .map_err(|error| format!("无法创建运行时目录 {}:{error}", directory.display()))?;
    let lock_path = directory.join(lock_file_name(uid));
    let socket_path = directory.join(socket_file_name(uid));

    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock_path)
        .map_err(|error| format!("无法打开实例锁 {}:{error}", lock_path.display()))?;
    let _ = std::fs::set_permissions(&lock_path, std::fs::Permissions::from_mode(0o600));

    let locked = unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if locked != 0 {
        let error = std::io::Error::last_os_error();
        if error.raw_os_error() == Some(libc::EWOULDBLOCK) {
            forward_launch(&socket_path);
            return Ok(super::Acquire::Forwarded);
        }
        return Err(format!("无法锁定实例文件 {}:{error}", lock_path.display()));
    }

    let _ = std::fs::remove_file(&socket_path);
    let listener = UnixListener::bind(&socket_path)
        .map_err(|error| format!("无法绑定实例套接字 {}:{error}", socket_path.display()))?;
    let stop = Arc::new(AtomicBool::new(false));
    listen(listener, Arc::clone(&stop), handler);

    Ok(super::Acquire::Primary(Primary {
        _lock: lock,
        socket_path,
        stop,
    }))
}

fn lock_file_name(uid: u32) -> String {
    format!("cropmark-{uid}.lock")
}

fn socket_file_name(uid: u32) -> String {
    format!("cropmark-{uid}.sock")
}

fn runtime_dir() -> PathBuf {
    pick_runtime_dir(non_empty_env("XDG_RUNTIME_DIR"), non_empty_env("TMPDIR"))
}

fn non_empty_env(name: &str) -> Option<PathBuf> {
    let value = std::env::var_os(name)?;
    if value.is_empty() {
        return None;
    }
    Some(PathBuf::from(value))
}

fn pick_runtime_dir(preferred: Option<PathBuf>, fallback: Option<PathBuf>) -> PathBuf {
    preferred
        .or(fallback)
        .unwrap_or_else(|| PathBuf::from("/tmp"))
}

fn listen(listener: UnixListener, stop: Arc<AtomicBool>, handler: LaunchHandler) {
    if listener.set_nonblocking(true).is_err() {
        return;
    }
    let _ = thread::Builder::new()
        .name("cropmark-single-instance".into())
        .spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, _)) => deliver(stream, &handler),
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(ACCEPT_POLL);
                    }
                    Err(_) => break,
                }
            }
        });
}

fn deliver(stream: UnixStream, handler: &LaunchHandler) {
    let _ = stream.set_read_timeout(Some(READ_TIMEOUT));
    let mut line = String::new();
    if BufReader::new(stream).read_line(&mut line).is_err() {
        return;
    }
    if let Some(launch) = SecondLaunch::from_bytes(line.trim().as_bytes()) {
        handler(launch);
    }
}

fn forward_launch(socket_path: &Path) {
    let payload = SecondLaunch::current().to_bytes();
    let Ok(mut stream) = UnixStream::connect(socket_path) else {
        return;
    };
    let _ = stream.set_write_timeout(Some(WRITE_TIMEOUT));
    let _ = stream.write_all(&payload);
    let _ = stream.write_all(b"\n");
    let _ = stream.flush();
}
