//! System facts stand-in: nothing is queried on this OS yet. The types and formatting are
//! shared.

pub use crate::portable::sysinfo::*;

/// Not implemented on this OS yet.
pub const SUPPORTED: bool = false;

/// Empty on this OS yet.
pub fn collect() -> SystemInfo {
    SystemInfo::default()
}

/// The home folder's Desktop, if it exists.
pub fn desktop_dir() -> Option<std::path::PathBuf> {
    let home = std::env::var_os("HOME")?;
    let d = std::path::PathBuf::from(home).join("Desktop");
    d.is_dir().then_some(d)
}
