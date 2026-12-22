//! MP4 H.264 + AAC writer on top of IMFSinkWriter.

use std::path::Path;
use std::sync::Mutex;

use anyhow::{Context, Result};
use windows::Win32::Media::MediaFoundation::*;
use windows::core::{GUID, HSTRING, Interface};

use crate::mf::{FramePool, make_sample, pack};
pub use crate::portable::encoder::*;

/// Implemented on this OS (the stand-ins say false).
pub const SUPPORTED: bool = true;

pub struct Encoder {
    writer: IMFSinkWriter,
    video_stream: u32,
    audio_stream: Option<u32>,
    pub encoder_name: String,
    /// The size of its frames.
    pub size: (u32, u32),
    /// The frame rate the stream was opened with (`MAX_SOFTWARE_FPS` when a higher one
    /// needed a hardware encoder that was not there).
    pub fps: u32,
    /// The MFT doing the work is a hardware encoder.
    pub hardware: bool,
    /// Reused NV12 buffers (see `FramePool`).
    frames: Mutex<FramePool>,
}

// The sink writer is free threaded; callers serialise access with a mutex anyway.
unsafe impl Send for Encoder {}
unsafe impl Sync for Encoder {}

impl Encoder {
    /// Open a writer, trying the hardware encoder first and falling back to software. Above
    /// `MAX_SOFTWARE_FPS` only a hardware encoder is used; without one (or when it refuses
    /// the rate) the stream is opened at `MAX_SOFTWARE_FPS` instead (see `Encoder::fps`).
    pub fn create(path: &Path, vp: &VideoParams, audio: bool) -> Result<Encoder> {
        if vp.fps > MAX_SOFTWARE_FPS {
            match Self::create_with(path, vp, audio, true) {
                Ok(e) if e.hardware => return Ok(e),
                Ok(e) => log::warn!(
                    "{} fps needs a hardware encoder, got {}; recording at {MAX_SOFTWARE_FPS} fps",
                    vp.fps,
                    e.encoder_name
                ),
                Err(e) => log::warn!(
                    "hardware H.264 encoder refused {} fps ({e:#}); recording at {MAX_SOFTWARE_FPS} fps",
                    vp.fps
                ),
            }
            let _ = std::fs::remove_file(path);
            let lower = VideoParams {
                fps: MAX_SOFTWARE_FPS,
                ..*vp
            };
            return Self::create_any(path, &lower, audio);
        }
        Self::create_any(path, vp, audio)
    }

    /// `create`, or, when no encoder takes frames this large, a writer for smaller ones (see
    /// `fitting_size`; `Encoder::size` says which it is).
    pub fn create_fitting(path: &Path, vp: &VideoParams, audio: bool) -> Result<Encoder> {
        Self::create(path, vp, audio).or_else(|e| {
            let (width, height) = fitting_size(vp.width, vp.height);
            if (width, height) == (vp.width, vp.height) {
                return Err(e);
            }
            log::warn!("{e:#}; recording at {width}x{height}");
            let _ = std::fs::remove_file(path);
            let smaller = VideoParams {
                width,
                height,
                ..*vp
            };
            Self::create(path, &smaller, audio)
        })
    }

    fn create_any(path: &Path, vp: &VideoParams, audio: bool) -> Result<Encoder> {
        // What a PC without a hardware encoder (such as CI) gets, for the tests.
        #[cfg(test)]
        if std::env::var_os("STINKSHOT_SOFTWARE_ENCODER").is_some() {
            return Self::create_with(path, vp, audio, false);
        }
        match Self::create_with(path, vp, audio, true) {
            Ok(e) => Ok(e),
            Err(hw_err) => {
                log::warn!(
                    "hardware H.264 encoder unavailable for {}x{} @ {} fps ({hw_err:#}); falling back to software",
                    vp.width,
                    vp.height,
                    vp.fps
                );
                let _ = std::fs::remove_file(path);
                Self::create_with(path, vp, audio, false).with_context(|| {
                    format!(
                        "{}x{} @ {} fps; hardware attempt failed first: {hw_err:#}",
                        vp.width, vp.height, vp.fps
                    )
                })
            }
        }
    }

