//! What is drawn over the screen picture (pointer, click rings, key chip, webcam), and the
//! video frame made of both. Only the parts of a frame that changed are converted: with the
//! webcam on, a still screen costs the webcam's corner and not the whole screen.

use anyhow::{Context, Result};
use tiny_skia::Pixmap;

use crate::convert::{Nv12Shrink, bgra_to_nv12, bgra_to_nv12_rect};

/// A part of the frame: x, y, width and height, all even and inside the frame.
pub type Area = (usize, usize, usize, usize);

/// The rect (x0, y0)-(x1, y1) clipped to a `w` x `h` frame and widened to even coordinates
/// (`w` and `h` are even); None when nothing is left.
pub fn area(x0: i32, y0: i32, x1: i32, y1: i32, w: usize, h: usize) -> Option<Area> {
    let x0 = x0.max(0) & !1;
    let y0 = y0.max(0) & !1;
    let x1 = (x1.min(w as i32) + 1) & !1;
    let y1 = (y1.min(h as i32) + 1) & !1;
    (x1 > x0 && y1 > y0).then(|| {
        (
            x0 as usize,
            y0 as usize,
            (x1 - x0) as usize,
            (y1 - y0) as usize,
        )
    })
}

/// Makes the frames of one recording.
pub struct Composer {
    w: usize,
    h: usize,
    /// BGRA, as large as the frame, so everything is drawn at its place in the frame. Only
    /// `areas` hold something.
    canvas: Pixmap,
    /// Where the next frame has something drawn on it, and where the last one had.
    areas: Vec<Area>,
    shown: Vec<Area>,
    /// The video is smaller than the picture: the last frame at the picture's size, and what
    /// makes the video's frame of it.
    shrink: Option<(Vec<u8>, Nv12Shrink)>,
}

impl Composer {
    /// For `w` x `h` pictures and a video of `video` (as large, or smaller).
    pub fn new(w: usize, h: usize, video: (usize, usize)) -> Result<Composer> {
        Ok(Composer {
            w,
            h,
            shrink: (video != (w, h))
                .then(|| (vec![0; w * h * 3 / 2], Nv12Shrink::new((w, h), video))),
            canvas: Pixmap::new(w as u32, h as u32).context("overlay pixmap")?,
            areas: Vec::new(),
            shown: Vec::new(),
        })
    }

    /// Put drawings on the next frame. `draw` gets the canvas with the picture (`src`, BGRA,
    /// `stride` bytes per row) in `areas`, and must not draw anywhere else.
    pub fn draw(
        &mut self,
        src: &[u8],
        stride: usize,
        areas: &[Area],
        draw: impl FnOnce(&mut Pixmap),
    ) {
        self.areas.clear();
        self.areas.extend_from_slice(areas);
        if areas.is_empty() {
            return;
        }
        let to = self.canvas.data_mut();
        for &(x, y, w, h) in areas {
            for row in y..y + h {
                let at = (row * self.w + x) * 4;
                to[at..at + w * 4].copy_from_slice(&src[row * stride + x * 4..][..w * 4]);
            }
        }
        draw(&mut self.canvas);
    }

    /// Write the frame as NV12: the picture with the drawings over it. `prev` is the frame
    /// before, when that shows the same picture.
    pub fn write(&mut self, src: &[u8], stride: usize, prev: Option<&[u8]>, dst: &mut [u8]) {
        if let Some((mut full, shrink)) = self.shrink.take() {
            self.compose(src, stride, prev.is_some(), &mut full);
            shrink.run(&full, dst);
            self.shrink = Some((full, shrink));
        } else {
            if let Some(prev) = prev {
                dst.copy_from_slice(prev);
            }
            self.compose(src, stride, prev.is_some(), dst);
        }
    }

