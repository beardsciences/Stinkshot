//! Snipping Tool hook stand-in: there is no Snipping Tool chord to take over on this OS. The
//! chord types and the `ChordFilter` state machine are shared.

use std::sync::mpsc::Sender;

pub use crate::portable::snip::*;

/// Not implemented on this OS yet.
pub const SUPPORTED: bool = false;

/// Keyboard hook stand-in. It cannot be installed on this OS yet, so no value exists.
pub struct SnipHook {
    _never: std::convert::Infallible,
}

impl SnipHook {
    /// Not supported on this OS yet; always an error.
    pub fn install(_tx: Sender<SnipChord>) -> anyhow::Result<SnipHook> {
        Err(crate::unsupported("the Snipping Tool hook"))
    }

    pub fn set_pass_through(&self, _on: bool) {
        match self._never {}
    }
}

/// PrintScreen hook stand-in: no PrintScreen setting to work around on this OS.
pub struct PrtScHook {
    _never: std::convert::Infallible,
}

impl PrtScHook {
    /// Not supported on this OS yet; always an error.
    pub fn install(_tx: Sender<u8>, _wanted: u8) -> anyhow::Result<PrtScHook> {
        Err(crate::unsupported("the PrintScreen hook"))
    }

    pub fn set_wanted(&self, _wanted: u8) {
        match self._never {}
    }

    pub fn set_pass_through(&self, _on: bool) {
        match self._never {}
    }
}
