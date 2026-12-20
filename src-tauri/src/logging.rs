//! 结构化日志与崩溃记录（R16）。
//!
//! 自定义 [`log::Log`] 目标写平台日志目录，
//! 调试构建同时写标准输出，级别为 Debug；发布构建只写文件且级别为 Info。
//! 文件超过 [`MAX_LOG_BYTES`] 后轮转为 `<name>.1`，只保留上一份归档。
//! 目录不可写时不挂文件目标，启动与采集继续。
//!
//! 崩溃记录不走日志门面（panic 时门面锁可能已被占用），同步追加
//! `<log_dir>/crash.log`，超限则截断后再写。内容只有时间、级别、位置和消息。
//!
//! [`crate::ui::runtime::run`] 启动时调 [`install_native`]：安装 panic hook，
//! 并复用同一轮转/崩溃格式。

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
///
/// 与 0.3.48 的 `CROPMARK_STARTUP_TIMING` 门控日志保持同一行格式：
/// `elapsed_ms` 从 [`crate::ui::runtime::run`] 入口起算，`epoch_ms` 为就绪时刻
/// 的 Unix 毫秒，便于同一台机器上对比迁移前后冷启动。未设置环境变量时同时
/// 跳过文件日志与 stderr，保持与 0.3.48 相同的“默认零输出”行为。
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
///
/// 返回是否成功挂上文件目标；目录不可写时仍安装 stdout（调试构建）日志，
/// 不阻断启动。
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
                // 日志失败不能递归写日志；丢弃即可。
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

/// 有界日志文件。每次写入前检查大小，超过上限时把当前文件改名为 `.1`。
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

/// 追加一条崩溃记录。超限时先把文件截成空，再写最新一条；单条仍超限则截断正文。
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

    fn temp_case(name: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_nanos())
            .unwrap_or(0);
        std::env::temp_dir().join(format!(
            "cropmark-log-{}-{}-{name}",
            std::process::id(),
            nanos
        ))
    }

    #[test]
    fn crash_record_writes_time_level_and_location() {
        let dir = temp_case("write");
        let line = format_crash_line(
            "2026-01-02 03:04:05",
            "src/logging.rs:42",
            "cropmark debug panic probe",
        );
        append_crash_record(&dir, &line, 4096).unwrap();
        let text = fs::read_to_string(dir.join(CRASH_FILE_NAME)).unwrap();
        assert!(text.contains("2026-01-02 03:04:05"));
        assert!(text.contains("[ERROR]"));
        assert!(text.contains("src/logging.rs:42"));
        assert!(text.contains("cropmark debug panic probe"));
        assert!(!text.contains("iVBORw0KGgo"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn crash_record_truncates_when_the_next_line_would_exceed_the_limit() {
        let dir = temp_case("truncate");
        let max = 80u64;
        append_crash_record(&dir, &"A".repeat(50), max).unwrap();
        append_crash_record(&dir, &"B".repeat(50), max).unwrap();
        let bytes = fs::read(dir.join(CRASH_FILE_NAME)).unwrap();
        let text = String::from_utf8(bytes.clone()).unwrap();
        assert!(bytes.len() as u64 <= max);
        assert!(text.contains('B'));
        assert!(!text.contains('A'));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn crash_record_truncates_a_single_oversized_line_on_a_char_boundary() {
        let dir = temp_case("utf8");
        let record = format!("HEAD{}", "测".repeat(40));
        append_crash_record(&dir, &record, 16).unwrap();
        let text = fs::read_to_string(dir.join(CRASH_FILE_NAME)).unwrap();
        assert!(text.len() <= 16);
        assert!(text.ends_with('\n'));
        assert!(text.chars().filter(|ch| *ch == '测').count() < 40);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn crash_record_unwritable_directory_returns_error_without_panicking() {
        let blocker = temp_case("blocker");
        fs::write(&blocker, b"x").unwrap();
        let error = append_crash_record(&blocker, "panic at src/logging.rs:1: probe", 128);
        assert!(error.is_err());
        let message: &str = "ignored";
        record_panic(None, &message);
        let _ = fs::remove_file(&blocker);
    }

    #[test]
    fn panic_message_flattens_newlines_and_caps_length() {
        let message = flatten_message(&format!("alpha\nbeta\r{}", "x".repeat(MAX_PANIC_MESSAGE)));
        assert!(!message.contains('\n'));
        assert!(!message.contains('\r'));
        assert!(message.starts_with("alphabeta"));
        assert!(message.len() <= MAX_PANIC_MESSAGE);
    }

    #[test]
    fn log_sink_rotates_and_keeps_one_archive() {
        let dir = temp_case("rotate");
        let sink = LogSink::new(dir.join(LOG_FILE_NAME), 30);
        sink.write_line("first record\n").unwrap();
        sink.write_line("second record\n").unwrap();
        sink.write_line("third record\n").unwrap();
        let current = fs::read_to_string(dir.join(LOG_FILE_NAME)).unwrap();
        assert!(current.contains("third record"));
        assert!(!current.contains("first record"));
        let archive = fs::read_to_string(dir.join(format!("{LOG_FILE_NAME}.1"))).unwrap();
        assert!(archive.contains("second record"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn log_sink_uses_the_documented_file_name() {
        assert_eq!(LOG_FILE_NAME, "cropmark.log");
        assert_eq!(CRASH_FILE_NAME, "crash.log");
    }
}
