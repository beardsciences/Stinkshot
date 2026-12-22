//! Reading and editing finished recordings: probe, thumbnails, frame_at, trim.

use std::ops::Range;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use stinkshot_core::Rgba;

use crate::convert::fit_within;
use crate::encoder::{Encoder, VideoParams};
use crate::frames::{FrameReader, RawFrame};
use crate::mf::{MfSession, duration_to_hns, hns_to_duration};
use crate::mfread::{AudioChunk, Reader, VideoOut};
use crate::parts::Parts;
use crate::{MediaInfo, timeline::pts_hns};

pub fn probe(input: &Path) -> Result<MediaInfo> {
    let rd = Reader::open(input, false, false)?;
    if !rd.has_video {
        bail!("{} has no video stream", input.display());
    }
    Ok(MediaInfo {
        duration: hns_to_duration(rd.duration_hns),
        width: rd.width,
        height: rd.height,
        fps: rd.fps,
        has_audio: rd.has_audio,
    })
}

pub fn bgra_to_rgba(mut v: Vec<u8>) -> Vec<u8> {
    for p in v.as_chunks_mut::<4>().0 {
        p.swap(0, 2);
    }
    v
}

/// The picture on screen at `hns`, at most `max_height` tall (0 = full size).
fn picture_at(rd: &mut FrameReader, hns: i64, max_height: u32, raw: &mut RawFrame) -> Result<Rgba> {
    rd.read_at(hns, raw)?;
    let (w, h) = rd.size();
    let (w, h) = fit_within(w, h, 0, max_height);
    Ok(Rgba::from_raw(w, h, rd.rgba(raw, w, h)))
}

/// Filmstrip cells up to this long (100 ns) are read one after the other: going back to a key
/// frame for each would decode more.
const READ_THROUGH_HNS: i64 = 7_000_000;

/// A filmstrip: `count` pictures, `height` px tall, one from each equal part of the file.
///
/// Recordings have a key frame every 2 s, so the picture in the middle of a part costs about
/// a second of decoding. Any picture of the part will do: in a long file the first one after
/// the key frame is taken, a short file is read through once.
pub fn thumbnails(input: &Path, count: usize, height: u32) -> Result<Vec<Rgba>> {
    if count == 0 {
        return Ok(Vec::new());
    }
    let mut rd = FrameReader::open(input)?;
    let (w, h) = rd.size();
    let (w, h) = fit_within(w, h, 0, height);
    let mut raw = RawFrame::default();
    // `raw` has a picture, not only the times of one that was passed over.
    let mut have = false;
    let dur = rd.duration_hns().max(1);
    let part = dur / count as i64;
    let mut out = Vec::with_capacity(count);
    for i in 0..count as i64 {
        let middle = dur * (2 * i + 1) / (2 * count as i64);
        let from = if part <= READ_THROUGH_HNS {
            middle
        } else {
            rd.seek(middle)?;
            have = false;
            middle - part / 2
        };
        while !have || raw.end <= from {
            match rd.read(&mut raw, |_, end| end > from)? {
                Some(wanted) => have = wanted,
                // The sound can go on after the last picture.
                None => {
                    rd.read_at(middle, &mut raw)?;
                    have = true;
                    break;
                }
            }
        }
        out.push(Rgba::from_raw(w, h, rd.rgba(&raw, w, h)));
    }
    Ok(out)
}

/// Single frame at `at`.
pub fn frame_at(input: &Path, at: Duration, max_height: u32) -> Result<Rgba> {
    let mut rd = FrameReader::open(input)?;
    let raw = &mut RawFrame::default();
    picture_at(&mut rd, duration_to_hns(at), max_height, raw)
}

/// Bitrate for the trimmed copy of a `size` byte file: what the original needed, but enough
/// for the picture. A mostly still recording is small because its frames repeat; at its
/// average rate the moment something moves would turn to mush.
fn trim_bitrate_kbps(size: u64, duration_hns: i64, (w, h, fps): (u32, u32, u32)) -> u32 {
    let secs = (duration_hns as f64 / 1e7).max(1.0);
    let source = (size as f64 * 8.0 / secs / 1000.0) as u32;
    // 0.05 bits per pixel: 3 Mbit/s for 1080p at 30 fps, 12.4 for 4K.
    let floor = (f64::from(w) * f64::from(h) * f64::from(fps) * 0.05 / 1000.0) as u32;
    source.clamp(floor.clamp(2000, 30_000), 60_000)
}

