//! Reading and editing finished recordings: probe, thumbnails, frame_at, trim.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use stinkshot_core::Rgba;

use crate::convert::fit_within;
use crate::encoder::{Encoder, VideoParams};
use crate::frames::{FrameReader, RawFrame};
use crate::mf::{MfSession, duration_to_hns, hns_to_duration};
use crate::mfread::{AudioChunk, Reader, VideoOut};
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

/// Cut [start, end) into `output`, re-encoding video (frame accurate) and audio.
pub fn trim(
    input: &Path,
    output: &Path,
    start: Duration,
    end: Duration,
    progress: &dyn Fn(f32),
) -> Result<()> {
    if end <= start {
        bail!("trim range is empty");
    }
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
        let start_h = duration_to_hns(start);
        let end_h = duration_to_hns(end);
        rd.seek(start_h)?;
        let mut pending_audio: Option<AudioChunk> = None;
        let mut audio_done = !rd.has_audio;
        let one_frame = pts_hns(1, fps);
        let mut written_video = 0u64;
        let span = (end_h - start_h) as f32;

        enum Step {
            Skip,
            End,
            /// Written; the frame's pts and end.
            Wrote(i64, i64),
        }
        loop {
            let step = rd.read_video_nv12(|frame| {
                let dur = if frame.dur_hns > 0 {
                    frame.dur_hns
                } else {
                    one_frame
                };
                if frame.pts_hns + dur <= start_h {
                    return Ok(Step::Skip);
                }
                if frame.pts_hns >= end_h {
                    return Ok(Step::End);
                }
                let t = (frame.pts_hns - start_h).max(0);
                let d = dur.min(end_h - frame.pts_hns.max(start_h));
                enc.write_video_with(t, d.max(1), |dst, _| {
                    frame.copy_to(dst, w as usize, h as usize)
                })?;
                Ok(Step::Wrote(frame.pts_hns, frame.pts_hns + dur))
            })?;
            let (pts, until) = match step {
                None | Some(Step::End) => break,
                Some(Step::Skip) => continue,
                Some(Step::Wrote(pts, until)) => (pts, until),
            };
            written_video += 1;
            pump_audio(
                &mut rd,
                &enc,
                &mut pending_audio,
                &mut audio_done,
                start_h,
                end_h,
                Some(until),
            )?;
            progress(((pts - start_h) as f32 / span).clamp(0.0, 1.0) * 0.98);
        }
        if written_video == 0 {
            bail!("the selected range contains no video frames");
        }
        pump_audio(
            &mut rd,
            &enc,
            &mut pending_audio,
            &mut audio_done,
            start_h,
            end_h,
            None,
        )?;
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

/// Write audio chunks whose start is before `until_abs` (None = to the end of the range).
fn pump_audio(
    rd: &mut Reader,
    enc: &Encoder,
    pending: &mut Option<AudioChunk>,
    done: &mut bool,
    start_h: i64,
    end_h: i64,
    until_abs: Option<i64>,
) -> Result<()> {
    while !*done {
        let chunk = match pending.take() {
            Some(c) => c,
            None => match rd.read_audio()? {
                Some(c) => c,
                None => {
                    *done = true;
                    break;
                }
            },
        };
        if let Some(limit) = until_abs
            && chunk.pts_hns >= limit
        {
            *pending = Some(chunk);
            break;
        }
        if chunk.pts_hns >= end_h {
            *done = true;
            break;
        }
        let chunk_end = chunk.pts_hns + chunk.dur_hns;
        if chunk_end <= start_h {
            continue;
        }
        // Trim head/tail to the range, on whole 4-byte frames.
        let frames_total = chunk.pcm.len() / 4;
        let to_frames = |hns: i64| (hns.max(0) as u128 * 48_000 / 10_000_000) as usize;
        let skip = if chunk.pts_hns < start_h {
            to_frames(start_h - chunk.pts_hns).min(frames_total)
        } else {
            0
        };
        let keep_end = if chunk_end > end_h {
            frames_total.saturating_sub(to_frames(chunk_end - end_h))
        } else {
            frames_total
        };
        if keep_end <= skip {
            continue;
        }
        let pcm = &chunk.pcm[skip * 4..keep_end * 4];
        let pts = chunk.pts_hns.max(start_h) - start_h;
        let dur = ((keep_end - skip) as u128 * 10_000_000 / 48_000) as i64;
        enc.write_audio(pcm, pts, dur)?;
    }
    Ok(())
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
                Duration::from_millis(1000),
                Duration::from_millis(2000),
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
                trim(&src, &n, s, e, &|_| {}).unwrap();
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
