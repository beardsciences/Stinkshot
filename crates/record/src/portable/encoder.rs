//! Encoder parameters and limits shared by every encoder backend.

// The audio constants and the software limit are only read by the Windows encoder so far.
#![cfg_attr(not(windows), allow(dead_code))]

#[derive(Clone, Copy, Debug)]
pub struct VideoParams {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate_kbps: u32,
}

pub const AUDIO_RATE: u32 = 48_000;
pub const AUDIO_CHANNELS: u32 = 2;
pub const AUDIO_KBPS: u32 = 192;
/// Highest frame rate recorded without a hardware encoder: the software MFT falls behind
/// above it at full-screen sizes (and 4K at 120 FPS is beyond H.264 level 5.2).
pub const MAX_SOFTWARE_FPS: u32 = 60;

/// Longest side a graphics card's H.264 encoder takes.
const MAX_SIDE: u32 = 4096;
/// Most pixels in a frame that every encoder tried took at 60 FPS (one 4K screen).
const MAX_PIXELS: u32 = 3840 * 2160;

/// The size to record a `w` x `h` picture at when the encoder refuses it as it is (two
/// monitors at once): the largest one that keeps the shape and that every encoder takes.
/// Even, and never larger than the picture.
pub fn fitting_size(w: u32, h: u32) -> (u32, u32) {
    let (fw, fh) = (f64::from(w), f64::from(h));
    let scale = (f64::from(MAX_SIDE) / fw.max(fh))
        .min((f64::from(MAX_PIXELS) / (fw * fh)).sqrt())
        .min(1.0);
    let even = |side: f64| ((side * scale) as u32 & !1).max(crate::MIN_RECORD_SIDE as u32);
    (even(fw), even(fh))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refused_picture_shrinks_to_fit() {
        // A 4K monitor beside a 1440p one, and above it.
        assert_eq!(fitting_size(6400, 2160), (4096, 1382));
        assert_eq!(fitting_size(3840, 3600), (2974, 2788));
        // Three 4K monitors in a row, and a tall column.
        assert_eq!(fitting_size(11520, 2160), (4096, 768));
        assert_eq!(fitting_size(1080, 5760), (768, 4096));
        // What fits stays.
        assert_eq!(fitting_size(3840, 2160), (3840, 2160));
        assert_eq!(fitting_size(1280, 720), (1280, 720));
    }
}
