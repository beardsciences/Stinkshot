//! Shared Media Foundation / COM plumbing.

use anyhow::{Context, Result};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
use windows::core::GUID;

pub use crate::portable::mf::*;

/// Implemented on this OS (the stand-ins say false).
pub const SUPPORTED: bool = true;

/// COM initialisation for the current thread (MTA). Tolerates a thread that is already STA.
pub struct ComGuard(bool);

impl ComGuard {
    pub fn new() -> Self {
        // Cached WinRT factories (Graphics.Capture) must not outlive the MTA.
        stinkshot_platform::keep_mta_alive();
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        ComGuard(hr.is_ok())
    }
}

impl Default for ComGuard {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() };
        }
    }
}

/// COM for the lifetime of the guard (ref counted) plus process-wide Media Foundation.
pub struct MfSession {
    _mf: MfGuard,
    _com: ComGuard,
}

/// Media Foundation started for the rest of the process. MF is started once and never shut
/// down: each MFStartup/MFShutdown cycle leaks the platform work-queue thread pools (about
/// 50 handles per recording or export). Kept as a token so call sites read the same.
pub struct MfGuard;

static MF_STARTED: std::sync::OnceLock<Result<(), String>> = std::sync::OnceLock::new();

impl MfGuard {
    pub fn new() -> Result<Self> {
        MF_STARTED
            .get_or_init(|| {
                unsafe { MFStartup(MF_VERSION, MFSTARTUP_FULL) }.map_err(|e| format!("{e}"))
            })
            .clone()
            .map_err(|e| anyhow::anyhow!("MFStartup failed: {e}"))?;
        Ok(MfGuard)
    }
}

impl MfSession {
    pub fn new() -> Result<Self> {
        let com = ComGuard::new();
        let mf = MfGuard::new()?;
        Ok(Self { _mf: mf, _com: com })
    }
}

/// Wrapper to move COM objects (agile / MTA) between threads.
pub struct SendCom<T>(pub T);
unsafe impl<T> Send for SendCom<T> {}
unsafe impl<T> Sync for SendCom<T> {}

/// Build a sample holding a copy of `data`.
pub fn make_sample(data: &[u8], pts_hns: i64, dur_hns: i64) -> Result<IMFSample> {
    unsafe {
        let buffer = MFCreateMemoryBuffer(data.len() as u32).context("MFCreateMemoryBuffer")?;
        let mut ptr = std::ptr::null_mut();
        let mut max = 0u32;
        buffer
            .Lock(&mut ptr, Some(&mut max), None)
            .context("buffer lock")?;
        if ptr.is_null() || (max as usize) < data.len() {
            let _ = buffer.Unlock();
            anyhow::bail!("media buffer too small");
        }
        std::ptr::copy_nonoverlapping(data.as_ptr(), ptr, data.len());
        buffer.Unlock().context("buffer unlock")?;
        buffer
            .SetCurrentLength(data.len() as u32)
            .context("SetCurrentLength")?;
        let sample = MFCreateSample().context("MFCreateSample")?;
        sample.AddBuffer(&buffer).context("AddBuffer")?;
        sample.SetSampleTime(pts_hns).context("SetSampleTime")?;
        sample
            .SetSampleDuration(dur_hns)
            .context("SetSampleDuration")?;
        Ok(sample)
    }
}

/// Whether this process holds the only reference to `buf` (besides the caller's): nothing in
/// Media Foundation still reads it. Probes the reference count with AddRef/Release, which is
/// exact for buffers this process created (a sample holds a reference to each of its
/// buffers until the sample itself is released).
fn only_owner(buf: &IMFMediaBuffer) -> bool {
    use windows::core::Interface;
    // SAFETY: AddRef and Release on a live interface pointer, balanced.
    unsafe {
        let raw = buf.as_raw();
        let unknown = &buf.vtable().base__;
        let count = (unknown.AddRef)(raw);
        (unknown.Release)(raw);
        count == 2
    }
}

/// Media buffers for NV12 frames, reused once the encoder has let go of them.
///
/// A frame is converted straight into a locked buffer (no intermediate copy), and a
/// repeated frame (static screen) is submitted as a new sample around the buffer of the last
/// frame, which is never written again while anything may still read it.
pub struct FramePool {
    len: usize,
    bufs: Vec<IMFMediaBuffer>,
    /// Index in `bufs` of the buffer submitted last (repeats reuse it; never written to).
    last: Option<usize>,
}

