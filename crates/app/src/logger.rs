//! File logger at `%APPDATA%\Stinkshot\stinkshot.log` (`logger::path`, profile-aware), rotated to `stinkshot.log.1` at 5 MB.
//! In debug builds with a console, warnings and errors are mirrored to stderr.
//!
//! Detailed Logging (Settings > About) raises the level to debug until a set time
//! (`set_detailed_until`). Records above the base level are dropped by the logger itself once
//! that time has passed, so it switches itself off even if the app never repaints.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};

use log::{LevelFilter, Log, Metadata, Record};

const MAX_BYTES: u64 = 5 * 1024 * 1024;

/// How long Detailed Logging stays on after it is turned on.
pub const DETAILED_HOURS: i64 = 24;

/// The level without Detailed Logging (`LevelFilter as usize`): info, or what
/// `STINKSHOT_LOG` asked for.
static BASE_LEVEL: AtomicUsize = AtomicUsize::new(LevelFilter::Info as usize);
/// Unix seconds until which Detailed Logging is on; 0 when off.
static DETAILED_UNTIL: AtomicI64 = AtomicI64::new(0);

fn base_level() -> LevelFilter {
    match BASE_LEVEL.load(Ordering::Relaxed) {
        0 => LevelFilter::Off,
        1 => LevelFilter::Error,
        2 => LevelFilter::Warn,
        3 => LevelFilter::Info,
        4 => LevelFilter::Debug,
        _ => LevelFilter::Trace,
    }
}

/// Whether Detailed Logging set to end at `until` (unix seconds) is on at `now`.
pub fn detailed_active(until: Option<i64>, now: i64) -> bool {
    until.is_some_and(|u| now < u)
}

pub fn now_unix() -> i64 {
    chrono::Utc::now().timestamp()
}

/// Turn Detailed Logging on until `until` (unix seconds), or off with None or a past time.
pub fn set_detailed_until(until: Option<i64>) {
    let on = detailed_active(until, now_unix());
    DETAILED_UNTIL.store(if on { until.unwrap_or(0) } else { 0 }, Ordering::Relaxed);
    let base = base_level();
    log::set_max_level(if on {
        base.max(LevelFilter::Debug)
    } else {
        base
    });
}

/// Whether a record at `level` is written: always up to the base level, debug only while
/// Detailed Logging is on (`until` in unix seconds, 0 = off).
fn passes(level: log::Level, base: LevelFilter, until: i64, now: i64) -> bool {
    level <= base || (until != 0 && now < until && level <= log::Level::Debug)
}

/// Only the long-running instance rotates (`allow_rotation`). A short-lived process
/// (`stinkshot quit`, a forwarded command, a headless capture) renaming the file would leave
/// the running instance writing into `stinkshot.log.1` through its open handle.
static ROTATE: AtomicBool = AtomicBool::new(false);

/// Call once this process is the instance that owns the profile.
pub fn allow_rotation() {
    ROTATE.store(true, Ordering::Relaxed);
}

/// Whether a log of `written` bytes is due for rotation by this process.
fn rotation_due(written: u64, owner: bool) -> bool {
    owner && written >= MAX_BYTES
}

struct FileLogger {
    file: Mutex<File>,
    path: PathBuf,
    written: Mutex<u64>,
    /// The profile folder, written as `~` so a shared log does not name the account.
    home: Option<String>,
}

impl FileLogger {
    fn rotate_if_needed(&self, file: &mut File, written: &mut u64) {
        if !rotation_due(*written, ROTATE.load(Ordering::Relaxed)) {
            return;
        }
        let old = self.path.with_extension("log.1");
        let _ = std::fs::remove_file(&old);
        // Windows cannot rename an open file; reopen after the rename via a fresh handle.
        let _ = file.flush();
        if std::fs::rename(&self.path, &old).is_ok()
            && let Ok(f) = OpenOptions::new()
                .create(true)
                .append(true)
                .open(&self.path)
        {
            *file = f;
            *written = 0;
        }
    }
}

