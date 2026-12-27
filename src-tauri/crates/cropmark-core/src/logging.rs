//! 结构化日志与崩溃记录（R16）。

use std::fs::{self, OpenOptions};
use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

const LOG_FILE_NAME: &str = "cropmark.log";
const CRASH_FILE_NAME: &str = "crash.log";

/// 运行日志单文件上限。轮转后只保留一份归档，总量约两倍。
const MAX_LOG_BYTES: u64 = 1_048_576;
/// 崩溃记录上限。超限时丢掉旧内容，只保留还能写下的最新一条。
const MAX_CRASH_BYTES: u64 = 256 * 1024;
const MAX_PANIC_MESSAGE: usize = 512;

static CRASH_DIR: Mutex<Option<PathBuf>> = Mutex::new(None);
static PANIC_HOOK_INSTALLED: AtomicBool = AtomicBool::new(false);
static LOGGER_INSTALLED: AtomicBool = AtomicBool::new(false);
static LOG_FILE_ON: AtomicBool = AtomicBool::new(false);

/// 启动就绪时间点记录。托盘/热键/窗口初始化结束后调用一次。
pub fn startup_ready(started: std::time::Instant, tray_ready: bool) {
    if std::env::var_os("CROPMARK_STARTUP_TIMING").is_none() {
        return;
    }
    let elapsed_ms = started.elapsed().as_millis();
    let tray = if tray_ready { "ready" } else { "unavailable" };
    log::info!("startup ready tray={tray} elapsed_ms={elapsed_ms}");
    let epoch_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis());
    eprintln!("Cropmark: startup ready tray={tray} elapsed_ms={elapsed_ms} epoch_ms={epoch_ms}");
}

/// native 宿主：在任何窗口/热键初始化前安装日志与 panic hook。
pub fn install_native(log_dir: &Path) -> bool {
    let file = if ensure_writable_dir(log_dir) {
        set_crash_dir(Some(log_dir.to_path_buf()));
        Some(log_dir.to_path_buf())
    } else {
        set_crash_dir(None);
        None
    };
    install_panic_hook();
    install_logger(file.clone());
    let on = file.is_some();
    log::info!("logger file={}", if on { "on" } else { "off" });
    on
}

struct FileLogger {
    sink: Mutex<Option<LogSink>>,
    stdout: bool,
}

impl log::Log for FileLogger {
    fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
        metadata.level() <= max_level()
            && (metadata.level() <= log::Level::Info || metadata.target().starts_with("cropmark"))
    }

    fn log(&self, record: &log::Record<'_>) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let line = format!(
            "{} [{}] {}: {}\n",
            local_timestamp(),
            record.level(),
            record.target(),
            record.args()
        );
        if self.stdout {
            eprint!("{line}");
        }
        let sink = self
            .sink
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(sink) = sink.as_ref() {
            if let Err(error) = sink.write_line(&line) {
                let _ = error;
            }
        }
    }

    fn flush(&self) {
        if let Some(sink) = self
            .sink
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .as_ref()
        {
            let _ = sink.flush();
        }
    }
}

fn max_level() -> log::LevelFilter {
    if cfg!(debug_assertions) {
        log::LevelFilter::Debug
    } else {
        log::LevelFilter::Info
    }
}

fn install_logger(dir: Option<PathBuf>) -> bool {
    if LOGGER_INSTALLED.swap(true, Ordering::SeqCst) {
        return true;
    }
    let sink = dir.map(|dir| LogSink::new(dir.join(LOG_FILE_NAME), MAX_LOG_BYTES));
    LOG_FILE_ON.store(sink.is_some(), Ordering::SeqCst);
    let logger = FileLogger {
        sink: Mutex::new(sink),
        stdout: cfg!(debug_assertions),
    };
    match log::set_boxed_logger(Box::new(logger)) {
        Ok(()) => {
            log::set_max_level(max_level());
            true
        }
        Err(_) => false,
    }
}

struct LogSink {
    path: PathBuf,
    max_bytes: u64,
}

impl LogSink {
    fn new(path: PathBuf, max_bytes: u64) -> Self {
        Self { path, max_bytes }
    }

    fn write_line(&self, line: &str) -> std::io::Result<()> {
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent)?;
        }
        let len = fs::metadata(&self.path).map(|meta| meta.len()).unwrap_or(0);
        if len > 0 && len.saturating_add(line.len() as u64) > self.max_bytes {
            self.rotate()?;
        }
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)?;
        file.write_all(line.as_bytes())?;
        file.flush()
    }

    fn flush(&self) -> std::io::Result<()> {
        let file = OpenOptions::new().read(true).write(true).open(&self.path);
        match file {
            Ok(mut file) => file.flush(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
        }
    }

    fn rotate(&self) -> std::io::Result<()> {
        let Some(file_name) = self.path.file_name() else {
            return Ok(());
        };
        let backup = self
            .path
            .with_file_name(format!("{}.1", file_name.to_string_lossy()));
        match fs::remove_file(&backup) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        match fs::rename(&self.path, &backup) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
        }
    }
}

fn set_crash_dir(dir: Option<PathBuf>) {
    *CRASH_DIR
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = dir;
}

fn crash_dir() -> Option<PathBuf> {
    CRASH_DIR
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
}

fn install_panic_hook() {
    if PANIC_HOOK_INSTALLED.swap(true, Ordering::SeqCst) {
        return;
    }
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        record_panic(info.location(), info.payload());
        previous(info);
    }));
}

