//! Media Foundation source reader helpers: decoding files to BGRA video frames and PCM audio.

use std::path::Path;

use anyhow::{Context, Result, anyhow, bail};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::core::{GUID, HSTRING, Interface};

use crate::mf::{MfSession, pack, unpack};
pub use crate::portable::mfread::*;
use crate::yuv::YuvMatrix;

/// Implemented on this OS (the stand-ins say false).
pub const SUPPORTED: bool = true;

const VIDEO: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
const AUDIO: u32 = MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32;
const ALL: u32 = MF_SOURCE_READER_ALL_STREAMS.0 as u32;
const MEDIASOURCE: u32 = MF_SOURCE_READER_MEDIASOURCE.0 as u32;

/// Hand out what was asked for already and ask the file for nothing more.
const DRAIN: u32 = MF_SOURCE_READER_CONTROLF_DRAIN.0 as u32;

/// How far the reader is ahead of the last sound it gave: one or two packets of 21 ms.
const SOUND_AHEAD_HNS: i64 = 1_000_000;
/// How much earlier than the file a stream is taken to end until its end was seen.
const ENDS_EARLY_HNS: i64 = 10_000_000;

const FLAG_ERROR: u32 = MF_SOURCE_READERF_ERROR.0 as u32;
const FLAG_EOS: u32 = MF_SOURCE_READERF_ENDOFSTREAM.0 as u32;
const FLAG_TYPE_CHANGED: u32 = MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0 as u32;

/// Whether `rows` rows of `row_bytes` bytes, the first at `scan0` and each next one `pitch`
/// bytes further (negative: bottom-up), lie inside the buffer `[start, start + len)`.
fn rows_fit(
    scan0: usize,
    pitch: isize,
    rows: usize,
    row_bytes: usize,
    start: usize,
    len: usize,
) -> bool {
    if rows == 0 {
        return true;
    }
    if pitch.unsigned_abs() < row_bytes {
        return false;
    }
    let span = pitch.unsigned_abs() * (rows - 1);
    let (lowest, highest_end) = if pitch >= 0 {
        (Some(scan0), scan0.checked_add(span + row_bytes))
    } else {
        (scan0.checked_sub(span), scan0.checked_add(row_bytes))
    };
    match (lowest, highest_end, start.checked_add(len)) {
        (Some(lo), Some(hi), Some(end)) => lo >= start && hi <= end,
        _ => false,
    }
}

/// A locked 2D buffer: first scanline, pitch, and the whole allocation. Unlocked on drop.
struct Locked2D {
    buf: IMF2DBuffer2,
    scan0: *mut u8,
    pitch: isize,
    start: *mut u8,
    len: usize,
}

impl Locked2D {
    fn lock(buf: &IMFMediaBuffer) -> Option<Result<Locked2D>> {
        let b2 = buf.cast::<IMF2DBuffer2>().ok()?;
        let mut scan0: *mut u8 = std::ptr::null_mut();
        let mut pitch = 0i32;
        let mut start: *mut u8 = std::ptr::null_mut();
        let mut len = 0u32;
        let locked = unsafe {
            b2.Lock2DSize(
                MF2DBuffer_LockFlags_Read,
                &mut scan0,
                &mut pitch,
                &mut start,
                &mut len,
            )
        };
        Some(match locked {
            Ok(()) if scan0.is_null() || start.is_null() => {
                let _ = unsafe { b2.Unlock2D() };
                Err(anyhow!("null frame pointer"))
            }
            Ok(()) => Ok(Locked2D {
                buf: b2,
                scan0,
                pitch: pitch as isize,
                start,
                len: len as usize,
            }),
            Err(e) => Err(anyhow::Error::new(e).context("Lock2DSize")),
        })
    }

    /// True when `rows` rows of `row_bytes` from `scan0 + offset` (offset in whole rows
    /// times the pitch) lie inside the allocation.
    fn fits(&self, first_row: usize, rows: usize, row_bytes: usize) -> bool {
        let Some(off) = (first_row as isize).checked_mul(self.pitch) else {
            return false;
        };
        let scan = (self.scan0 as usize).wrapping_add_signed(off);
        rows_fit(
            scan,
            self.pitch,
            rows,
            row_bytes,
            self.start as usize,
            self.len,
        )
    }