impl Log for FileLogger {
    fn enabled(&self, metadata: &Metadata) -> bool {
        let t = metadata.target();
        let noisy = t.starts_with("wgpu")
            || t.starts_with("naga")
            || t.starts_with("winit")
            || t.starts_with("egui")
            || t.starts_with("eframe");
        if noisy {
            metadata.level() <= log::Level::Warn
        } else {
            true
        }
    }

    fn log(&self, record: &Record) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let until = DETAILED_UNTIL.load(Ordering::Relaxed);
        if record.level() > base_level() && !passes(record.level(), base_level(), until, now_unix())
        {
            return;
        }
        let line = format!(
            "{} {:<5} {} - {}\n",
            chrono::Local::now().format("%Y-%m-%d %H:%M:%S%.3f"),
            record.level(),
            record.target(),
            record.args()
        );
        let line = match &self.home {
            Some(h) => line.replace(h.as_str(), "~"),
            None => line,
        };
        if cfg!(debug_assertions) && record.level() <= log::Level::Warn {
            eprint!("{line}");
        }
        if let (Ok(mut file), Ok(mut written)) = (self.file.lock(), self.written.lock()) {
            if file.write_all(line.as_bytes()).is_ok() {
                *written += line.len() as u64;
            }
            self.rotate_if_needed(&mut file, &mut written);
        }
    }

    fn flush(&self) {
        if let Ok(mut f) = self.file.lock() {
            let _ = f.flush();
        }
    }
}

/// The log file of the current profile (Settings > About > Open Log).
pub fn path() -> PathBuf {
    stinkshot_core::config::Config::dir().join("stinkshot.log")
}

/// Install the logger and a panic hook that records panics. Safe to call once; failures
/// (read-only profile, ...) leave logging disabled rather than aborting the app.
pub fn init() {
    let dir = stinkshot_core::config::Config::dir();
    if let Err(e) = std::fs::create_dir_all(&dir) {
        eprintln!("stinkshot: cannot create {}: {e}", dir.display());
        return;
    }
    let path = path();
    let written = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
    let file = match OpenOptions::new().create(true).append(true).open(&path) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("stinkshot: cannot open {}: {e}", path.display());
            return;
        }
    };
    let logger = FileLogger {
        file: Mutex::new(file),
        path,
        written: Mutex::new(written),
        home: std::env::var("USERPROFILE").ok().filter(|h| h.len() > 3),
    };
    if log::set_boxed_logger(Box::new(logger)).is_ok() {
        // `STINKSHOT_LOG=debug|trace` raises the level of a release build (timing trace points,
        // capture session decisions) for diagnosis.
        let level = match std::env::var("STINKSHOT_LOG")
            .ok()
            .map(|v| v.to_ascii_lowercase())
            .as_deref()
        {
            Some("trace") => LevelFilter::Trace,
            Some("debug") => LevelFilter::Debug,
            _ if cfg!(debug_assertions) => LevelFilter::Debug,
            _ => LevelFilter::Info,
        };
        BASE_LEVEL.store(level as usize, Ordering::Relaxed);
        log::set_max_level(level);
    }
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        log::error!("panic: {info}");
        default_hook(info);
    }));
    log::info!(
        "Stinkshot {} starting (pid {})",
        env!("CARGO_PKG_VERSION"),
        std::process::id()
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_owning_instance_rotates() {
        // A CLI process appending to a full log leaves it for the running instance.
        assert!(!rotation_due(MAX_BYTES, false));
        assert!(!rotation_due(u64::MAX, false));
        assert!(rotation_due(MAX_BYTES, true));
        assert!(!rotation_due(MAX_BYTES - 1, true));
    }

    #[test]
    fn detailed_logging_ends_by_itself() {
        let base = LevelFilter::Info;
        assert!(passes(log::Level::Info, base, 0, 100));
        assert!(!passes(log::Level::Debug, base, 0, 100));
        assert!(passes(log::Level::Debug, base, 200, 100));
        assert!(!passes(log::Level::Debug, base, 200, 200));
        assert!(!passes(log::Level::Trace, base, 200, 100));
        assert!(detailed_active(Some(200), 100));
        assert!(!detailed_active(Some(200), 300));
        assert!(!detailed_active(None, 100));
    }
}