/// More buffers than this are allocated per use and dropped instead of kept (an encoder
/// holding more frames than this is unusual; nothing blocks either way).
const POOL_MAX: usize = 8;

impl FramePool {
    pub fn new(len: usize) -> FramePool {
        FramePool {
            len,
            bufs: Vec::new(),
            last: None,
        }
    }

    /// Number of buffers allocated so far (tests).
    #[cfg(test)]
    pub fn allocated(&self) -> usize {
        self.bufs.len()
    }

    /// A buffer to write the next frame into: a free one from the pool, else a new one.
    fn take(&mut self) -> Result<usize> {
        if let Some(i) =
            (0..self.bufs.len()).find(|&i| Some(i) != self.last && only_owner(&self.bufs[i]))
        {
            return Ok(i);
        }
        let buf =
            unsafe { MFCreateMemoryBuffer(self.len as u32) }.context("MFCreateMemoryBuffer")?;
        if self.bufs.len() < POOL_MAX {
            self.bufs.push(buf);
            Ok(self.bufs.len() - 1)
        } else {
            // Replace a buffer that is still in use: dropping our reference is safe, the
            // encoder keeps its own until it is done.
            let i = (0..self.bufs.len())
                .find(|&i| Some(i) != self.last)
                .unwrap_or(0);
            self.bufs[i] = buf;
            Ok(i)
        }
    }

    /// Fill a buffer through `fill(dst, previous)` and wrap it in a sample. `previous` is
    /// the last frame's bytes (None before the first frame). The buffer becomes the one
    /// `repeat` reuses.
    pub fn fill(
        &mut self,
        pts_hns: i64,
        dur_hns: i64,
        fill: impl FnOnce(&mut [u8], Option<&[u8]>) -> Result<()>,
    ) -> Result<IMFSample> {
        let i = self.take()?;
        let len = self.len;
        let prev = self.last.map(|l| self.bufs[l].clone());
        let buf = &self.bufs[i];
        unsafe {
            let dst = lock(buf, len)?;
            let prev_lock = match &prev {
                Some(p) => match lock(p, len) {
                    Ok(s) => Some(s),
                    Err(e) => {
                        let _ = buf.Unlock();
                        return Err(e);
                    }
                },
                None => None,
            };
            let filled = fill(
                std::slice::from_raw_parts_mut(dst, len),
                prev_lock.map(|p| std::slice::from_raw_parts(p as *const u8, len)),
            );
            if let Some(p) = &prev {
                let _ = p.Unlock();
            }
            buf.Unlock().context("buffer unlock")?;
            filled?;
            buf.SetCurrentLength(len as u32)
                .context("SetCurrentLength")?;
        }
        self.last = Some(i);
        sample_of(buf, pts_hns, dur_hns)
    }

    /// A new sample around the last frame's buffer (a repeated frame), or None before the
    /// first frame.
    pub fn repeat(&self, pts_hns: i64, dur_hns: i64) -> Result<Option<IMFSample>> {
        match self.last {
            Some(i) => sample_of(&self.bufs[i], pts_hns, dur_hns).map(Some),
            None => Ok(None),
        }
    }
}

/// Lock `buf` and check it holds at least `len` bytes.
unsafe fn lock(buf: &IMFMediaBuffer, len: usize) -> Result<*mut u8> {
    let mut ptr = std::ptr::null_mut();
    let mut max = 0u32;
    unsafe { buf.Lock(&mut ptr, Some(&mut max), None) }.context("buffer lock")?;
    if ptr.is_null() || (max as usize) < len {
        let _ = unsafe { buf.Unlock() };
        anyhow::bail!("media buffer too small");
    }
    Ok(ptr)
}

fn sample_of(buf: &IMFMediaBuffer, pts_hns: i64, dur_hns: i64) -> Result<IMFSample> {
    unsafe {
        let sample = MFCreateSample().context("MFCreateSample")?;
        sample.AddBuffer(buf).context("AddBuffer")?;
        sample.SetSampleTime(pts_hns).context("SetSampleTime")?;
        sample
            .SetSampleDuration(dur_hns)
            .context("SetSampleDuration")?;
        Ok(sample)
    }
}

/// Friendly name of an activation object (device sources).
pub fn activate_name(act: &IMFActivate, key: &GUID) -> Option<String> {
    unsafe {
        let mut p = windows::core::PWSTR::null();
        let mut len = 0u32;
        act.GetAllocatedString(key, &mut p, &mut len).ok()?;
        if p.is_null() {
            return None;
        }
        let s = String::from_utf16_lossy(std::slice::from_raw_parts(p.0, len as usize));
        windows::Win32::System::Com::CoTaskMemFree(Some(p.0 as *const _));
        Some(s)
    }
}