    fn create_with(path: &Path, vp: &VideoParams, audio: bool, hardware: bool) -> Result<Encoder> {
        Self::open(path, vp, audio, hardware, true).or_else(|e| {
            log::warn!("H.264 encoder: {e:#}; trying again without naming the colours");
            let _ = std::fs::remove_file(path);
            Self::open(path, vp, audio, hardware, false).map_err(|_| e)
        })
    }

    /// `colours`: write down in the file how its colours are to be read (BT.709, limited
    /// range). Without that, players guess by the picture's size and show small videos in
    /// slightly wrong colours.
    fn open(
        path: &Path,
        vp: &VideoParams,
        audio: bool,
        hardware: bool,
        colours: bool,
    ) -> Result<Encoder> {
        let set_colours = |t: &IMFMediaType| unsafe {
            t.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32)?;
            t.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32)?;
            t.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32)?;
            t.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0 as u32)
        };
        unsafe {
            let mut attrs: Option<IMFAttributes> = None;
            MFCreateAttributes(&mut attrs, 4).context("MFCreateAttributes")?;
            let attrs = attrs.context("no attributes")?;
            if hardware {
                attrs.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1)?;
            }
            attrs.SetGUID(&MF_TRANSCODE_CONTAINERTYPE, &MFTranscodeContainerType_MPEG4)?;
            let url = HSTRING::from(path.as_os_str());
            let writer = MFCreateSinkWriterFromURL(&url, None, &attrs)
                .context("MFCreateSinkWriterFromURL")?;

            // Video: output H.264, input NV12.
            let out = MFCreateMediaType()?;
            out.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            out.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)?;
            out.SetUINT32(&MF_MT_AVG_BITRATE, vp.bitrate_kbps.max(100) * 1000)?;
            out.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            out.SetUINT64(&MF_MT_FRAME_SIZE, pack(vp.width, vp.height))?;
            out.SetUINT64(&MF_MT_FRAME_RATE, pack(vp.fps, 1))?;
            out.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack(1, 1))?;
            let _ = out.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_High.0 as u32);
            let _ = out.SetUINT32(&MF_MT_MAX_KEYFRAME_SPACING, vp.fps * 2);
            if colours {
                set_colours(&out)?;
            }
            let video_stream = writer.AddStream(&out).context("AddStream(video)")?;

            let inp = MFCreateMediaType()?;
            inp.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            inp.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
            inp.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            inp.SetUINT64(&MF_MT_FRAME_SIZE, pack(vp.width, vp.height))?;
            inp.SetUINT64(&MF_MT_FRAME_RATE, pack(vp.fps, 1))?;
            inp.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack(1, 1))?;
            inp.SetUINT32(&MF_MT_DEFAULT_STRIDE, vp.width)?;
            set_colours(&inp)?;
            writer
                .SetInputMediaType(video_stream, &inp, None)
                .context("SetInputMediaType(video NV12)")?;

            let audio_stream = if audio {
                let aout = MFCreateMediaType()?;
                aout.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
                aout.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_AAC)?;
                aout.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
                aout.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, AUDIO_RATE)?;
                aout.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, AUDIO_CHANNELS)?;
                aout.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, AUDIO_KBPS * 1000 / 8)?;
                aout.SetUINT32(&MF_MT_AAC_PAYLOAD_TYPE, 0)?;
                aout.SetUINT32(&MF_MT_AAC_AUDIO_PROFILE_LEVEL_INDICATION, 0x29)?;
                let idx = writer.AddStream(&aout).context("AddStream(audio)")?;
                let ain = MFCreateMediaType()?;
                ain.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
                ain.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM)?;
                ain.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
                ain.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, AUDIO_RATE)?;
                ain.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, AUDIO_CHANNELS)?;
                ain.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, AUDIO_CHANNELS * 2)?;
                ain.SetUINT32(
                    &MF_MT_AUDIO_AVG_BYTES_PER_SECOND,
                    AUDIO_RATE * AUDIO_CHANNELS * 2,
                )?;
                writer
                    .SetInputMediaType(idx, &ain, None)
                    .context("SetInputMediaType(audio PCM)")?;
                Some(idx)
            } else {
                None
            };

            writer.BeginWriting().context("BeginWriting")?;
            let (encoder_name, is_hw, level) = describe_encoder(&writer, video_stream, hardware);
            log::info!(
                "H.264 encoder {encoder_name}: {}x{} @ {} fps, level {}",
                vp.width,
                vp.height,
                vp.fps,
                level.map_or_else(|| "not reported".to_string(), |l| l.to_string())
            );
            Ok(Encoder {
                writer,
                video_stream,
                audio_stream,
                encoder_name,
                size: (vp.width, vp.height),
                fps: vp.fps,
                hardware: is_hw,
                frames: Mutex::new(FramePool::new(
                    vp.width as usize * vp.height as usize * 3 / 2,
                )),
            })
        }
    }

    /// Write a frame from a separate NV12 buffer (copied; tests).
    #[cfg(any(test, feature = "testing"))]
    pub fn write_video(&self, nv12: &[u8], pts_hns: i64, dur_hns: i64) -> Result<()> {
        self.write_video_with(pts_hns, dur_hns, |dst, _| {
            if nv12.len() < dst.len() {
                anyhow::bail!(
                    "NV12 frame too small ({} < {} bytes)",
                    nv12.len(),
                    dst.len()
                );
            }
            dst.copy_from_slice(&nv12[..dst.len()]);
            Ok(())
        })
    }

    /// Write a new frame produced straight into the encoder's buffer: `fill(dst, previous)`
    /// gets the NV12 frame to write (`width*height*3/2` bytes) and the previous frame's
    /// bytes, if any.
    pub fn write_video_with(
        &self,
        pts_hns: i64,
        dur_hns: i64,
        fill: impl FnOnce(&mut [u8], Option<&[u8]>) -> Result<()>,
    ) -> Result<()> {
        let sample = self
            .frames
            .lock()
            .map_err(|_| anyhow::anyhow!("frame pool lock poisoned"))?
            .fill(pts_hns, dur_hns, fill)?;
        unsafe { self.writer.WriteSample(self.video_stream, &sample) }.context("WriteSample(video)")
    }

    /// Write the previous frame again (no copy: the sample shares its buffer). False before
    /// the first frame.
    pub fn repeat_video(&self, pts_hns: i64, dur_hns: i64) -> Result<bool> {
        let sample = self
            .frames
            .lock()
            .map_err(|_| anyhow::anyhow!("frame pool lock poisoned"))?
            .repeat(pts_hns, dur_hns)?;
        match sample {
            Some(s) => {
                unsafe { self.writer.WriteSample(self.video_stream, &s) }
                    .context("WriteSample(video)")?;
                Ok(true)
            }
            None => Ok(false),
        }
    }

    /// Video buffers allocated so far (tests).
    #[cfg(test)]
    pub fn frame_buffers(&self) -> usize {
        self.frames.lock().map(|p| p.allocated()).unwrap_or(0)
    }

    /// `pcm` is 48 kHz stereo signed 16-bit little endian.
    pub fn write_audio(&self, pcm: &[u8], pts_hns: i64, dur_hns: i64) -> Result<()> {
        let Some(stream) = self.audio_stream else {
            return Ok(());
        };
        if pcm.is_empty() {
            return Ok(());
        }
        let sample = make_sample(pcm, pts_hns, dur_hns)?;
        unsafe { self.writer.WriteSample(stream, &sample) }.context("WriteSample(audio)")
    }

    pub fn finalize(&self) -> Result<()> {
        let r = unsafe { self.writer.Finalize() }.context("sink writer Finalize");
        self.shutdown_parts();
        r
    }

    /// Shut down the encoder MFT and media sink explicitly: releasing the writer alone left
    /// the hardware encoder's session objects (events, sections, mutants) behind per recording.
    fn shutdown_parts(&self) {
        unsafe {
            let mut raw: *mut core::ffi::c_void = std::ptr::null_mut();
            let got = self.writer.GetServiceForStream(
                self.video_stream,
                &GUID::zeroed(),
                &IMFTransform::IID,
                &mut raw,
            );
            if got.is_ok() && !raw.is_null() {
                let mft = IMFTransform::from_raw(raw);
                if let Ok(s) = mft.cast::<IMFShutdown>() {
                    let _ = s.Shutdown();
                }
            }
            let mut raw: *mut core::ffi::c_void = std::ptr::null_mut();
            let got = self.writer.GetServiceForStream(
                MF_SINK_WRITER_MEDIASINK.0,
                &GUID::zeroed(),
                &IMFMediaSink::IID,
                &mut raw,
            );
            if got.is_ok() && !raw.is_null() {
                let sink = IMFMediaSink::from_raw(raw);
                let _ = sink.Shutdown();
            }
        }
    }
}

