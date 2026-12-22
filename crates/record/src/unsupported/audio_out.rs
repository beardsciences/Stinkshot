//! Audio output stand-in: no output on this OS yet, so `open` always fails and the player
//! runs silent on the wall clock.

// Mirrors the Windows module; nothing here has a caller off Windows.
#![allow(dead_code)]

use anyhow::Result;

/// Not implemented on this OS yet.
pub const SUPPORTED: bool = false;

pub const RATE: u32 = 48_000;

/// Cannot be created on this OS yet (`open` always fails).
pub struct AudioOut {
    _never: std::convert::Infallible,
}

impl AudioOut {
    pub fn open() -> Result<AudioOut> {
        Err(stinkshot_platform::unsupported("audio playback"))
    }

    pub fn moved(&self) -> bool {
        match self._never {}
    }

    pub fn queued(&self) -> Result<u32> {
        match self._never {}
    }

    pub fn free(&self) -> Result<u32> {
        match self._never {}
    }

    pub fn write(&self, _pcm: &[i16], _gain: f32) -> Result<usize> {
        match self._never {}
    }

    pub fn start(&self) -> Result<()> {
        match self._never {}
    }

    pub fn stop(&self) -> Result<()> {
        match self._never {}
    }

    pub fn reset(&self) -> Result<()> {
        match self._never {}
    }
}