/// Schedules the calling thread with Windows' audio work, ahead of ordinary threads, while
/// alive: sound must not break up because something else keeps every core busy.
pub struct AudioPriority(Option<windows::Win32::Foundation::HANDLE>);

impl AudioPriority {
    pub fn new() -> Self {
        let mut task = 0u32;
        let h = unsafe {
            windows::Win32::System::Threading::AvSetMmThreadCharacteristicsW(
                windows::core::w!("Audio"),
                &mut task,
            )
        };
        if let Err(e) = &h {
            log::debug!("audio thread priority: {e}");
        }
        AudioPriority(h.ok())
    }
}

impl Drop for AudioPriority {
    fn drop(&mut self) {
        if let Some(h) = self.0 {
            unsafe {
                let _ = windows::Win32::System::Threading::AvRevertMmThreadCharacteristics(h);
            }
        }
    }
}

/// Requests 1 ms system timer resolution while alive.
pub struct TimerResolution;

impl TimerResolution {
    pub fn new() -> Self {
        unsafe {
            windows::Win32::Media::timeBeginPeriod(1);
        }
        TimerResolution
    }
}

impl Default for TimerResolution {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for TimerResolution {
    fn drop(&mut self) {
        unsafe {
            windows::Win32::Media::timeEndPeriod(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn buffer_of(s: &IMFSample) -> *mut core::ffi::c_void {
        use windows::core::Interface;
        unsafe { s.GetBufferByIndex(0).unwrap().as_raw() }
    }

    #[test]
    fn frame_pool_reuses_released_buffers_and_never_writes_the_last_one() {
        // Media Foundation may be missing (Windows N, Server Core): nothing to test then.
        if MfGuard::new().is_err() {
            return;
        }
        let mut pool = FramePool::new(16);
        let a = pool
            .fill(0, 1, |dst, prev| {
                assert!(prev.is_none());
                dst.fill(1);
                Ok(())
            })
            .unwrap();
        // A repeat shares the last frame's buffer.
        let a2 = pool.repeat(1, 1).unwrap().unwrap();
        assert_eq!(buffer_of(&a), buffer_of(&a2));
        // The encoder still holds `a`: the next frame gets another buffer, and sees the
        // previous frame's bytes.
        let b = pool
            .fill(2, 1, |dst, prev| {
                assert_eq!(prev, Some(&[1u8; 16][..]));
                dst.fill(2);
                Ok(())
            })
            .unwrap();
        assert_ne!(buffer_of(&a), buffer_of(&b));
        assert_eq!(pool.allocated(), 2);
        // `b` is the last frame (never written while it may be repeated), `a` still held.
        let c = pool.fill(3, 1, |dst, _| {
            dst.fill(3);
            Ok(())
        });
        let c = c.unwrap();
        assert_eq!(pool.allocated(), 3);
        // Released by "the encoder": reused, and the old frames' bytes were never touched.
        let (pa, pb) = (buffer_of(&a), buffer_of(&b));
        drop(a);
        drop(a2);
        let d = pool
            .fill(4, 1, |dst, prev| {
                assert_eq!(prev, Some(&[3u8; 16][..]));
                dst.fill(4);
                Ok(())
            })
            .unwrap();
        assert_eq!(buffer_of(&d), pa);
        assert_eq!(pool.allocated(), 3);
        unsafe {
            let bb = b.GetBufferByIndex(0).unwrap();
            let p = lock(&bb, 16).unwrap();
            assert_eq!(std::slice::from_raw_parts(p, 16), &[2u8; 16]);
            bb.Unlock().unwrap();
        }
        assert_eq!(buffer_of(&b), pb);
        drop(c);
    }

    #[test]
    fn frame_pool_fill_error_keeps_the_last_frame() {
        if MfGuard::new().is_err() {
            return;
        }
        let mut pool = FramePool::new(8);
        let a = pool.fill(0, 1, |d, _| {
            d.fill(7);
            Ok(())
        });
        let a = a.unwrap();
        assert!(pool.fill(1, 1, |_, _| anyhow::bail!("no picture")).is_err());
        let r = pool.repeat(2, 1).unwrap().unwrap();
        assert_eq!(buffer_of(&r), buffer_of(&a));
    }
}
