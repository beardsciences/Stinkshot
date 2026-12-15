//! NV12 to RGBA for playback, scaled on the way (pure CPU, every OS).
//!
//! The player decodes video to NV12 (the decoder's own format, so Media Foundation does no
//! colour conversion) and converts only what is shown: each output pixel averages up to 4x4
//! samples of its footprint in the source, so a 2560x1440 recording shown in a 480x270 card
//! reads about 2 million samples instead of converting 3.7 million pixels and scaling them.

/// How a decoder's YUV maps to RGB.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct YuvMatrix {
    /// BT.709 (HD) when true, BT.601 (SD) otherwise.
    pub bt709: bool,
    /// Y 0-255 when true; 16-235 (and chroma 16-240) otherwise, as video usually is.
    pub full_range: bool,
}

impl YuvMatrix {
    /// What a stream that does not say is taken to be: BT.709, limited range. Stinkshot
    /// writes that at every size (a small region recording too), and so do screen
    /// recorders and phones; BT.601 is left to streams that say so.
    #[cfg_attr(not(windows), allow(dead_code))] // only the Media Foundation reader asks
    pub fn assumed() -> YuvMatrix {
        YuvMatrix {
            bt709: true,
            full_range: false,
        }
    }

    /// Fixed-point (x 2^16) factors: luma scale, Cr->R, Cb->G, Cr->G, Cb->B.
    fn factors(self) -> (i32, i32, i32, i32, i32) {
        let (kr_v, kg_u, kg_v, kb_u) = if self.bt709 {
            (1.5748, 0.1873, 0.4681, 1.8556)
        } else {
            (1.4020, 0.3441, 0.7141, 1.7720)
        };
        let (ys, cs) = if self.full_range {
            (1.0, 1.0)
        } else {
            (255.0 / 219.0, 255.0 / 224.0)
        };
        let f = |x: f64| (x * 65536.0).round() as i32;
        (
            f(ys),
            f(kr_v * cs),
            f(kg_u * cs),
            f(kg_v * cs),
            f(kb_u * cs),
        )
    }
}

/// Convert a tight NV12 frame (`w` x `h`, both even, `w*h*3/2` bytes) to RGBA of `dw` x `dh`
/// (alpha 255). Shrinking averages the footprint (at most 4x4 samples per pixel); growing
/// picks the nearest sample. Big outputs are split into row bands on scoped threads.
pub fn nv12_to_rgba(src: &[u8], w: usize, h: usize, dw: usize, dh: usize, m: YuvMatrix) -> Vec<u8> {
    let mut out = vec![0u8; dw * dh * 4];
    if w < 2 || h < 2 || dw == 0 || dh == 0 || src.len() < w * h * 3 / 2 {
        return out;
    }
    let threads = if dw * dh >= 400_000 {
        std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1)
            .clamp(1, 4)
    } else {
        1
    };
    if threads <= 1 {
        rows(src, w, h, dw, dh, m, 0, &mut out);
        return out;
    }
    let per = dh.div_ceil(threads);
    std::thread::scope(|s| {
        for (i, band) in out.chunks_mut(per * dw * 4).enumerate() {
            s.spawn(move || rows(src, w, h, dw, dh, m, i * per, band));
        }
    });
    out
}

/// Source span `[a, b)` covered by output index `i` of `n` over `len` source samples, and
/// the step that keeps at most 4 samples across it.
fn span(i: usize, n: usize, len: usize) -> (usize, usize, usize) {
    let a = i * len / n;
    let b = ((i + 1) * len).div_ceil(n).clamp(a + 1, len);
    let a = a.min(b - 1);
    let step = (b - a).div_ceil(4).max(1);
    (a, b, step)
}

