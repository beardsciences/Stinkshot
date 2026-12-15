//! Reading animated GIFs for playback: whole composited frames with their times (every OS).

use std::fs::File;
use std::io::BufReader;
use std::path::Path;

use anyhow::{Context, Result};

/// Time a GIF frame stays up, in 100 ns units. Browsers show frames that ask for 0 or 10 ms
/// for 100 ms instead (such files mean "as fast as possible", which would be a blur), and so
/// does this.
pub fn frame_hns(delay_centis: u16) -> i64 {
    let centis = if delay_centis <= 1 { 10 } else { delay_centis };
    i64::from(centis) * 100_000
}

/// Whether `path` starts like a GIF.
pub fn is_gif(path: &Path) -> bool {
    use std::io::Read;
    let mut head = [0u8; 6];
    File::open(path)
        .and_then(|mut f| f.read_exact(&mut head))
        .is_ok()
        && (&head == b"GIF87a" || &head == b"GIF89a")
}

/// Canvas size and total running time of one loop, without decoding any pixels.
pub fn probe(path: &Path) -> Result<(u32, u32, i64)> {
    let mut opts = gif::DecodeOptions::new();
    opts.skip_frame_decoding(true);
    opts.set_color_output(gif::ColorOutput::Indexed);
    let file = File::open(path).with_context(|| format!("open {}", path.display()))?;
    let mut d = opts
        .read_info(BufReader::new(file))
        .with_context(|| format!("read {}", path.display()))?;
    let (w, h) = (u32::from(d.width()), u32::from(d.height()));
    let mut total = 0i64;
    while let Some(f) = d.next_frame_info().context("GIF frame")? {
        total += frame_hns(f.delay);
    }
    Ok((w, h, total))
}

/// Decodes a GIF frame by frame onto its canvas, applying each frame's disposal.
pub struct GifFrames {
    d: gif::Decoder<BufReader<File>>,
    pub width: usize,
    pub height: usize,
    canvas: Vec<u8>,
    saved: Option<Vec<u8>>,
    /// What to do with the last frame's rect before drawing the next one.
    pending: Option<(gif::DisposalMethod, (usize, usize, usize, usize))>,
    /// Start of the next frame, 100 ns.
    t: i64,
}

impl GifFrames {
    pub fn open(path: &Path) -> Result<GifFrames> {
        let mut opts = gif::DecodeOptions::new();
        opts.set_color_output(gif::ColorOutput::RGBA);
        let file = File::open(path).with_context(|| format!("open {}", path.display()))?;
        let d = opts
            .read_info(BufReader::new(file))
            .with_context(|| format!("read {}", path.display()))?;
        let (width, height) = (usize::from(d.width()), usize::from(d.height()));
        Ok(GifFrames {
            d,
            width,
            height,
            canvas: vec![0u8; width * height * 4],
            saved: None,
            pending: None,
            t: 0,
        })
    }

    /// The next whole frame (RGBA, straight alpha, canvas size) with its start time and
    /// duration in 100 ns units, or None after the last frame.
    pub fn next(&mut self) -> Result<Option<(i64, i64, &[u8])>> {
        let (cw, ch) = (self.width, self.height);
        if let Some((dispose, (x, y, w, h))) = self.pending.take() {
            match dispose {
                gif::DisposalMethod::Background => {
                    for row in y..(y + h).min(ch) {
                        let a = (row * cw + x.min(cw)) * 4;
                        let b = (row * cw + (x + w).min(cw)) * 4;
                        self.canvas[a..b].fill(0);
                    }
                }
                gif::DisposalMethod::Previous => {
                    if let Some(s) = self.saved.take() {
                        self.canvas = s;
                    }
                }
                _ => {}
            }
        }
        let Some(f) = self.d.read_next_frame().context("GIF frame")? else {
            return Ok(None);
        };
        let (fx, fy) = (usize::from(f.left), usize::from(f.top));
        let (fw, fh) = (usize::from(f.width), usize::from(f.height));
        if f.dispose == gif::DisposalMethod::Previous {
            self.saved = Some(self.canvas.clone());
        }
        let buf: &[u8] = &f.buffer;
        for row in 0..fh {
            let cy = fy + row;
            if cy >= ch {
                break;
            }
            for col in 0..fw {
                let cx = fx + col;
                if cx >= cw {
                    break;
                }
                let s = (row * fw + col) * 4;
                let Some(px) = buf.get(s..s + 4) else { break };
                if px[3] != 0 {
                    let o = (cy * cw + cx) * 4;
                    self.canvas[o..o + 4].copy_from_slice(px);
                }
            }
        }
        self.pending = Some((f.dispose, (fx, fy, fw, fh)));
        let dur = frame_hns(f.delay);
        let start = self.t;
        self.t += dur;
        Ok(Some((start, dur, &self.canvas)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Write a 4x2 GIF: frame 1 all red (100 ms), frame 2 a green 2x1 patch at (2, 1) over
    /// it with the rest transparent (delay 0, so shown for 100 ms), disposed to background.
    fn sample(path: &Path) {
        let file = File::create(path).unwrap();
        let palette = [255u8, 0, 0, 0, 255, 0, 0, 0, 0];
        let mut e = gif::Encoder::new(file, 4, 2, &palette).unwrap();
        e.set_repeat(gif::Repeat::Infinite).unwrap();
        let mut f1 = gif::Frame {
            width: 4,
            height: 2,
            delay: 10,
            ..Default::default()
        };
        f1.buffer = std::borrow::Cow::Owned(vec![0u8; 8]);
        e.write_frame(&f1).unwrap();
        let mut f2 = gif::Frame {
            left: 2,
            top: 1,
            width: 2,
            height: 1,
            delay: 0,
            dispose: gif::DisposalMethod::Background,
            transparent: Some(2),
            ..Default::default()
        };
        f2.buffer = std::borrow::Cow::Owned(vec![1u8, 2]);
        e.write_frame(&f2).unwrap();
    }

    #[test]
    fn frames_are_composited_with_times() {
        let dir = std::env::temp_dir().join(format!("ss-gifdec-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("a.gif");
        sample(&p);
        assert!(is_gif(&p));
        assert_eq!(probe(&p).unwrap(), (4, 2, 2_000_000));
        let mut g = GifFrames::open(&p).unwrap();
        let (t, d, px) = g.next().unwrap().unwrap();
        assert_eq!((t, d), (0, 1_000_000));
        assert!(px.as_chunks::<4>().0.iter().all(|p| *p == [255, 0, 0, 255]));
        let (t, d, px) = g.next().unwrap().unwrap();
        assert_eq!((t, d), (1_000_000, 1_000_000));
        let px: Vec<[u8; 4]> = px
            .as_chunks::<4>()
            .0
            .iter()
            .map(|p| [p[0], p[1], p[2], p[3]])
            .collect();
        // Green drawn at (2, 1); its transparent neighbour (3, 1) keeps the red below.
        assert_eq!(px[4 + 2], [0, 255, 0, 255]);
        assert_eq!(px[4 + 3], [255, 0, 0, 255]);
        assert_eq!(px[0], [255, 0, 0, 255]);
        assert!(g.next().unwrap().is_none());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn not_a_gif() {
        let dir = std::env::temp_dir().join(format!("ss-gifdec-no-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("a.mp4");
        std::fs::write(&p, b"\0\0\0\x18ftypmp42").unwrap();
        assert!(!is_gif(&p));
        assert!(!is_gif(&dir.join("missing.gif")));
        std::fs::remove_dir_all(&dir).ok();
    }
}
