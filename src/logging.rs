//! File logger.
//!
//! Logs are written to `~/.MacroMuse/Logs/Log_(dd-mm-yyyy)_(N).txt` where N is
//! the number of log files already created on the current date. A new file is
//! started automatically at midnight.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

struct LogInner {
    /// (year, month, day) the current file was created for.
    date: (i32, u32, u32),
    count: u32,
    file: Option<File>,
    /// Bytes written to the current file (for rotation).
    written: u64,
}

/// Start a new log file once the current one exceeds this size.
const MAX_LOG_BYTES: u64 = 5 * 1024 * 1024;

pub struct Logger {
    inner: Mutex<LogInner>,
}

static LOGGER: OnceLock<Logger> = OnceLock::new();

/// Verbose-logging switch (`--debug` flag or `debug=true` in settings.txt).
/// When off, `debug_log!` lines are skipped entirely.
static DEBUG: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Turn verbose logging on/off (call before `init()` for the CLI flag).
pub fn set_debug(on: bool) {
    DEBUG.store(on, std::sync::atomic::Ordering::SeqCst);
}

/// Whether verbose logging is enabled.
pub fn debug_enabled() -> bool {
    DEBUG.load(std::sync::atomic::Ordering::SeqCst)
}

/// Convert "days since the Unix epoch" to a civil (year, month, day).
/// Uses Howard Hinnant's `civil_from_days` algorithm.
fn civil_from_days(z: i64) -> (i32, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64; // [0, 146096]
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365; // [0, 399]
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32; // [1, 31]
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32; // [1, 12]
    ((y + if m <= 2 { 1 } else { 0 }) as i32, m, d)
}

/// Current local date as (year, month, day).
///
/// Note: the machine's UTC time zone is used; good enough for log file names.
fn today() -> (i32, u32, u32) {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    civil_from_days(secs.div_euclid(86_400))
}

fn date_string(d: (i32, u32, u32)) -> String {
    format!("{:02}-{:02}-{:04}", d.2, d.1, d.0) // dd-mm-yyyy
}

fn open_log_for(inner: &mut LogInner) {
    let dir = crate::paths::logs_dir();
    let _ = std::fs::create_dir_all(&dir);
    let prefix = format!("Log_{}_", date_string(inner.date));

    // Number of logs already created today -> next index.
    let mut max_n = 0u32;
    if let Ok(rd) = std::fs::read_dir(&dir) {
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if let Some(rest) = name.strip_prefix(&prefix) {
                if let Some(n) = rest.strip_suffix(".txt") {
                    if let Ok(n) = n.parse::<u32>() {
                        max_n = max_n.max(n);
                    }
                }
            }
        }
    }
    inner.count = max_n + 1;
    let path: PathBuf = dir.join(format!("{}{}.txt", prefix, inner.count));
    inner.file = OpenOptions::new().create(true).append(true).open(&path).ok();
    inner.written = 0;
    if inner.file.is_some() {
        let _ = writeln!(inner.file.as_mut().unwrap(), "===== MacroMuse log {} =====", date_string(inner.date));
    }
}

pub fn init() {
    let logger = Logger {
        inner: Mutex::new(LogInner {
            date: today(),
            count: 0,
            file: None,
            written: 0,
        }),
    };
    LOGGER.set(logger).ok();
    // Open the first file right away so the log exists even without messages.
    if let Some(l) = LOGGER.get() {
        let mut inner = l.inner.lock().unwrap_or_else(|p| p.into_inner());
        open_log_for(&mut inner);
    }
}

/// Write a rotation marker without recursing through log().
fn log_rotate_note(path: &std::path::Path) {
    if let Some(l) = LOGGER.get() {
        if let Ok(mut inner) = l.inner.try_lock() {
            if let Some(f) = inner.file.as_mut() {
                let _ = writeln!(
                    f,
                    "[rotate] log grew past {MAX_LOG_BYTES} bytes, continuing in {}",
                    path.display()
                );
            }
        }
    }
}

pub fn log(level: &str, msg: &str) {    if let Some(l) = LOGGER.get() {
        let mut inner = l.inner.lock().unwrap_or_else(|p| p.into_inner());
        let now = today();
        if now != inner.date {
            inner.date = now;
            open_log_for(&mut inner);
        }
        let stamp = std::time::SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| {
                let secs_of_day = d.as_secs() % 86_400;
                format!(
                    "{:02}:{:02}:{:02}",
                    secs_of_day / 3600,
                    (secs_of_day / 60) % 60,
                    secs_of_day % 60
                )
            })
            .unwrap_or_default();
        if let Some(f) = inner.file.as_mut() {
            let line = format!("[{stamp}] [{level}] {msg}\n");
            let _ = f.write_all(line.as_bytes());
            let _ = f.flush();
            inner.written += line.len() as u64;
            if inner.written > MAX_LOG_BYTES {
                // Rotate: start the next numbered file for this date.
                inner.count += 1;
                let dir = crate::paths::logs_dir();
                let path = dir.join(format!(
                    "Log_{}_{}.txt",
                    date_string(inner.date),
                    inner.count
                ));
                log_rotate_note(&path);
                inner.file = OpenOptions::new().create(true).append(true).open(&path).ok();
                inner.written = 0;
            }
        }
    }
}

#[macro_export]
macro_rules! log_info {
    ($($arg:tt)*) => { $crate::logging::log("INFO", &format!($($arg)*)) };
}

#[macro_export]
macro_rules! log_warn {
    ($($arg:tt)*) => { $crate::logging::log("WARN", &format!($($arg)*)) };
}

#[macro_export]
macro_rules! log_error {
    ($($arg:tt)*) => { $crate::logging::log("ERROR", &format!($($arg)*)) };
}

/// Detailed diagnostics for troubleshooting (window/tray lifecycle, signals,
/// autotest steps). Only written when debug logging is enabled.
#[macro_export]
macro_rules! debug_log {
    ($($arg:tt)*) => {
        if $crate::logging::debug_enabled() {
            $crate::logging::log("DEBUG", &format!($($arg)*));
        }
    };
}