    /// Row `y` (counted from `scan0`) as a slice of `n` bytes; `fits` must have said yes.
    unsafe fn row(&self, y: usize, n: usize) -> &[u8] {
        unsafe { std::slice::from_raw_parts(self.scan0.offset(y as isize * self.pitch), n) }
    }
}

impl Drop for Locked2D {
    fn drop(&mut self) {
        let _ = unsafe { self.buf.Unlock2D() };
    }
}

/// Copy a decoded RGB32 sample into a tight BGRA buffer (alpha = 255). The rows are checked
/// against the buffer's real size before anything is read: a decoder reporting a frame size
/// its buffer does not hold is an error, not an out-of-bounds read.
pub fn sample_to_bgra(sample: &IMFSample, w: usize, h: usize) -> Result<Vec<u8>> {
    unsafe {
        let buf = sample
            .ConvertToContiguousBuffer()
            .context("ConvertToContiguousBuffer")?;
        let mut out = vec![0u8; w * h * 4];
        if let Some(locked) = Locked2D::lock(&buf) {
            let l = locked?;
            if !l.fits(0, h, w * 4) {
                bail!(
                    "decoded frame buffer too small ({} bytes, pitch {}) for {w}x{h}",
                    l.len,
                    l.pitch
                );
            }
            for y in 0..h {
                out[y * w * 4..(y + 1) * w * 4].copy_from_slice(l.row(y, w * 4));
            }
        } else {
            let mut p: *mut u8 = std::ptr::null_mut();
            let mut cur = 0u32;
            buf.Lock(&mut p, None, Some(&mut cur))
                .context("buffer Lock")?;
            if (cur as usize) < w * h * 4 {
                let _ = buf.Unlock();
                bail!("short frame buffer ({cur} bytes for {w}x{h})");
            }
            std::ptr::copy_nonoverlapping(p, out.as_mut_ptr(), w * h * 4);
            buf.Unlock().context("buffer Unlock")?;
        }
        for px in out.as_chunks_mut::<4>().0 {
            px[3] = 255;
        }
        Ok(out)
    }
}

/// One decoded NV12 frame, valid inside the `read_video_nv12` callback.
pub struct Nv12Frame<'a> {
    pub pts_hns: i64,
    pub dur_hns: i64,
    src: Nv12Src<'a>,
}

enum Nv12Src<'a> {
    /// A 2D buffer: luma rows from `scan0`, chroma rows from row `plane_h`.
    Locked { l: &'a Locked2D, plane_h: usize },
    /// A plain buffer, tightly packed at the decoded size.
    Tight {
        data: &'a [u8],
        dec_w: usize,
        dec_h: usize,
    },
}

impl Nv12Frame<'_> {
    /// Copy the top-left `w` x `h` (even) of the frame into a tight NV12 buffer `dst`
    /// (`w*h*3/2` bytes). Every row is checked against the decoded buffer first.
    pub fn copy_to(&self, dst: &mut [u8], w: usize, h: usize) -> Result<()> {
        if dst.len() < w * h * 3 / 2 {
            bail!("NV12 destination too small");
        }
        let (y_out, uv_out) = dst.split_at_mut(w * h);
        match &self.src {
            Nv12Src::Locked { l, plane_h } => {
                if l.pitch <= 0 || h > *plane_h || !l.fits(0, h, w) || !l.fits(*plane_h, h / 2, w) {
                    bail!(
                        "decoded NV12 buffer ({} bytes, pitch {}, {} rows) does not hold {w}x{h}",
                        l.len,
                        l.pitch,
                        plane_h
                    );
                }
                for y in 0..h {
                    // SAFETY: checked by `fits` above.
                    y_out[y * w..(y + 1) * w].copy_from_slice(unsafe { l.row(y, w) });
                }
                for y in 0..h / 2 {
                    uv_out[y * w..(y + 1) * w].copy_from_slice(unsafe { l.row(plane_h + y, w) });
                }
            }
            Nv12Src::Tight { data, dec_w, dec_h } => {
                let (dw, dh) = (*dec_w, *dec_h);
                if w > dw || h > dh || data.len() < dw * dh + dw * (h / 2).saturating_sub(1) + w {
                    bail!(
                        "decoded NV12 buffer ({} bytes) does not hold {w}x{h}",
                        data.len()
                    );
                }
                for y in 0..h {
                    y_out[y * w..(y + 1) * w].copy_from_slice(&data[y * dw..y * dw + w]);
                }
                let uv = &data[dw * dh..];
                for y in 0..h / 2 {
                    uv_out[y * w..(y + 1) * w].copy_from_slice(&uv[y * dw..y * dw + w]);
                }
            }
        }
        Ok(())
    }
}

