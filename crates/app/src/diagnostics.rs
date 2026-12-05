//! Settings > About > Save Diagnostics: one plain-text file on the Desktop with what a bug
//! report needs (version, PC, displays, capture state, settings and the log), for the user to
//! read and send themselves. Nothing is uploaded.
//!
//! Privacy: no images, window titles, clipboard or recognized text. The profile folder is
//! written as `~` (the log already does this), so the file does not name the account.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use stinkshot_core::config::Config;

/// The previous log is cut to its last part: the current one usually holds the problem.
const PREVIOUS_LOG_TAIL: u64 = 1024 * 1024;

/// The whole report.
pub fn report_text(config: &Config) -> String {
    let mut s = String::new();
    let now = chrono::Local::now();
    let _ = writeln!(s, "Stinkshot diagnostics");
    let _ = writeln!(s, "Created: {}", now.format("%Y-%m-%d %H:%M:%S %:z"));
    let _ = writeln!(
        s,
        "Version: {} ({})",
        env!("CARGO_PKG_VERSION"),
        if crate::update::store_build() {
            "Microsoft Store"
        } else {
            "installer or portable"
        }
    );
    let until = config.general.detailed_logging_until;
    let _ = writeln!(
        s,
        "Detailed logging: {}",
        match until {
            Some(u) if crate::logger::detailed_active(until, crate::logger::now_unix()) => {
                chrono::DateTime::from_timestamp(u, 0).map_or_else(
                    || "on".to_string(),
                    |t| {
                        format!(
                            "on until {}",
                            t.with_timezone(&chrono::Local).format("%Y-%m-%d %H:%M")
                        )
                    },
                )
            }
            _ => "off".to_string(),
        }
    );
    let _ = writeln!(s, "Language setting: {}", config.general.language);

    let _ = writeln!(s, "\n== PC ==");
    s.push_str(&stinkshot_platform::sysinfo::collect().to_text());

    let _ = writeln!(s, "\n== Graphics ==");
    let _ = writeln!(s, "Window alpha: {}", crate::gpu::window_alpha_summary());

    let _ = writeln!(s, "\n== Capture ==");
    for line in stinkshot_platform::capture::session_summary() {
        let _ = writeln!(s, "{line}");
    }

    let _ = writeln!(s, "\n== Settings ({}) ==", file_name(&Config::path()));
    match std::fs::read_to_string(Config::path()) {
        Ok(t) => s.push_str(&t),
        Err(e) => {
            let _ = writeln!(s, "(not readable: {e})");
        }
    }

    let log = crate::logger::path();
    let _ = writeln!(s, "\n== Log ({}) ==", file_name(&log));
    s.push_str(&read_tail(&log, u64::MAX));
    let old = log.with_extension("log.1");
    if old.exists() {
        let _ = writeln!(
            s,
            "\n== Previous log ({}, last {} KB) ==",
            file_name(&old),
            PREVIOUS_LOG_TAIL / 1024
        );
        s.push_str(&read_tail(&old, PREVIOUS_LOG_TAIL));
    }
    redact_home(&s, std::env::var("USERPROFILE").ok().as_deref())
}

fn file_name(p: &Path) -> String {
    p.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// The last `max` bytes of a text file, starting at a line boundary; a note if unreadable.
fn read_tail(path: &Path, max: u64) -> String {
    match std::fs::read(path) {
        Ok(bytes) => {
            let start = bytes
                .len()
                .saturating_sub(max.min(bytes.len() as u64) as usize);
            let mut t = String::from_utf8_lossy(&bytes[start..]).into_owned();
            if start > 0
                && let Some(nl) = t.find('\n')
            {
                t.drain(..=nl);
            }
            t
        }
        Err(e) => format!("(not readable: {e})\n"),
    }
}

/// Every spelling of the profile folder written as `~` (forward slashes and any case too).
pub fn redact_home(text: &str, home: Option<&str>) -> String {
    let Some(home) = home.filter(|h| h.len() > 3) else {
        return text.to_string();
    };
    let mut out = text.to_string();
    for variant in [home.to_string(), home.replace('\\', "/")] {
        out = replace_ignore_case(&out, &variant, "~");
        // TOML strings escape backslashes.
        out = replace_ignore_case(&out, &variant.replace('\\', "\\\\"), "~");
    }
    out
}

fn replace_ignore_case(text: &str, needle: &str, with: &str) -> String {
    if needle.is_empty() {
        return text.to_string();
    }
    let lower = text.to_ascii_lowercase();
    let n = needle.to_ascii_lowercase();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while let Some(at) = lower[i..].find(&n) {
        out.push_str(&text[i..i + at]);
        out.push_str(with);
        i += at + n.len();
    }
    out.push_str(&text[i..]);
    out
}

/// `Stinkshot Diagnostics 2026-12-01 1530.txt` (a second save in the same minute adds a
/// number).
fn file_for(dir: &Path, now: chrono::DateTime<chrono::Local>) -> PathBuf {
    let stem = format!("Stinkshot Diagnostics {}", now.format("%Y-%m-%d %H%M"));
    let mut p = dir.join(format!("{stem}.txt"));
    let mut n = 2;
    while p.exists() {
        p = dir.join(format!("{stem} ({n}).txt"));
        n += 1;
    }
    p
}

/// Write the report to the Desktop (Documents, then the profile folder, if there is none).
pub fn save(config: &Config) -> anyhow::Result<PathBuf> {
    log::info!("saving diagnostics");
    log::logger().flush();
    let text = report_text(config);
    let dir = stinkshot_platform::sysinfo::desktop_dir()
        .filter(|d| d.is_dir())
        .unwrap_or_else(Config::dir);
    let path = file_for(&dir, chrono::Local::now());
    std::fs::write(&path, text)?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn home_is_redacted_in_every_spelling() {
        let home = r"C:\Users\Alex";
        let t =
            "log C:\\Users\\Alex\\x, toml \"c:\\\\users\\\\alex\\\\Pictures\", fwd C:/Users/Alex/y";
        let r = redact_home(t, Some(home));
        assert!(!r.to_ascii_lowercase().contains("alex"), "{r}");
        assert!(r.contains(r"~\x"));
        assert!(r.contains("~/y"));
    }

    #[test]
    fn tail_starts_on_a_line() {
        let dir = std::env::temp_dir().join(format!("stinkshot-diag-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("t.log");
        std::fs::write(&p, "first line\nsecond line\nthird\n").unwrap();
        assert_eq!(read_tail(&p, 14), "third\n");
        assert_eq!(read_tail(&p, u64::MAX), "first line\nsecond line\nthird\n");
        let a = file_for(&dir, chrono::Local::now());
        std::fs::write(&a, "x").unwrap();
        let b = file_for(&dir, chrono::Local::now());
        assert_ne!(a, b);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