#[allow(clippy::too_many_arguments)]
fn rows(
    src: &[u8],
    w: usize,
    h: usize,
    dw: usize,
    dh: usize,
    m: YuvMatrix,
    first: usize,
    out: &mut [u8],
) {
    let (ys, rv, gu, gv, bu) = m.factors();
    let y_off = if m.full_range { 0 } else { 16 };
    let (luma, chroma) = src.split_at(w * h);
    let xs: Vec<(usize, usize, usize)> = (0..dw).map(|x| span(x, dw, w)).collect();
    for (row, line) in out.chunks_exact_mut(dw * 4).enumerate() {
        let (y0, y1, ystep) = span(first + row, dh, h);
        for (px, &(x0, x1, xstep)) in line.as_chunks_mut::<4>().0.iter_mut().zip(&xs) {
            let (mut sy, mut su, mut sv, mut n, mut nc) = (0u32, 0u32, 0u32, 0u32, 0u32);
            let mut yy = y0;
            while yy < y1 {
                let lrow = &luma[yy * w..yy * w + w];
                let crow = &chroma[(yy / 2) * w..(yy / 2) * w + w];
                let mut xx = x0;
                while xx < x1 {
                    sy += lrow[xx] as u32;
                    n += 1;
                    let c = xx & !1;
                    su += crow[c] as u32;
                    sv += crow[c + 1] as u32;
                    nc += 1;
                    xx += xstep;
                }
                yy += ystep;
            }
            let y = ((sy + n / 2) / n) as i32 - y_off;
            let u = ((su + nc / 2) / nc) as i32 - 128;
            let v = ((sv + nc / 2) / nc) as i32 - 128;
            let l = y * ys;
            let clamp = |x: i32| ((x + 32768) >> 16).clamp(0, 255) as u8;
            px[0] = clamp(l + rv * v);
            px[1] = clamp(l - gu * u - gv * v);
            px[2] = clamp(l + bu * u);
            px[3] = 255;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::convert::bgra_to_nv12;

    fn nv12_of(bgra: &[u8], w: usize, h: usize) -> Vec<u8> {
        let mut out = vec![0u8; w * h * 3 / 2];
        bgra_to_nv12(bgra, w * 4, w, h, &mut out);
        out
    }

    const REC: YuvMatrix = YuvMatrix {
        bt709: true,
        full_range: false,
    };

    #[test]
    fn round_trips_the_recorder_colours() {
        // The recorder writes BT.709 limited range: flat colours come back within a few levels.
        let (w, h) = (16, 8);
        for rgb in [
            [0u8, 0, 0],
            [255, 255, 255],
            [255, 0, 0],
            [0, 255, 0],
            [0, 0, 255],
            [30, 120, 200],
            [250, 200, 20],
        ] {
            let bgra: Vec<u8> = (0..w * h)
                .flat_map(|_| [rgb[2], rgb[1], rgb[0], 255])
                .collect();
            let back = nv12_to_rgba(&nv12_of(&bgra, w, h), w, h, w, h, REC);
            for px in back.as_chunks::<4>().0 {
                for c in 0..3 {
                    assert!(
                        (px[c] as i32 - rgb[c] as i32).abs() <= 3,
                        "{rgb:?} came back as {px:?}"
                    );
                }
                assert_eq!(px[3], 255);
            }
        }
    }

    #[test]
    fn shrinking_averages_and_keeps_halves_apart() {
        // Left half black, right half white, shrunk 8x: the halves stay black and white.
        let (w, h) = (64, 16);
        let bgra: Vec<u8> = (0..w * h)
            .flat_map(|i| {
                let v = if i % w < w / 2 { 0 } else { 255 };
                [v, v, v, 255]
            })
            .collect();
        let out = nv12_to_rgba(&nv12_of(&bgra, w, h), w, h, 8, 2, REC);
        for row in out.as_chunks::<{ 8 * 4 }>().0 {
            for (x, px) in row.as_chunks::<4>().0.iter().enumerate() {
                let want = if x < 4 { 0 } else { 255 };
                assert!((px[0] as i32 - want).abs() <= 3, "x {x}: {px:?}");
            }
        }
    }

    #[test]
    fn threaded_bands_match_one_thread() {
        let (w, h) = (1280, 720);
        let bgra: Vec<u8> = (0..w * h)
            .flat_map(|i| {
                let v = ((i * 2654435761usize) >> 7) as u8;
                [v, v.wrapping_mul(3), v.wrapping_add(90), 255]
            })
            .collect();
        let nv = nv12_of(&bgra, w, h);
        let (dw, dh) = (900, 506);
        let threaded = nv12_to_rgba(&nv, w, h, dw, dh, REC);
        let mut single = vec![0u8; dw * dh * 4];
        rows(&nv, w, h, dw, dh, REC, 0, &mut single);
        assert_eq!(threaded, single);
    }

    #[test]
    fn growing_and_odd_sizes_stay_in_bounds() {
        let (w, h) = (4, 2);
        let nv = vec![128u8; w * h * 3 / 2];
        for (dw, dh) in [(1, 1), (3, 7), (9, 5), (4, 2)] {
            let out = nv12_to_rgba(&nv, w, h, dw, dh, REC);
            assert_eq!(out.len(), dw * dh * 4);
        }
        // Short input is refused, not read past.
        assert!(
            nv12_to_rgba(&[0u8; 3], w, h, 2, 2, REC)
                .as_chunks::<4>()
                .0
                .iter()
                .all(|p| *p == [0, 0, 0, 0])
        );
    }

    #[test]
    fn unlabelled_streams_are_taken_as_bt709_limited() {
        assert_eq!(YuvMatrix::assumed(), REC);
    }
}