fn temp_for(output: &Path) -> PathBuf {
    let stem = output
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "trim".into());
    // Hidden (leading dot): the History rescan skips it, so a trim cut short (or still
    // running) never shows up as a broken video.
    output.with_file_name(format!(".{stem}.trim.tmp.mp4"))
}

/// Write the `keep` parts one after the other to `output`, re-encoding video (frame accurate)
/// and audio.
pub fn trim(
    input: &Path,
    output: &Path,
    keep: &[Range<Duration>],
    progress: &dyn Fn(f32),
) -> Result<()> {
    if let (Ok(a), Ok(b)) = (std::fs::canonicalize(input), std::fs::canonicalize(output))
        && a == b
    {
        bail!("trim output must differ from the input file");
    }
    let _s = MfSession::new()?;
    // NV12 straight from the decoder into the encoder: no RGB round trip.
    let mut rd = Reader::open_as(input, Some(VideoOut::Nv12), true)?;
    if !rd.has_video {
        bail!("{} has no video stream", input.display());
    }
    let w = rd.width & !1;
    let h = rd.height & !1;
    if w < 2 || h < 2 {
        bail!("video is too small");
    }
    let fps = if rd.fps >= 1.0 {
        rd.fps.round() as u32
    } else {
        30
    }
    .clamp(1, 120);
    let parts = Parts::new(keep, rd.duration_hns)?;
    let size = std::fs::metadata(input).map(|m| m.len()).unwrap_or(0);
    let bitrate_kbps = trim_bitrate_kbps(size, rd.duration_hns, (w, h, fps));

    if let Some(p) = output.parent()
        && !p.as_os_str().is_empty()
    {
        std::fs::create_dir_all(p).ok();
    }
    let temp = temp_for(output);
    let _ = std::fs::remove_file(&temp);
    let result = (|| -> Result<()> {
        let enc = Encoder::create(
            &temp,
            &VideoParams {
                width: w,
                height: h,
                fps,
                bitrate_kbps,
            },
            rd.has_audio,
        )?;
        let one_frame = pts_hns(1, fps);
        let total = parts.total();
        let mut written_video = 0u64;

        enum Step {
            Skip,
            End,
            /// Written; the frame's pts and end.
            Wrote(i64, i64),
        }
        // Where the part begins in the output.
        let mut base = 0;
        for (i, part) in parts.iter().enumerate() {
            rd.seek(part.start)?;
            let mut sound = PartSound {
                base,
                part: part.clone(),
                joined: (i > 0, i + 1 < parts.len()),
                pending: None,
                done: !rd.has_audio,
            };
            loop {
                let step = rd.read_video_nv12(|frame| {
                    let dur = if frame.dur_hns > 0 {
                        frame.dur_hns
                    } else {
                        one_frame
                    };
                    let (from, until) = (frame.pts_hns, frame.pts_hns + dur);
                    if until <= part.start {
                        return Ok(Step::Skip);
                    }
                    if from >= part.end {
                        return Ok(Step::End);
                    }
                    let shown = from.max(part.start);
                    let d = (until.min(part.end) - shown).max(1);
                    enc.write_video_with(base + shown - part.start, d, |dst, _| {
                        frame.copy_to(dst, w as usize, h as usize)
                    })?;
                    Ok(Step::Wrote(from, until))
                })?;
                let (pts, until) = match step {
                    None | Some(Step::End) => break,
                    Some(Step::Skip) => continue,
                    Some(Step::Wrote(pts, until)) => (pts, until),
                };
                written_video += 1;
                sound.pump(&mut rd, &enc, Some(until))?;
                if let Some(total) = total {
                    let at = base + pts - part.start;
                    progress((at as f32 / total as f32).clamp(0.0, 1.0) * 0.98);
                }
            }
            sound.pump(&mut rd, &enc, None)?;
            base = base.saturating_add(part.end - part.start);
        }
        if written_video == 0 {
            bail!("the selected range contains no video frames");
        }
        enc.finalize()?;
        Ok(())
    })();
    match result {
        Ok(()) => {
            if output.exists() {
                let _ = std::fs::remove_file(output);
            }
            std::fs::rename(&temp, output)
                .with_context(|| format!("cannot write {}", output.display()))?;
            progress(1.0);
            Ok(())
        }
        Err(e) => {
            let _ = std::fs::remove_file(&temp);
            Err(e)
        }
    }
}