/// Display name of the stream's encoder MFT, whether it is a hardware encoder, and the
/// H.264 level of its output type (eAVEncH264VLevel value, e.g. 51 for 5.1) when reported.
fn describe_encoder(
    writer: &IMFSinkWriter,
    stream: u32,
    requested_hw: bool,
) -> (String, bool, Option<u32>) {
    unsafe {
        let mut raw: *mut core::ffi::c_void = std::ptr::null_mut();
        let got = writer.GetServiceForStream(stream, &GUID::zeroed(), &IMFTransform::IID, &mut raw);
        if got.is_ok() && !raw.is_null() {
            let mft = IMFTransform::from_raw(raw);
            let level = mft
                .GetOutputCurrentType(0)
                .ok()
                .and_then(|t| t.GetUINT32(&MF_MT_MPEG2_LEVEL).ok());
            if let Ok(attrs) = mft.GetAttributes() {
                let name = attr_string(&attrs, &MFT_FRIENDLY_NAME_Attribute);
                let hw_url = attr_string(&attrs, &MFT_ENUM_HARDWARE_URL_Attribute).is_some();
                let is_async = attrs.GetUINT32(&MF_TRANSFORM_ASYNC).unwrap_or(0) == 1;
                let hw = requested_hw && (hw_url || is_async);
                let base = name.unwrap_or_else(|| "H.264 Encoder MFT".to_string());
                let label = format!("{base} ({})", if hw { "hardware" } else { "software" });
                return (label, hw, level);
            }
        }
    }
    let label = format!(
        "H.264 Encoder MFT ({})",
        if requested_hw {
            "hardware requested"
        } else {
            "software"
        }
    );
    // Unknown: only a confirmed hardware MFT may run above MAX_SOFTWARE_FPS.
    (label, false, None)
}

