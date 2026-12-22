//! Printing stand-in.

use stinkshot_core::Rgba;

/// Not implemented on this OS yet: `print` fails.
pub const SUPPORTED: bool = false;

/// Ask for a printer and print `img` on it. False when it was cancelled.
pub fn print(_img: &Rgba, _title: &str) -> anyhow::Result<bool> {
    Err(crate::unsupported("printing"))
}
