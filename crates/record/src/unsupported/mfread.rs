//! Video file reader stand-in: no decoder on this OS yet, so every open is an error. The
//! frame types are shared. `sample_to_bgra` reads a Media Foundation sample and has no
//! counterpart here.

// Mirrors the Windows module; not every item has a caller off Windows yet.
#![allow(dead_code)]

use std::path::Path;

use anyhow::Result;

pub use crate::portable::mfread::*;

/// Not implemented on this OS yet.
pub const SUPPORTED: bool = false;

/// Cannot be created on this OS yet (`open` always fails).
pub struct Reader {
    pub width: u32,
    pub height: u32,
    pub fps: f32,
    pub duration_hns: i64,
    pub has_audio: bool,
    pub has_video: bool,
    pub yuv: crate::yuv::YuvMatrix,
    _never: std::convert::Infallible,
}

/// One decoded NV12 frame (never exists on this OS).
pub struct Nv12Frame<'a> {
    pub pts_hns: i64,
    pub dur_hns: i64,
    _never: std::convert::Infallible,
    _data: std::marker::PhantomData<&'a [u8]>,
}

impl Nv12Frame<'_> {
    pub fn copy_to(&self, _dst: &mut [u8], _w: usize, _h: usize) -> Result<()> {
        match self._never {}
    }
}

impl Reader {
    /// Not supported on this OS yet; always an error.
    pub fn open(_path: &Path, _video: bool, _audio: bool) -> Result<Reader> {
        Err(stinkshot_platform::unsupported("reading video files"))
    }

    /// Not supported on this OS yet; always an error.
    pub fn open_as(_path: &Path, _video: Option<VideoOut>, _audio: bool) -> Result<Reader> {
        Err(stinkshot_platform::unsupported("reading video files"))
    }

    pub fn read_video_nv12<T>(
        &mut self,
        _f: impl FnOnce(&Nv12Frame<'_>) -> Result<T>,
    ) -> Result<Option<T>> {
        match self._never {}
    }

    pub fn seek(&mut self, _hns: i64) -> Result<()> {
        match self._never {}
    }

    pub fn read_video(&mut self) -> Result<Option<VideoFrame>> {
        match self._never {}
    }

    pub fn read_audio(&mut self) -> Result<Option<AudioChunk>> {
        match self._never {}
    }
}