/// The sound of one kept part on its way to the output.
struct PartSound {
    /// Where the part begins in the output, 100 ns.
    base: i64,
    part: Range<i64>,
    /// Another part comes right before and right after it.
    joined: (bool, bool),
    pending: Option<AudioChunk>,
    done: bool,
}

/// Sample frames in `hns`.
fn samples(hns: i64) -> usize {
    (hns.max(0) as u128 * 48_000 / 10_000_000) as usize
}

impl PartSound {
    /// Write the sound that starts before `until` (None = to the end of the part).
    fn pump(&mut self, rd: &mut Reader, enc: &Encoder, until: Option<i64>) -> Result<()> {
        let Range { start, end } = self.part;
        while !self.done {
            let mut chunk = match self.pending.take() {
                Some(c) => c,
                None => match rd.read_audio()? {
                    Some(c) => c,
                    None => {
                        self.done = true;
                        break;
                    }
                },
            };
            if until.is_some_and(|limit| chunk.pts_hns >= limit) {
                self.pending = Some(chunk);
                break;
            }
            if chunk.pts_hns >= end {
                self.done = true;
                break;
            }
            let chunk_end = chunk.pts_hns + chunk.dur_hns;
            if chunk_end <= start {
                continue;
            }
            // Trim head and tail to the part, on whole 4-byte frames.
            let all = chunk.pcm.len() / 4;
            let skip = samples(start - chunk.pts_hns).min(all);
            let keep_end = all.saturating_sub(samples(chunk_end - end));
            if keep_end <= skip {
                continue;
            }
            let pcm = &mut chunk.pcm[skip * 4..keep_end * 4];
            let at = chunk.pts_hns.max(start) - start;
            fade(pcm, samples(at), samples(end - start), self.joined);
            let dur = ((keep_end - skip) as u128 * 10_000_000 / 48_000) as i64;
            enc.write_audio(pcm, self.base + at, dur)?;
        }
        Ok(())
    }
}

/// Soften the ends of a part of `len` sample frames where another part joins it (before,
/// after), over 5 ms: a cut in the middle of a sound clicks. `pcm` (16-bit stereo) starts
/// `at` frames into the part.
fn fade(pcm: &mut [u8], at: usize, len: usize, (before, after): (bool, bool)) {
    const RAMP: usize = 240;
    let inside = |n: usize| (!before || n >= RAMP) && (!after || n + RAMP < len);
    let frames = pcm.len() / 4;
    if inside(at) && inside(at + frames.saturating_sub(1)) {
        return;
    }
    for (n, frame) in (at..).zip(pcm.as_chunks_mut::<4>().0) {
        let up = if before { n } else { RAMP };
        let down = if after {
            len.saturating_sub(n + 1)
        } else {
            RAMP
        };
        let gain = up.min(down).min(RAMP) as i32;
        let [a, b, c, d] = *frame;
        let [l, r] = [[a, b], [c, d]]
            .map(|s| (i32::from(i16::from_le_bytes(s)) * gain / RAMP as i32) as i16);
        let ([a, b], [c, d]) = (l.to_le_bytes(), r.to_le_bytes());
        *frame = [a, b, c, d];
    }
}

#[cfg(test)]
mod fade_tests {
    use super::fade;

    fn loud(frames: usize) -> Vec<u8> {
        1000i16.to_le_bytes().repeat(frames * 2)
    }

    fn left(pcm: &[u8]) -> Vec<i16> {
        let frames = pcm.as_chunks::<4>().0;
        assert!(frames.iter().all(|f| f[..2] == f[2..]));
        frames
            .iter()
            .map(|f| i16::from_le_bytes([f[0], f[1]]))
            .collect()
    }