fn record_panic(location: Option<&std::panic::Location<'_>>, payload: &(dyn std::any::Any + Send)) {
    let Some(dir) = crash_dir() else {
        return;
    };
    let place = location
        .map(|location| format!("{}:{}", location.file(), location.line()))
        .unwrap_or_else(|| "unknown".to_string());
    let line = format_crash_line(&local_timestamp(), &place, &payload_text(payload));
    let _ = append_crash_record(&dir, &line, MAX_CRASH_BYTES);
}

fn payload_text(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(message) = payload.downcast_ref::<&str>() {
        (*message).to_string()
    } else if let Some(message) = payload.downcast_ref::<String>() {
        message.clone()
    } else {
        "panic".to_string()
    }
}

fn format_crash_line(timestamp: &str, location: &str, message: &str) -> String {
    let message = flatten_message(message);
    format!("{timestamp} [ERROR] panic at {location}: {message}")
}

fn flatten_message(message: &str) -> String {
    message
        .chars()
        .filter(|ch| *ch != '\n' && *ch != '\r')
        .take(MAX_PANIC_MESSAGE)
        .collect()
}

fn append_crash_record(dir: &Path, record: &str, max_bytes: u64) -> std::io::Result<()> {
    if max_bytes == 0 {
        return Ok(());
    }
    fs::create_dir_all(dir)?;
    let line = bounded_line(record, max_bytes);
    let path = dir.join(CRASH_FILE_NAME);
    let mut file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&path)?;
    let len = file.metadata()?.len();
    let add = line.len() as u64;
    if len > 0 && len.saturating_add(add) > max_bytes {
        file.set_len(0)?;
    }
    file.seek(SeekFrom::End(0))?;
    file.write_all(line.as_bytes())?;
    file.flush()?;
    file.sync_all()?;
    Ok(())
}

fn bounded_line(record: &str, max_bytes: u64) -> String {
    let max = usize::try_from(max_bytes).unwrap_or(usize::MAX);
    let body_max = max.saturating_sub(1);
    let mut text = flatten_message(record);
    if text.len() > body_max {
        let mut end = body_max;
        while end > 0 && !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
    }
    text.push('\n');
    text
}

fn ensure_writable_dir(dir: &Path) -> bool {
    fs::create_dir_all(dir).is_ok() && dir_is_writable(dir)
}

fn dir_is_writable(dir: &Path) -> bool {
    let probe = dir.join(".cropmark-write-probe");
    match fs::write(&probe, b"ok") {
        Ok(()) => {
            let _ = fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

#[cfg(windows)]
fn local_timestamp() -> String {
    use windows::Win32::System::SystemInformation::GetLocalTime;
    let now = unsafe { GetLocalTime() };
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        now.wYear, now.wMonth, now.wDay, now.wHour, now.wMinute, now.wSecond
    )
}

#[cfg(not(windows))]
fn local_timestamp() -> String {
    unsafe {
        let now = libc::time(std::ptr::null_mut());
        let mut broken = std::mem::zeroed();
        if libc::localtime_r(&now, &mut broken).is_null() {
            return "0000-00-00 00:00:00".to_string();
        }
        format!(
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
            broken.tm_year + 1900,
            broken.tm_mon + 1,
            broken.tm_mday,
            broken.tm_hour,
            broken.tm_min,
            broken.tm_sec
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::events::{AppEvent, EventBus};
    use crate::paths::{AppPaths, APP_IDENTIFIER};

    #[test]
    fn paths_log_rotation_crash_bounds_and_event_bus() {
        let dir = tempfile::tempdir().expect("temp dir");
        let paths = AppPaths::from_roots(
            &dir.path().join("cfg"),
            &dir.path().join("data"),
            &dir.path().join("logs"),
        );
        assert!(paths.settings_file().ends_with(format!("{APP_IDENTIFIER}/settings.json")));
        assert!(paths.history_dir().ends_with(format!("{APP_IDENTIFIER}/history")));
        assert!(paths.pins_dir().ends_with(format!("{APP_IDENTIFIER}/pins")));

        let log_path = paths.log_dir.join(LOG_FILE_NAME);
        let sink = LogSink::new(log_path.clone(), 40);
        sink.write_line("first line 0123456789\n").unwrap();
        sink.write_line("second line 0123456789\n").unwrap();
        let backup = paths.log_dir.join(format!("{LOG_FILE_NAME}.1"));
        assert!(backup.is_file(), "rotation must create .1 archive");
        assert!(fs::read_to_string(&log_path).unwrap().contains("second line"));

        append_crash_record(&paths.log_dir, "boom-one\nline2", 48).unwrap();
        append_crash_record(&paths.log_dir, "boom-two-exceeds-limit-truncating-old", 48).unwrap();
        let crash = fs::read_to_string(paths.log_dir.join(CRASH_FILE_NAME)).unwrap();
        assert!(crash.len() <= 48);
        assert!(crash.contains("boom-two"));

        let bus = EventBus::new();
        let rx1 = bus.subscribe();
        let rx2 = bus.subscribe();
        bus.emit(AppEvent::OpenSettings);
        assert_eq!(rx1.recv().unwrap(), AppEvent::OpenSettings);
        assert_eq!(rx2.recv().unwrap(), AppEvent::OpenSettings);
        drop(rx2);
        bus.emit(AppEvent::Quit);
        assert_eq!(bus.subscriber_count(), 1);
    }
}