    /// `write` at the picture's size. `same`: `dst` holds the frame before, which shows the
    /// same picture.
    fn compose(&mut self, src: &[u8], stride: usize, same: bool, dst: &mut [u8]) {
        let (w, h) = (self.w, self.h);
        if same {
            // Take the last drawings off, except where new ones come.
            for old in &self.shown {
                if !self.areas.contains(old) {
                    let (x, y, ..) = *old;
                    let from = &src[y * stride + x * 4..];
                    bgra_to_nv12_rect(from, stride, *old, dst, w, h);
                }
            }
        } else {
            bgra_to_nv12(src, stride, w, h, dst);
        }
        for new in &self.areas {
            let (x, y, ..) = *new;
            let from = &self.canvas.data()[(y * w + x) * 4..];
            bgra_to_nv12_rect(from, w * 4, *new, dst, w, h);
        }
        std::mem::swap(&mut self.areas, &mut self.shown);
        self.areas.clear();
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::overlay::{
        Button, OverlayFonts, OverlayState, WebcamFrame, draw_webcam_bubble, webcam_area,
    };

    const ACCENT: [u8; 4] = [20, 120, 255, 255];

    /// A picture without two equal pixels next to each other.
    fn noise(w: usize, h: usize, seed: u32) -> Vec<u8> {
        let mut s = seed | 1;
        let mut out = Vec::with_capacity(w * h * 4);
        for _ in 0..w * h {
            s ^= s << 13;
            s ^= s >> 17;
            s ^= s << 5;
            let [a, b, c, _] = s.to_le_bytes();
            out.extend_from_slice(&[a, b, c, 255]);
        }
        out
    }

    #[test]
    fn areas_are_even_and_inside() {
        assert_eq!(area(3, 5, 8, 9, 100, 50), Some((2, 4, 6, 6)));
        assert_eq!(area(-10, -4, 5, 3, 100, 50), Some((0, 0, 6, 4)));
        assert_eq!(area(95, 45, 300, 300, 100, 50), Some((94, 44, 6, 6)));
        assert_eq!(area(100, 0, 120, 10, 100, 50), None);
        assert_eq!(area(-20, 0, 0, 10, 100, 50), None);
        assert_eq!(area(10, 10, 10, 20, 100, 50), None);
    }

    /// Drawing only the changed parts must give the frame that drawing everything gives:
    /// rings, chip and webcam moving, overlapping, leaving the edge, and going away, over a
    /// picture that stays or changes.
    #[test]
    fn partial_frames_equal_full_ones() {
        partial_frames((640, 400));
    }

    /// The same for a video smaller than the picture.
    #[test]
    fn partial_frames_equal_full_ones_when_shrunk() {
        partial_frames((410, 256));
    }

    fn partial_frames(video: (usize, usize)) {
        let (w, h) = (640usize, 400usize);
        let size = video.0 * video.1 * 3 / 2;
        let stride = w * 4;
        let fonts = OverlayFonts::load();
        let mut state = OverlayState::new();
        let ms = Duration::from_millis;
        let cam = WebcamFrame {
            width: 64,
            height: 48,
            bgra: noise(64, 48, 99),
        };
        let mut composer = Composer::new(w, h, video).unwrap();
        let mut picture = noise(w, h, 1);
        let mut last: Option<Vec<u8>> = None;
        let mut partial = 0;
        for i in 0..60u64 {
            let now = ms(i * 33);
            match i {
                3 => state.mouse_down(0.0, 0.0, Button::Left, now),
                5 => state.mouse_down(200.0, 330.0, Button::Right, now),
                // Ctrl+C, over the ring.
                7 => state.key_down(0x11, "Ctrl", now),
                8 => state.key_down(0x43, "C", now),
                10 => state.mouse_down(320.0, 350.0, Button::Middle, now),
                20 => state.release_all(now),
                _ => {}
            }
            state.prune(now);
            let fresh = i % 9 == 0;
            if fresh {
                picture = noise(w, h, 100 + i as u32);
            }
            let bubble = (30..50)
                .contains(&i)
                .then(|| (500 - i as i32 * 9, 280, 100));
            let mut areas = Vec::new();
            state.areas(&mut areas, now, true, true, fonts.as_ref(), w, h);
            if let Some((x, y, d)) = bubble {
                areas.extend(webcam_area(x, y, d, w, h));
            }
            let draw = |pix: &mut Pixmap| {
                state.render(pix, now, ACCENT, true, true, fonts.as_ref());
                if let Some((x, y, d)) = bubble {
                    draw_webcam_bubble(pix, &cam, x, y, d, 1.0);
                }
            };

            composer.draw(&picture, stride, &areas, draw);
            let mut got = vec![0u8; size];
            let prev = last.as_deref().filter(|_| !fresh);
            partial += prev.is_some() as u32;
            composer.write(&picture, stride, prev, &mut got);

            let mut full = Pixmap::new(w as u32, h as u32).unwrap();
            full.data_mut().copy_from_slice(&picture);
            draw(&mut full);
            let mut want = vec![0u8; w * h * 3 / 2];
            bgra_to_nv12(full.data(), stride, w, h, &mut want);
            if video != (w, h) {
                let whole = std::mem::replace(&mut want, vec![0u8; size]);
                Nv12Shrink::new((w, h), video).run(&whole, &mut want);
            }
            let wrong = got.iter().zip(&want).position(|(a, b)| a != b);
            assert_eq!(wrong, None, "frame {i}");
            last = Some(got);
        }
        assert!(partial > 40);
    }

    /// `cargo test -p stinkshot-record --release --lib bench_compose -- --ignored --nocapture`
    #[test]
    #[ignore = "benchmark; prints timings"]
    fn bench_compose() {
        let (w, h) = (3840usize, 2160usize);
        let stride = w * 4;
        let picture = noise(w, h, 7);
        let cam = WebcamFrame {
            width: 1280,
            height: 720,
            bgra: noise(1280, 720, 8),
        };
        let (x, y, d) = (3400, 1700, 400);
        let areas: Vec<Area> = webcam_area(x, y, d, w, h).into_iter().collect();
        let mut last = vec![0u8; w * h * 3 / 2];
        let mut dst = last.clone();
        let mut full = Pixmap::new(w as u32, h as u32).unwrap();
        let mut composer = Composer::new(w, h, (w, h)).unwrap();
        let time = |f: &mut dyn FnMut()| {
            let mut ms: Vec<f64> = (0..40)
                .map(|_| {
                    let t = std::time::Instant::now();
                    f();
                    t.elapsed().as_secs_f64() * 1000.0
                })
                .collect();
            ms.sort_by(f64::total_cmp);
            ms[20]
        };
        let whole = time(&mut || {
            full.data_mut().copy_from_slice(&picture);
            draw_webcam_bubble(&mut full, &cam, x, y, d, 2.0);
            bgra_to_nv12(full.data(), stride, w, h, &mut dst);
        });
        let bubble = time(&mut || draw_webcam_bubble(&mut full, &cam, x, y, d, 2.0));
        println!("the webcam picture alone: {bubble:.1} ms");
        for (what, still) in [("moving screen", false), ("still screen", true)] {
            let ms = time(&mut || {
                composer.draw(&picture, stride, &areas, |pix| {
                    draw_webcam_bubble(pix, &cam, x, y, d, 2.0)
                });
                composer.write(&picture, stride, still.then_some(&last[..]), &mut dst);
                std::mem::swap(&mut last, &mut dst);
            });
            println!("4K with webcam, {what}: {ms:.1} ms a frame (all of it: {whole:.1} ms)");
        }
    }
}
