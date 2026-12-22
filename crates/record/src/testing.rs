//! Small recordings for tests, written with the recorder's own encoder. For this crate's tests
//! and, with the `testing` feature, the app's.

use std::path::Path;

use anyhow::Result;

use crate::convert::bgra_to_nv12;
use crate::encoder::{Encoder, VideoParams};
use crate::mf::MfSession;
use crate::timeline::pts_hns;

/// An MP4 like the recorder's.
pub struct Clip {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    /// Pictures in the file.
    pub frames: u32,
    pub sound: Option<Tone>,
}

/// A 440 Hz stereo tone.
pub struct Tone {
    /// Its length, 48000 a second.
    pub samples: u32,
    /// 0 = a silent track. Tests must not be heard.
    pub loudness: i16,
}

impl Clip {
    /// Write it to `path`; `picture(i)` makes frame `i` (BGRA, top-down).
    pub fn write(&self, path: &Path, mut picture: impl FnMut(u32) -> Vec<u8>) -> Result<()> {
        let _mf = MfSession::new()?;
        let video = VideoParams {
            width: self.width,
            height: self.height,
            fps: self.fps,
            bitrate_kbps: 8000,
        };
        let enc = Encoder::create(path, &video, self.sound.is_some())?;
        let (w, h) = (self.width as usize, self.height as usize);
        let mut nv12 = vec![0u8; w * h * 3 / 2];
        for i in 0..self.frames {
            bgra_to_nv12(&picture(i), w * 4, w, h, &mut nv12);
            let pts = pts_hns(u64::from(i), self.fps);
            let end = pts_hns(u64::from(i) + 1, self.fps);
            enc.write_video(&nv12, pts, end - pts)?;
        }
        if let Some(tone) = &self.sound {
            let turn = 440.0 * std::f32::consts::TAU / 48_000.0;
            let pcm: Vec<u8> = (0..tone.samples)
                .flat_map(|n| {
                    let s = ((n as f32 * turn).sin() * f32::from(tone.loudness)) as i16;
                    let [a, b] = s.to_le_bytes();
                    [a, b, a, b]
                })
                .collect();
            // A tenth of a second at a time.
            for (k, chunk) in pcm.chunks(4800 * 4).enumerate() {
                let samples = chunk.len() as i64 / 4;
                enc.write_audio(chunk, k as i64 * 1_000_000, samples * 10_000_000 / 48_000)?;
            }
        }
        enc.finalize()
    }
}