    #[test]
    fn only_joined_ends_are_softened() {
        let mut pcm = loud(2000);
        fade(&mut pcm, 0, 2000, (false, false));
        assert_eq!(pcm, loud(2000));
        fade(&mut pcm, 0, 2000, (true, false));
        let l = left(&pcm);
        assert_eq!((l[0], l[120], l[240], l[1999]), (0, 500, 1000, 1000));
        let mut pcm = loud(2000);
        fade(&mut pcm, 0, 2000, (false, true));
        let l = left(&pcm);
        assert_eq!((l[0], l[1759], l[1879], l[1999]), (1000, 1000, 500, 0));
    }

    /// The sound comes in chunks: together they are faded like one.
    #[test]
    fn chunks_fade_like_the_whole() {
        let mut whole = loud(700);
        fade(&mut whole, 0, 700, (true, true));
        let mut parts = loud(700);
        for (k, c) in parts.chunks_mut(170 * 4).enumerate() {
            fade(c, k * 170, 700, (true, true));
        }
        assert_eq!(parts, whole);
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use crate::convert::bgra_to_nv12;

    fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("stinkshot-media-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// Frame `i` of a synthetic clip: color gradients plus a block moving one step a frame.
    fn picture(i: u32, w: usize, h: usize) -> Vec<u8> {
        let mut px = vec![0u8; w * h * 4];
        for y in 0..h {
            for x in 0..w {
                let o = (y * w + x) * 4;
                let block = (x / 16) as u32 == i % (w as u32 / 16) && y < h / 3;
                let (b, g, r) = if block {
                    (250, 250, 250)
                } else {
                    (
                        (x * 255 / w) as u8,
                        (y * 255 / h) as u8,
                        90 + (i % 60) as u8,
                    )
                };
                px[o..o + 4].copy_from_slice(&[b, g, r, 255]);
            }
        }
        px
    }

    /// Encode `secs` seconds at 30 fps with a 440 Hz tone; every third frame repeats the
    /// previous one through `repeat_video`.
    fn make_clip(path: &Path, w: u32, h: u32, secs: u32) {
        let enc = Encoder::create(
            path,
            &VideoParams {
                width: w,
                height: h,
                fps: 30,
                bitrate_kbps: 8000,
            },
            true,
        )
        .unwrap();
        let mut nv12 = vec![0u8; (w * h * 3 / 2) as usize];
        for i in 0..secs * 30 {
            let pts = pts_hns(i as u64, 30);
            let dur = pts_hns(i as u64 + 1, 30) - pts;
            if i % 3 == 2 {
                assert!(enc.repeat_video(pts, dur).unwrap());
            } else {
                bgra_to_nv12(
                    &picture(i, w as usize, h as usize),
                    w as usize * 4,
                    w as usize,
                    h as usize,
                    &mut nv12,
                );
                enc.write_video(&nv12, pts, dur).unwrap();
            }
        }
        let mut pcm = Vec::new();
        for n in 0..48_000 * secs {
            let s = ((n as f32 * 440.0 * std::f32::consts::TAU / 48_000.0).sin() * 8000.0) as i16;
            pcm.extend_from_slice(&s.to_le_bytes());
            pcm.extend_from_slice(&s.to_le_bytes());
        }
        for (k, chunk) in pcm.chunks(48_000 * 4 / 10).enumerate() {
            let frames = chunk.len() as i64 / 4;
            enc.write_audio(chunk, k as i64 * 1_000_000, frames * 10_000_000 / 48_000)
                .unwrap();
        }
        enc.finalize().unwrap();
        assert!(enc.frame_buffers() <= 8);
    }

    fn frames(path: &Path) -> Vec<(i64, Vec<u8>)> {
        let mut out = Vec::new();
        crate::decode_all(
            path,
            Some(&mut |f: crate::DecodedFrame<'_>| out.push((f.pts_hns, f.bgra.to_vec()))),
            None,
        )
        .unwrap();
        out
    }

    fn mean_abs_diff(a: &[u8], b: &[u8]) -> f64 {
        let s: u64 = a
            .iter()
            .zip(b)
            .map(|(x, y)| (*x as i32 - *y as i32).unsigned_abs() as u64)
            .sum();
        s as f64 / a.len() as f64
    }

    /// Trim through the NV12 path on clips whose decoded buffers are padded (566x318 decodes
    /// into 576x320) and not: the trimmed frames must match the source frames (a misplaced
    /// chroma plane or row would show as a large difference), with the right length, and
    /// keep audio.
    /// `cargo test -p stinkshot-record --release --lib trim_nv12 -- --ignored --nocapture`
    #[test]
    #[ignore = "encodes and decodes video with Media Foundation"]
    fn trim_nv12_matches_the_source() {
        let _mf = MfSession::new().unwrap();
        for (w, h) in [(566u32, 318u32), (1280, 720)] {
            let dir = temp(&format!("{w}x{h}"));
            let src = dir.join("src.mp4");
            let out = dir.join("out.mp4");
            make_clip(&src, w, h, 3);
            let t = std::time::Instant::now();
            trim(
                &src,
                &out,
                &[Duration::from_secs(1)..Duration::from_secs(2)],
                &|_| {},
            )
            .unwrap();
            let took = t.elapsed();
            let info = probe(&out).unwrap();
            assert_eq!((info.width, info.height), (w & !1, h & !1));
            assert!(
                (info.duration.as_secs_f64() - 1.0).abs() < 0.07,
                "{:?}",
                info.duration
            );
            assert!(info.has_audio);
            let a = frames(&src);
            let b = frames(&out);
            assert!((29..=31).contains(&b.len()), "{} frames", b.len());
            let mut worst = 0.0f64;
            for (pts, px) in &b {
                // Same picture in the source: the frame on screen at pts + 1 s.
                let at = pts + 10_000_000;
                let (_, s) = a.iter().rev().find(|(p, _)| *p <= at + 1000).unwrap();
                worst = worst.max(mean_abs_diff(s, px));
            }
            println!("{w}x{h}: trim took {took:?}, worst mean abs diff vs source {worst:.2}");
            assert!(
                worst < 4.0,
                "trimmed frames differ from the source ({worst:.2})"
            );
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    /// The trim video path before NV12 decoding (RGB32 through the video processor, then
    /// back to NV12), video only: the "before" of `bench_trim`.
    fn trim_video_rgb_reference(input: &Path, output: &Path, start: i64, end: i64) {
        let mut rd = Reader::open(input, true, false).unwrap();
        let (w, h) = (rd.width & !1, rd.height & !1);
        let enc = Encoder::create(
            output,
            &VideoParams {
                width: w,
                height: h,
                fps: 30,
                bitrate_kbps: 8000,
            },
            false,
        )
        .unwrap();
        rd.seek(start).unwrap();
        let mut nv12 = vec![0u8; (w * h * 3 / 2) as usize];
        let stride = rd.width as usize * 4;
        while let Some(f) = rd.read_video().unwrap() {
            if f.pts_hns + f.dur_hns <= start {
                continue;
            }
            if f.pts_hns >= end {
                break;
            }
            bgra_to_nv12(&f.bgra, stride, w as usize, h as usize, &mut nv12);
            enc.write_video(&nv12, f.pts_hns - start, f.dur_hns.max(1))
                .unwrap();
        }
        enc.finalize().unwrap();
    }

    /// `cargo test -p stinkshot-record --release --lib bench_trim -- --ignored --nocapture`
    #[test]
    #[ignore = "benchmark; encodes and decodes video with Media Foundation"]
    fn bench_trim() {
        let _mf = MfSession::new().unwrap();
        for (w, h) in [(1920u32, 1080u32), (2560, 1440)] {
            let dir = temp(&format!("bench-{w}x{h}"));
            let src = dir.join("src.mp4");
            make_clip(&src, w, h, 8);
            let (s, e) = (Duration::from_secs(1), Duration::from_secs(7));
            let mut old = Vec::new();
            let mut new = Vec::new();
            for i in 0..3 {
                let o = dir.join(format!("old{i}.mp4"));
                let t = std::time::Instant::now();
                trim_video_rgb_reference(&src, &o, duration_to_hns(s), duration_to_hns(e));
                old.push(t.elapsed().as_secs_f64());
                let n = dir.join(format!("new{i}.mp4"));
                let t = std::time::Instant::now();
                trim(&src, &n, &[s..e], &|_| {}).unwrap();
                new.push(t.elapsed().as_secs_f64());
            }
            old.sort_by(f64::total_cmp);
            new.sort_by(f64::total_cmp);
            println!(
                "{w}x{h}, 6 s at 30 fps: old RGB path (video only) median {:.2} s, new NV12 trim (video + audio) median {:.2} s",
                old[1], new[1]
            );
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
}