fn attr_string(attrs: &IMFAttributes, key: &GUID) -> Option<String> {
    unsafe {
        let mut p = windows::core::PWSTR::null();
        let mut len = 0u32;
        attrs.GetAllocatedString(key, &mut p, &mut len).ok()?;
        if p.is_null() {
            return None;
        }
        let s = String::from_utf16_lossy(std::slice::from_raw_parts(p.0, len as usize));
        windows::Win32::System::Com::CoTaskMemFree(Some(p.0 as *const _));
        Some(s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Two monitors side by side, larger than any H.264 encoder takes.
    #[test]
    fn a_picture_too_large_for_the_encoder_is_recorded_smaller() {
        let _mf = crate::mf::MfSession::new().unwrap();
        let path = std::env::temp_dir().join(format!("stinkshot-fit-{}.mp4", std::process::id()));
        let vp = VideoParams {
            width: 6400,
            height: 2160,
            fps: 30,
            bitrate_kbps: 8000,
        };
        assert!(Encoder::create(&path, &vp, false).is_err());
        let enc = Encoder::create_fitting(&path, &vp, false).unwrap();
        assert_eq!(enc.size, (4096, 1382));
        for i in 0..3 {
            let at = crate::timeline::pts_hns(i, 30);
            enc.write_video(&vec![90; 4096 * 1382 * 3 / 2], at, 333_333)
                .unwrap();
        }
        enc.finalize().unwrap();
        let info = crate::probe(&path);
        let _ = std::fs::remove_file(&path);
        let info = info.unwrap();
        assert_eq!((info.width, info.height), (4096, 1382));
    }
}