/// The most pictures the reader is ahead of the last one it gave. The decoder goes by the number
/// of processors: 12 pictures with one, 15 with two, 18 with four, 30 with twelve.
fn pictures_ahead() -> usize {
    16 + 2 * std::thread::available_parallelism().map_or(16, |n| n.get())
}

/// A stream that is read.
struct Stream {
    id: u32,
    /// Start of the last sample read since the file was opened or the last seek.
    at: Option<i64>,
    /// Start of the last sample there is, once the stream was read to its end.
    last: Option<i64>,
}

impl Stream {
    fn new(id: u32) -> Stream {
        Stream {
            id,
            at: None,
            last: None,
        }
    }

    /// Whether the end of the stream can be on its way, in a file of `duration` whose reader
    /// is `ahead` of what it gave.
    fn near_end(&self, duration: i64, ahead: i64) -> bool {
        let last = self.last.unwrap_or(duration - ENDS_EARLY_HNS);
        self.at.is_some_and(|at| at + ahead >= last)
    }
}

pub struct Reader {
    reader: IMFSourceReader,
    out: VideoOut,
    pub width: u32,
    pub height: u32,
    pub fps: f32,
    pub duration_hns: i64,
    pub has_audio: bool,
    pub has_video: bool,
    /// How the stream's YUV maps to RGB (what it says, else BT.709 limited).
    pub yuv: YuvMatrix,
    /// Size of the decoded buffers. Decoders pad to whole macroblocks (566 wide becomes 576)
    /// and announce it mid-stream; `width`/`height` stay the picture size and frames are
    /// cropped back to it.
    dec_w: u32,
    dec_h: u32,
    streams: Vec<Stream>,
    _session: MfSession,
}

impl Reader {
    /// Open `path`. `video` decodes the first video stream to RGB32; `audio` decodes the
    /// first audio stream to 48 kHz stereo 16-bit PCM.
    pub fn open(path: &Path, video: bool, audio: bool) -> Result<Reader> {
        Self::open_as(path, video.then_some(VideoOut::Bgra), audio)
    }

    /// Like `open`, decoding video (when `video` is set) to the given format.
    pub fn open_as(path: &Path, video: Option<VideoOut>, audio: bool) -> Result<Reader> {
        let session = MfSession::new()?;
        let out = video.unwrap_or(VideoOut::Bgra);
        unsafe {
            let mut attrs: Option<IMFAttributes> = None;
            MFCreateAttributes(&mut attrs, 2)?;
            let attrs = attrs.context("no attributes")?;
            attrs.SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1)?;
            attrs.SetUINT32(&MF_SOURCE_READER_DISABLE_DXVA, 1)?;
            let url = HSTRING::from(path.as_os_str());
            let reader = MFCreateSourceReaderFromURL(&url, &attrs)
                .with_context(|| format!("cannot open {}", path.display()))?;

            let duration_hns = reader
                .GetPresentationAttribute(MEDIASOURCE, &MF_PD_DURATION)
                .ok()
                .and_then(|v: PROPVARIANT| u64::try_from(&v).ok())
                .unwrap_or(0) as i64;

            let native_video = reader.GetNativeMediaType(VIDEO, 0).ok();
            let has_video = native_video.is_some();
            let has_audio = reader.GetNativeMediaType(AUDIO, 0).is_ok();
            let (mut width, mut height, mut fps) = (0, 0, 0.0f32);
            let mut yuv = YuvMatrix::assumed();
            if let Some(nt) = &native_video {
                let (w, h) = unpack(nt.GetUINT64(&MF_MT_FRAME_SIZE).unwrap_or(0));
                width = w;
                height = h;
                let (n, d) = unpack(nt.GetUINT64(&MF_MT_FRAME_RATE).unwrap_or(0));
                if d != 0 {
                    fps = n as f32 / d as f32;
                }
                match nt.GetUINT32(&MF_MT_YUV_MATRIX).map(|m| m as i32) {
                    Ok(m) if m == MFVideoTransferMatrix_BT709.0 => yuv.bt709 = true,
                    Ok(m) if m == MFVideoTransferMatrix_BT601.0 => yuv.bt709 = false,
                    _ => {}
                }
                if let Ok(r) = nt.GetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE) {
                    yuv.full_range = r as i32 == MFNominalRange_0_255.0;
                }
            }

