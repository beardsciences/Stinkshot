//! A video's pictures in file order, converting to RGB only the ones that are shown.
//!
//! Frames are read as NV12, the decoder's own format, so a frame that is passed over costs
//! its decoding and nothing else. The colours are converted here with the matrix the file
//! names (`yuv`): Windows' own conversion takes every small video for BT.601 and shifts its
//! colours. What the decoder does not give as NV12 (10-bit video) comes as RGB32 through the
//! Windows video processor.

use std::path::Path;

use anyhow::{Result, bail};

use crate::convert::scale_4ch;
use crate::media::bgra_to_rgba;
use crate::mf::hns_to_duration;
use crate::mfread::{Reader, VideoOut};
use crate::yuv::nv12_to_rgba;

pub struct FrameReader {
    rd: Reader,
    nv12: bool,
    /// Length of a frame that does not say, 100 ns.
    frame_hns: i64,
}

/// One frame as the decoder gave it; `FrameReader::rgba` makes a picture of it. Reading into
/// the same one again reuses its memory.
#[derive(Default)]
pub struct RawFrame {
    /// Time span on screen, 100 ns.
    pub start: i64,
    pub end: i64,
    /// Tight NV12 of the even size, or BGRA.
    px: Vec<u8>,
}

impl FrameReader {
    pub fn open(path: &Path) -> Result<FrameReader> {
        let (rd, nv12) = match Reader::open_as(path, Some(VideoOut::Nv12), false) {
            Ok(r) => (r, true),
            Err(e) => {
                log::debug!("NV12 decode refused ({e:#}), using RGB32");
                (Reader::open_as(path, Some(VideoOut::Bgra), false)?, false)
            }
        };
        if !rd.has_video || rd.width == 0 || rd.height == 0 {
            bail!("the file has no video stream");
        }
        let frame_hns = if rd.fps >= 1.0 {
            (1e7 / f64::from(rd.fps)) as i64
        } else {
            333_333
        };
        Ok(FrameReader {
            rd,
            nv12,
            frame_hns,
        })
    }

    pub fn size(&self) -> (u32, u32) {
        (self.rd.width, self.rd.height)
    }

    /// Length of the file, 100 ns (0 = unknown).
    pub fn duration_hns(&self) -> i64 {
        self.rd.duration_hns
    }

    pub fn has_audio(&self) -> bool {
        self.rd.has_audio
    }

    /// Go on from the key frame at or before `hns`.
    pub fn seek(&mut self, hns: i64) -> Result<()> {
        self.rd.seek(hns)
    }

    /// Read the next frame: its time span always, its picture when `want(start, end)` says
    /// so. Returns what `want` said, or None at the end of the file.
    pub fn read(
        &mut self,
        to: &mut RawFrame,
        want: impl FnOnce(i64, i64) -> bool,
    ) -> Result<Option<bool>> {
        let end_of = |start: i64, dur: i64, usual: i64| start + if dur > 0 { dur } else { usual };
        if !self.nv12 {
            let Some(f) = self.rd.read_video()? else {
                return Ok(None);
            };
            to.start = f.pts_hns;
            to.end = end_of(f.pts_hns, f.dur_hns, self.frame_hns);
            let wanted = want(to.start, to.end);
            if wanted {
                to.px = f.bgra;
            }
            return Ok(Some(wanted));
        }
        let (w, h) = self.even_size();
        let usual = self.frame_hns;
        self.rd.read_video_nv12(|f| {
            to.start = f.pts_hns;
            to.end = end_of(f.pts_hns, f.dur_hns, usual);
            let wanted = want(to.start, to.end);
            if wanted {
                to.px.resize(w * h * 3 / 2, 0);
                f.copy_to(&mut to.px, w, h)?;
            }
            Ok(wanted)
        })
    }

    /// The frame on screen at `hns`, or the last one when the file ends before that.
    pub fn read_at(&mut self, hns: i64, to: &mut RawFrame) -> Result<()> {
        // A seek to the very end may find nothing to read.
        let end = match self.duration_hns() {
            0 => i64::MAX,
            d => (d - self.frame_hns).max(0),
        };
        self.seek(hns.min(end))?;
        let mut last = None;
        while let Some(wanted) = self.read(to, |_, end| end > hns)? {
            if wanted {
                return Ok(());
            }
            last = Some(to.start);
        }
        if let Some(start) = last {
            self.seek(start)?;
            // By its start: the frame before can end a rounding error later than that.
            while let Some(wanted) = self.read(to, |at, _| at >= start)? {
                if wanted {
                    return Ok(());
                }
            }
        }
        bail!(
            "no video frame at {:.3} s",
            hns_to_duration(hns).as_secs_f32()
        )
    }

    /// A picture of `f`, `w` x `h` (RGBA, opaque). Shrinking samples the source, which is
    /// fast and good enough for a preview.
    pub fn rgba(&self, f: &RawFrame, w: u32, h: u32) -> Vec<u8> {
        let (dw, dh) = (w as usize, h as usize);
        if self.nv12 {
            let (ew, eh) = self.even_size();
            return nv12_to_rgba(&f.px, ew, eh, dw, dh, self.rd.yuv);
        }
        let (sw, sh) = (self.rd.width as usize, self.rd.height as usize);
        bgra_to_rgba(scale_4ch(&f.px, sw, sh, dw, dh))
    }

    fn even_size(&self) -> (usize, usize) {
        (
            (self.rd.width & !1) as usize,
            (self.rd.height & !1) as usize,
        )
    }
}
