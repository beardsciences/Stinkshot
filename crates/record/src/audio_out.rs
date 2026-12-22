//! WASAPI shared-mode output of 48 kHz stereo 16-bit PCM, for the player. Windows converts
//! to the device's mix format itself (AUTOCONVERTPCM), so any output device works.

use anyhow::{Context, Result};
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance};

use crate::audio::{default_output_id, device_id};

/// Implemented on this OS (the stand-in says false).
pub const SUPPORTED: bool = true;

/// Samples per second the player writes.
pub const RATE: u32 = 48_000;

/// An open, stopped output stream on the default playback device. COM must be initialised
/// on the thread that opens and uses it.
pub struct AudioOut {
    client: IAudioClient,
    render: IAudioRenderClient,
    buffer_frames: u32,
    devices: IMMDeviceEnumerator,
    id: Option<String>,
}

impl AudioOut {
    pub fn open() -> Result<AudioOut> {
        unsafe {
            let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
                .context("MMDeviceEnumerator")?;
            let dev = en
                .GetDefaultAudioEndpoint(eRender, eConsole)
                .context("no default playback device")?;
            let client: IAudioClient = dev.Activate(CLSCTX_ALL, None).context("IAudioClient")?;
            let wf = WAVEFORMATEX {
                wFormatTag: WAVE_FORMAT_PCM as u16,
                nChannels: 2,
                nSamplesPerSec: RATE,
                nAvgBytesPerSec: RATE * 4,
                nBlockAlign: 4,
                wBitsPerSample: 16,
                cbSize: 0,
            };
            let flags =
                AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
            // 200 ms of buffer: enough to ride out a busy UI thread, short enough that a seek
            // or pause is heard at once (both reset or stop the stream).
            client
                .Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 2_000_000, 0, &wf, None)
                .context("IAudioClient::Initialize")?;
            let buffer_frames = client.GetBufferSize().context("GetBufferSize")?;
            let render: IAudioRenderClient = client.GetService().context("IAudioRenderClient")?;
            Ok(AudioOut {
                client,
                render,
                buffer_frames,
                devices: en,
                id: device_id(&dev),
            })
        }
    }

    /// Windows plays on another device by now (headphones plugged in, a new default). A
    /// stream stays on the device it was opened on.
    pub fn moved(&self) -> bool {
        let now = default_output_id(&self.devices);
        now.is_some() && self.id.is_some() && now != self.id
    }

    /// Frames queued in the device buffer and not yet played.
    pub fn queued(&self) -> Result<u32> {
        unsafe { self.client.GetCurrentPadding().context("GetCurrentPadding") }
    }

    /// Room for this many frames now.
    pub fn free(&self) -> Result<u32> {
        Ok(self.buffer_frames.saturating_sub(self.queued()?))
    }

    /// Write interleaved stereo frames (at most `free()` of them; the rest is the caller's
    /// to keep). Returns how many frames were taken.
    pub fn write(&self, pcm: &[i16], gain: f32) -> Result<usize> {
        let frames = (pcm.len() / 2).min(self.free()? as usize);
        if frames == 0 {
            return Ok(0);
        }
        unsafe {
            let p = self
                .render
                .GetBuffer(frames as u32)
                .context("render GetBuffer")?;
            let dst = std::slice::from_raw_parts_mut(p as *mut i16, frames * 2);
            if gain >= 0.999 {
                dst.copy_from_slice(&pcm[..frames * 2]);
            } else {
                for (d, s) in dst.iter_mut().zip(&pcm[..frames * 2]) {
                    *d = (*s as f32 * gain) as i16;
                }
            }
            self.render
                .ReleaseBuffer(frames as u32, 0)
                .context("render ReleaseBuffer")?;
        }
        Ok(frames)
    }

    pub fn start(&self) -> Result<()> {
        unsafe { self.client.Start().context("IAudioClient::Start") }
    }

    /// Stop playing; what is queued stays queued.
    pub fn stop(&self) -> Result<()> {
        unsafe { self.client.Stop().context("IAudioClient::Stop") }
    }

    /// Drop everything queued (the stream must be stopped).
    pub fn reset(&self) -> Result<()> {
        unsafe { self.client.Reset().context("IAudioClient::Reset") }
    }
}

impl Drop for AudioOut {
    fn drop(&mut self) {
        unsafe {
            let _ = self.client.Stop();
        }
    }
}