            let mut streams = Vec::new();
            reader.SetStreamSelection(ALL, false)?;
            if video.is_some() && has_video {
                streams.push(Stream::new(VIDEO));
                reader.SetStreamSelection(VIDEO, true)?;
                let t = MFCreateMediaType()?;
                t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
                let (subtype, name) = match out {
                    VideoOut::Bgra => (MFVideoFormat_RGB32, "RGB32"),
                    VideoOut::Nv12 => (MFVideoFormat_NV12, "NV12"),
                };
                t.SetGUID(&MF_MT_SUBTYPE, &subtype)?;
                reader
                    .SetCurrentMediaType(VIDEO, None, &t)
                    .with_context(|| format!("cannot decode video to {name}"))?;
                if let Ok(cur) = reader.GetCurrentMediaType(VIDEO) {
                    let (w, h) = unpack(
                        cur.GetUINT64(&MF_MT_FRAME_SIZE)
                            .unwrap_or(pack(width, height)),
                    );
                    width = w;
                    height = h;
                }
            }
            if audio && has_audio {
                streams.push(Stream::new(AUDIO));
                reader.SetStreamSelection(AUDIO, true)?;
                let t = MFCreateMediaType()?;
                t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
                t.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM)?;
                t.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
                t.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, 48_000)?;
                t.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, 2)?;
                t.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, 4)?;
                t.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, 48_000 * 4)?;
                reader
                    .SetCurrentMediaType(AUDIO, None, &t)
                    .context("cannot decode audio to PCM")?;
            }
            Ok(Reader {
                reader,
                out,
                width,
                height,
                dec_w: width,
                dec_h: height,
                fps,
                duration_hns,
                has_audio,
                has_video,
                yuv,
                streams,
                _session: session,
            })
        }
    }

    /// Go on from the key frame at or before `hns`.
    pub fn seek(&mut self, hns: i64) -> Result<()> {
        // Windows tells the end of a stream some time after its last sample. A seek that
        // overtakes that makes the next read wait forever, so near the end read on until it is
        // told. Elsewhere take in what is on its way; that alone can miss the end.
        for i in 0..self.streams.len() {
            let stream = &self.streams[i];
            if stream.at.is_none() {
                continue;
            }
            let ahead = match stream.id {
                VIDEO => (pictures_ahead() as f64 * 1e7 / f64::from(self.fps.max(1.0))) as i64,
                _ => SOUND_AHEAD_HNS,
            };
            let near = stream.near_end(self.duration_hns, ahead);
            let (id, control) = (stream.id, if near { 0 } else { DRAIN });
            while let Ok(Some(_)) = self.next_sample(id, control) {}
            self.streams[i].at = None;
        }
        unsafe {
            let v = PROPVARIANT::from(hns.max(0));
            self.reader
                .SetCurrentPosition(&GUID::zeroed(), &v)
                .context("seek")
        }
    }

    /// Next decoded sample of `stream` and its time (following decoded-size changes), or None
    /// at the end; with `DRAIN` also when nothing more is on its way.
    fn next_sample(&mut self, stream: u32, control: u32) -> Result<Option<(i64, IMFSample)>> {
        loop {
            let (flags, ts, sample) = self.read(stream, control)?;
            if stream == VIDEO && flags & FLAG_TYPE_CHANGED != 0 {
                unsafe {
                    if let Ok(cur) = self.reader.GetCurrentMediaType(VIDEO) {
                        let (w, h) = unpack(cur.GetUINT64(&MF_MT_FRAME_SIZE).unwrap_or(0));
                        if w > 0 && h > 0 {
                            self.dec_w = w;
                            self.dec_h = h;
                            if self.width == 0 || self.height == 0 {
                                self.width = w;
                                self.height = h;
                            }
                        }
                    }
                }
            }
            let known = self.streams.iter_mut().find(|s| s.id == stream);
            match sample {
                Some(s) => {
                    if let Some(known) = known {
                        known.at = Some(ts);
                    }
                    return Ok(Some((ts, s)));
                }
                None if flags & FLAG_EOS != 0 => {
                    if let Some(known) = known {
                        known.last = known.last.max(known.at);
                    }
                    return Ok(None);
                }
                None if control == DRAIN && flags == 0 => return Ok(None),
                None => continue,
            }
        }
    }

    /// Next decoded NV12 frame (reader opened with `VideoOut::Nv12`), handed to `f` while
    /// its buffer is locked; None at the end of the stream.
    pub fn read_video_nv12<T>(
        &mut self,
        f: impl FnOnce(&Nv12Frame<'_>) -> Result<T>,
    ) -> Result<Option<T>> {
        if self.out != VideoOut::Nv12 {
            bail!("reader was not opened for NV12");
        }
        let Some((ts, sample)) = self.next_sample(VIDEO, 0)? else {
            return Ok(None);
        };
        let (dec_w, dec_h) = (self.dec_w as usize, self.dec_h as usize);
        unsafe {
            let dur = sample.GetSampleDuration().unwrap_or(0);
            let buf = sample
                .ConvertToContiguousBuffer()
                .context("ConvertToContiguousBuffer")?;
            if let Some(locked) = Locked2D::lock(&buf) {
                let l = locked?;
                let frame = Nv12Frame {
                    pts_hns: ts,
                    dur_hns: dur,
                    src: Nv12Src::Locked {
                        l: &l,
                        plane_h: dec_h,
                    },
                };
                return f(&frame).map(Some);
            }
            let mut p: *mut u8 = std::ptr::null_mut();
            let mut cur = 0u32;
            buf.Lock(&mut p, None, Some(&mut cur))
                .context("buffer Lock")?;
            if p.is_null() {
                let _ = buf.Unlock();
                bail!("null frame pointer");
            }
            let frame = Nv12Frame {
                pts_hns: ts,
                dur_hns: dur,
                src: Nv12Src::Tight {
                    data: std::slice::from_raw_parts(p, cur as usize),
                    dec_w,
                    dec_h,
                },
            };
            let r = f(&frame);
            let _ = buf.Unlock();
            r.map(Some)
        }
    }

    /// Next decoded video frame, or None at the end of the stream.
    pub fn read_video(&mut self) -> Result<Option<VideoFrame>> {
        if self.out != VideoOut::Bgra {
            bail!("reader was opened for NV12");
        }
        let Some((ts, sample)) = self.next_sample(VIDEO, 0)? else {
            return Ok(None);
        };
        let dur = unsafe { sample.GetSampleDuration() }.unwrap_or(0);
        let decoded = sample_to_bgra(&sample, self.dec_w as usize, self.dec_h as usize)?;
        let bgra = crop_bgra(
            decoded,
            self.dec_w as usize,
            self.dec_h as usize,
            self.width as usize,
            self.height as usize,
        );
        Ok(Some(VideoFrame {
            pts_hns: ts,
            dur_hns: dur,
            bgra,
        }))
    }

    /// Next decoded audio chunk, or None at the end of the stream.
    pub fn read_audio(&mut self) -> Result<Option<AudioChunk>> {
        let Some((ts, sample)) = self.next_sample(AUDIO, 0)? else {
            return Ok(None);
        };
        unsafe {
            let buf = sample.ConvertToContiguousBuffer().context("audio buffer")?;
            let mut p: *mut u8 = std::ptr::null_mut();
            let mut cur = 0u32;
            buf.Lock(&mut p, None, Some(&mut cur))
                .context("audio lock")?;
            let pcm = std::slice::from_raw_parts(p, cur as usize).to_vec();
            buf.Unlock().ok();
            let dur = sample
                .GetSampleDuration()
                .unwrap_or((pcm.len() as i64 / 4) * 10_000_000 / 48_000);
            Ok(Some(AudioChunk {
                pts_hns: ts,
                dur_hns: dur,
                pcm,
            }))
        }
    }

    fn read(&mut self, stream: u32, control: u32) -> Result<(u32, i64, Option<IMFSample>)> {
        let mut flags = 0u32;
        let mut ts = 0i64;
        let mut sample: Option<IMFSample> = None;
        unsafe {
            self.reader
                .ReadSample(
                    stream,
                    control,
                    None,
                    Some(&mut flags),
                    Some(&mut ts),
                    Some(&mut sample),
                )
                .map_err(|e| anyhow!("ReadSample failed: {e}"))?;
        }
        if flags & FLAG_ERROR != 0 {
            bail!("ReadSample failed");
        }
        Ok((flags, ts, sample))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mf::ComGuard;
    use crate::testing::{Clip, Tone};
    use std::path::PathBuf;
    use std::sync::mpsc::channel;
    use std::time::Duration;

    /// A small silent clip in the temp folder, removed when dropped.
    struct TempClip(PathBuf);

    impl TempClip {
        /// `frames` pictures at 30 a second and `samples` of sound.
        fn new(name: &str, frames: u32, samples: u32) -> TempClip {
            let file = format!("ss-seek-{name}-{}.mp4", std::process::id());
            let path = std::env::temp_dir().join(file);
            let clip = Clip {
                width: 160,
                height: 96,
                fps: 30,
                frames,
                sound: Some(Tone {
                    samples,
                    loudness: 0,
                }),
            };
            clip.write(&path, |_| vec![90; 160 * 96 * 4]).unwrap();
            TempClip(path)
        }
    }

    impl Drop for TempClip {
        fn drop(&mut self) {
            std::fs::remove_file(&self.0).ok();
        }
    }

    /// Seek to the start again and again with `left(round)` samples still to come.
    fn seeks_go_on(clip: &TempClip, stream: u32, left: impl Fn(usize) -> usize + Send + 'static) {
        const ROUNDS: usize = 60;
        let (tx, rx) = channel();
        let file = clip.0.clone();
        // On a thread of its own: a read that hangs cannot be called off.
        std::thread::spawn(move || {
            let _com = ComGuard::new();
            let mut rd = Reader::open(&file, stream == VIDEO, stream == AUDIO).unwrap();
            let mut all = 0;
            while rd.next_sample(stream, 0).unwrap().is_some() {
                all += 1;
            }
            for round in 0..ROUNDS {
                rd.seek(0).unwrap();
                for _ in left(round)..all {
                    assert!(rd.next_sample(stream, 0).unwrap().is_some());
                }
                tx.send(round).unwrap();
            }
        });
        for round in 0..ROUNDS {
            // A hang is for good. On a PC with no processor time to spare one round took 21 s.
            assert_eq!(rx.recv_timeout(Duration::from_secs(120)), Ok(round));
        }
    }

    /// A seek that overtook the end of the file made the next read wait forever now and then,
    /// most likely from where the reader has just asked for the end: the last sound but one.
    #[test]
    fn a_seek_from_the_end_always_goes_on() {
        seeks_go_on(&TempClip::new("sound", 8, 9_600), AUDIO, |_| 1);
    }

    /// The same for the picture, where that place is as far from the end as the reader is ahead.
    #[test]
    fn a_seek_from_the_last_pictures_always_goes_on() {
        let frames = pictures_ahead() + 10;
        let clip = TempClip::new("video", frames as u32, 9_600);
        let ahead = {
            let _com = ComGuard::new();
            let mut rd = Reader::open(&clip.0, true, false).unwrap();
            rd.next_sample(VIDEO, 0).unwrap().unwrap();
            let mut n = 0;
            // A drain does not wait for the decoder.
            for _ in 0..20 {
                std::thread::sleep(Duration::from_millis(5));
                while rd.next_sample(VIDEO, DRAIN).unwrap().is_some() {
                    n += 1;
                }
            }
            n
        };
        assert!((2..pictures_ahead()).contains(&ahead), "{ahead} ahead");
        seeks_go_on(&clip, VIDEO, move |round| ahead - 1 + round % 3);
    }

    /// The two tests above need luck to fail. This one does not: near the end a seek reads on
    /// to it, elsewhere it does not.
    #[test]
    fn a_seek_waits_for_the_end_only_near_it() {
        let _com = ComGuard::new();
        // Longer than the reader is ahead and a stream may end early.
        let frames = pictures_ahead() as u32 + 60;
        let clip = TempClip::new("near", frames, frames * 1_600);
        for (stream, ahead) in [(VIDEO, pictures_ahead()), (AUDIO, 4)] {
            let open = || Reader::open(&clip.0, stream == VIDEO, stream == AUDIO).unwrap();
            let mut rd = open();
            let mut times = Vec::new();
            while let Some((at, _)) = rd.next_sample(stream, 0).unwrap() {
                times.push(at);
            }
            let last = times.last().copied();
            assert_eq!(rd.streams[0].last, last);
            // Samples left, and whether a new reader reads on from there.
            for (left, reads_on) in [(1, true), (ahead, true), (times.len() - 1, false)] {
                let mut rd = open();
                for _ in left..times.len() {
                    rd.next_sample(stream, 0).unwrap().unwrap();
                }
                rd.seek(0).unwrap();
                assert_eq!(rd.streams[0].last, last.filter(|_| reads_on), "{left} left");
                assert_eq!(
                    rd.next_sample(stream, 0).unwrap().map(|s| s.0),
                    Some(times[0])
                );
            }
        }
    }

    /// A sound track shorter than the picture ends before the file does.
    #[test]
    fn a_known_end_counts_and_not_the_length_of_the_file() {
        let mut s = Stream::new(AUDIO);
        let (file, ahead) = (100_000_000, 1_000_000);
        assert!(!s.near_end(file, ahead));
        s.at = Some(30_000_000);
        assert!(!s.near_end(file, ahead));
        s.last = Some(30_200_000);
        assert!(s.near_end(file, ahead));
        s.last = Some(99_800_000);
        s.at = Some(95_000_000);
        assert!(!s.near_end(file, ahead));
        s.last = None;
        assert!(s.near_end(file, ahead));
    }

    #[test]
    fn rows_must_lie_inside_the_buffer() {
        // 4 rows of 16 bytes at pitch 20 starting at 1000: last row ends at 1000 + 60 + 16.
        assert!(rows_fit(1000, 20, 4, 16, 1000, 76));
        assert!(!rows_fit(1000, 20, 4, 16, 1000, 75));
        // Starting before the buffer.
        assert!(!rows_fit(990, 20, 4, 16, 1000, 200));
        // Pitch smaller than a row.
        assert!(!rows_fit(1000, 8, 4, 16, 1000, 200));
        // Bottom-up: scan0 is the top row at the end of the buffer.
        assert!(rows_fit(1060, -20, 4, 16, 1000, 76));
        assert!(!rows_fit(1060, -20, 4, 16, 1001, 75));
        assert!(!rows_fit(1061, -20, 4, 16, 1000, 76));
        // No rows always fit; huge values do not overflow.
        assert!(rows_fit(0, 0, 0, 16, 1000, 0));
        assert!(!rows_fit(usize::MAX - 10, 20, 4, 16, 0, usize::MAX));
        assert!(!rows_fit(10, -20, 4, 16, 0, 100));
    }
}
