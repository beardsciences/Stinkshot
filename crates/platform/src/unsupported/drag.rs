//! Drag-out stand-in: dragging files into other apps is not written for this OS yet.

use std::path::PathBuf;

use crate::{Hwnd, Rgba};

/// Not implemented on this OS yet.
pub const SUPPORTED: bool = false;

/// How a drag ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DragOutcome {
    /// Another app took the files.
    Dropped,
    /// Esc, or let go over something that takes no files.
    Cancelled,
}

/// Not supported on this OS yet; always an error.
pub fn start_drag(_hwnd: Hwnd, _paths: Vec<PathBuf>, _image: Option<Rgba>) -> anyhow::Result<()> {
    Err(crate::unsupported("dragging files out"))
}
