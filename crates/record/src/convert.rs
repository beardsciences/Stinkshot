//! Pixel format conversion and scaling helpers (pure CPU).

use std::sync::{Arc, Condvar, Mutex, OnceLock, mpsc};

/// BGRA (top-down, `stride` bytes per row) -> NV12 (BT.709, limited range).
/// `dst` must hold `w*h*3/2` bytes. `w` and `h` must be even.
///
/// Frames of 640x360 and up are split into row bands converted on a small persistent worker
/// pool (the caller converts one band itself). The arithmetic is the same integer formula
/// for every path, so the output does not depend on the band split or the CPU features.
pub fn bgra_to_nv12(src: &[u8], stride: usize, w: usize, h: usize, dst: &mut [u8]) {
    debug_assert!(w.is_multiple_of(2) && h.is_multiple_of(2));
    debug_assert!(dst.len() >= w * h * 3 / 2);
    debug_assert!(h == 0 || src.len() >= stride * (h - 1) + w * 4);
    let (y_plane, uv_plane) = dst.split_at_mut(w * h);
    let uv_plane = &mut uv_plane[..w * h / 2];
    let threads = if w * h >= 640 * 360 {
        pool_threads()
    } else {
        1
    };
    if threads <= 1 {
        band(src, stride, 0, w, h, y_plane, uv_plane, w);
        return;
    }
    let rows = pool().rows_each(h, threads);
    let bands = y_plane
        .chunks_mut(rows * w)
        .zip(uv_plane.chunks_mut(rows / 2 * w))
        .enumerate();
    pool().run(bands.map(|(n, (y, uv))| -> Job<'_> {
        let src = &src[n * rows * stride..];
        Box::new(move || band(src, stride, 0, w, y.len() / w, y, uv, w))
    }));
}

/// Convert BGRA pixels into the part of a `w` x `h` NV12 frame inside `rect = (x, y, w, h)`
/// (frame coordinates; all even, inside the frame). `src` starts at the rect's top-left
/// pixel (`src_stride` bytes per row): a slice into the whole frame, or a small patch. The
/// rest of `dst` is left as it is. Used to redraw small areas such as the pointer; the
/// result is the same as converting the whole frame.
pub fn bgra_to_nv12_rect(
    src: &[u8],
    src_stride: usize,
    rect: (usize, usize, usize, usize),
    dst: &mut [u8],
    w: usize,
    h: usize,
) {
    let (rx, ry, rw, rh) = rect;
    debug_assert!(rx % 2 == 0 && ry % 2 == 0 && rw % 2 == 0 && rh % 2 == 0);
    debug_assert!(rx + rw <= w && ry + rh <= h);
    if rw == 0 || rh == 0 {
        return;
    }
    let (y_plane, uv_plane) = dst.split_at_mut(w * h);
    band(
        src,
        src_stride,
        0,
        rw,
        rh,
        &mut y_plane[ry * w + rx..],
        &mut uv_plane[ry / 2 * w + rx..w * h / 2],
        w,
    );
}

/// Worker count for full-frame conversions (the caller counts as one).
fn pool_threads() -> usize {
    std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
        .min(MAX_THREADS)
}

const MAX_THREADS: usize = 4;

/// Converts `rows` rows (even) of `src`, columns `x0..x1` (even), writing luma at
/// `y[r * dw + x]` and interleaved chroma at `uv[r / 2 * dw + x]`. Only those bytes are
/// touched (the slices may end right after the last one).
#[allow(clippy::too_many_arguments)]
fn band(
    src: &[u8],
    stride: usize,
    x0: usize,
    x1: usize,
    rows: usize,
    y: &mut [u8],
    uv: &mut [u8],
    dw: usize,
) {
    #[cfg(any(target_arch = "x86_64", target_arch = "x86"))]
    if has_avx2() {
        // SAFETY: the CPU supports AVX2 (checked at run time).
        unsafe { band_avx2(src, stride, x0, x1, rows, y, uv, dw) };
        return;
    }
    band_generic(src, stride, x0, x1, rows, y, uv, dw);
}

#[cfg(any(target_arch = "x86_64", target_arch = "x86"))]
fn has_avx2() -> bool {
    static AVX2: OnceLock<bool> = OnceLock::new();
    *AVX2.get_or_init(|| std::is_x86_feature_detected!("avx2"))
}

/// The same loops compiled for AVX2 (the compiler vectorizes them 32 bytes wide).
#[cfg(any(target_arch = "x86_64", target_arch = "x86"))]
#[target_feature(enable = "avx2")]
#[allow(clippy::too_many_arguments)]
fn band_avx2(
    src: &[u8],
    stride: usize,
    x0: usize,
    x1: usize,
    rows: usize,
    y: &mut [u8],
    uv: &mut [u8],
    dw: usize,
) {
    band_generic(src, stride, x0, x1, rows, y, uv, dw);
}

#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn band_generic(
    src: &[u8],
    stride: usize,
    x0: usize,
    x1: usize,
    rows: usize,
    y: &mut [u8],
    uv: &mut [u8],
    dw: usize,
) {
    let n = x1 - x0;
    let mut r = 0;
    while r + 1 < rows {
        let a = &src[r * stride + x0 * 4..r * stride + x1 * 4];
        let b = &src[(r + 1) * stride + x0 * 4..(r + 1) * stride + x1 * 4];
        let (ya, yb) = y[r * dw + x0..(r + 1) * dw + x1].split_at_mut(dw);
        let c = &mut uv[r / 2 * dw + x0..r / 2 * dw + x1];
        luma_row(a, &mut ya[..n]);
        luma_row(b, yb);
        chroma_row(a, b, c);
        r += 2;
    }
}

/// BT.709 limited-range luma of one row of BGRA pixels.
#[inline(always)]
fn luma_row(src: &[u8], y: &mut [u8]) {
    let (px, _) = src.as_chunks::<4>();
    for (p, o) in px.iter().zip(y.iter_mut()) {
        let (b, g, r) = (p[0] as i32, p[1] as i32, p[2] as i32);
        *o = (((47 * r + 157 * g + 16 * b + 128) >> 8) + 16) as u8;
    }
}

/// Interleaved U, V of each 2x2 block of rows `a` and `b`: the rounded mean of the four
/// pixels' chroma.
#[inline(always)]
fn chroma_row(a: &[u8], b: &[u8], uv: &mut [u8]) {
    let (pa, _) = a.as_chunks::<8>();
    let (pb, _) = b.as_chunks::<8>();
    let (out, _) = uv.as_chunks_mut::<2>();
    for ((qa, qb), o) in pa.iter().zip(pb.iter()).zip(out.iter_mut()) {
        let mut u_sum = 0i32;
        let mut v_sum = 0i32;
        for i in [0usize, 4] {
            for q in [qa, qb] {
                let (b, g, r) = (q[i] as i32, q[i + 1] as i32, q[i + 2] as i32);
                u_sum += ((-26 * r - 87 * g + 112 * b + 128) >> 8) + 128;
                v_sum += ((112 * r - 102 * g - 10 * b + 128) >> 8) + 128;
            }
        }
        o[0] = ((u_sum + 2) >> 2).clamp(0, 255) as u8;
        o[1] = ((v_sum + 2) >> 2).clamp(0, 255) as u8;
    }
}

// ------------------------------------------------------------------ worker pool

/// One band of a frame.
type Job<'a> = Box<dyn FnOnce() + Send + 'a>;

/// Counts outstanding bands; `wait` blocks until all have finished.
struct Latch {
    left: Mutex<(usize, bool)>,
    cv: Condvar,
}

impl Latch {
    fn new(n: usize) -> Latch {
        Latch {
            left: Mutex::new((n, false)),
            cv: Condvar::new(),
        }
    }

    fn finish(&self, panicked: bool) {
        let mut g = self.left.lock().unwrap_or_else(|p| p.into_inner());
        g.0 -= 1;
        g.1 |= panicked;
        if g.0 == 0 {
            self.cv.notify_all();
        }
    }

    /// Waits for every band; true if one of them panicked.
    fn wait(&self) -> bool {
        let mut g = self.left.lock().unwrap_or_else(|p| p.into_inner());
        while g.0 > 0 {
            g = self.cv.wait(g).unwrap_or_else(|p| p.into_inner());
        }
        g.1
    }
}

/// Waits for the latch on drop, so the output slices stay borrowed until every worker is
/// done even if the caller's own band unwinds.
struct WaitGuard<'a>(&'a Latch);

impl Drop for WaitGuard<'_> {
    fn drop(&mut self) {
        self.0.wait();
    }
}

/// Persistent conversion threads: spawning threads for every frame cost more than the
/// conversion, most of all on a busy PC (ten times as much there).
struct Pool {
    workers: Vec<mpsc::Sender<(Job<'static>, Arc<Latch>)>>,
}

fn pool() -> &'static Pool {
    static POOL: OnceLock<Pool> = OnceLock::new();
    POOL.get_or_init(|| {
        let mut workers = Vec::new();
        for i in 0..MAX_THREADS - 1 {
            let (tx, rx) = mpsc::channel::<(Job<'static>, Arc<Latch>)>();
            let spawned = std::thread::Builder::new()
                .name(format!("nv12-convert-{i}"))
                .spawn(move || {
                    while let Ok((job, done)) = rx.recv() {
                        let run = std::panic::catch_unwind(std::panic::AssertUnwindSafe(job));
                        done.finish(run.is_err());
                    }
                });
            match spawned {
                Ok(_) => workers.push(tx),
                Err(e) => {
                    log::warn!("NV12 conversion thread: {e}");
                    break;
                }
            }
        }
        Pool { workers }
    })
}

impl Pool {
    /// How many rows (even) of an `h` row frame each of `threads` threads gets.
    fn rows_each(&self, h: usize, threads: usize) -> usize {
        let threads = threads.min(self.workers.len() + 1).max(1);
        ((h / 2).div_ceil(threads) * 2).max(2)
    }

    /// Runs the jobs at the same time, the last one on this thread, and waits for them all.
    fn run<'a>(&self, jobs: impl IntoIterator<Item = Job<'a>>) {
        let mut jobs: Vec<Job<'a>> = jobs.into_iter().collect();
        let Some(last) = jobs.pop() else {
            return;
        };
        let latch = Arc::new(Latch::new(jobs.len()));
        let guard = WaitGuard(&latch);
        for (n, job) in jobs.into_iter().enumerate() {
            // SAFETY: only the lifetime changes. `guard` waits for the job, which its worker
            // has used up by then, before this function returns or unwinds: all that the job
            // borrows outlives it.
            let job = unsafe { std::mem::transmute::<Job<'a>, Job<'static>>(job) };
            if let Err(mpsc::SendError((job, done))) = self.workers[n].send((job, latch.clone())) {
                // The worker is gone (it cannot be in practice): do the band here.
                job();
                done.finish(false);
            }
        }
        last();
        drop(guard);
        if latch.wait() {
            panic!("NV12 conversion worker panicked");
        }
    }
}

// ------------------------------------------------------------------ smaller frames

/// Makes NV12 frames smaller: each pixel is the average of what lies under it.
pub struct Nv12Shrink {
    from: (usize, usize),
    to: (usize, usize),
    luma: (Axis, Axis),
    chroma: (Axis, Axis),
}

/// Source pixels looked at for every output pixel: enough for a picture up to seven times as
/// large as the video, which no desktop reaches.
const TAPS: usize = 8;

/// Which source pixels lie under each output pixel along one axis, and how much each counts:
/// the first pixel, and a share for each from there on, 256 in total.
struct Axis(Vec<(usize, [u16; TAPS])>);

impl Axis {
    /// `from` is at least `TAPS`.
    fn new(from: usize, to: usize) -> Axis {
        let step = from as f64 / to as f64;
        let one = |i: usize| {
            let start = i as f64 * step;
            let first = (start as usize).min(from - TAPS);
            // How much of the output pixel lies before source pixel `n`, in 256ths. Shares
            // are differences of this, so they always add up to 256.
            let before = |n: usize| (((n as f64 - start) / step).clamp(0.0, 1.0) * 256.0).round();
            let share = |k: usize| (before(first + k + 1) - before(first + k)) as u16;
            (first, std::array::from_fn(share))
        };
        Axis((0..to).map(one).collect())
    }

    /// The most source pixels that count for one output pixel, at its start.
    fn reach(&self) -> usize {
        let used = |(_, shares): &(usize, [u16; TAPS])| {
            TAPS - shares.iter().rev().take_while(|s| **s == 0).count()
        };
        self.0.iter().map(used).max().unwrap_or(TAPS)
    }
}

impl Nv12Shrink {
    /// Sizes are even, and `to` is not larger than `from`.
    pub fn new(from: (usize, usize), to: (usize, usize)) -> Nv12Shrink {
        let half = |(w, h): (usize, usize)| (w / 2, h / 2);
        let axes =
            |a: (usize, usize), b: (usize, usize)| (Axis::new(a.0, b.0), Axis::new(a.1, b.1));
        Nv12Shrink {
            from,
            to,
            luma: axes(from, to),
            chroma: axes(half(from), half(to)),
        }
    }

    pub fn run(&self, src: &[u8], dst: &mut [u8]) {
        let ((sw, sh), (dw, dh)) = (self.from, self.to);
        let (src_y, src_uv) = src.split_at(sw * sh);
        let (dst_y, dst_uv) = dst.split_at_mut(dw * dh);
        let rows = pool().rows_each(dh, pool_threads());
        let bands = dst_y
            .chunks_mut(rows * dw)
            .zip(dst_uv.chunks_mut(rows / 2 * dw))
            .enumerate();
        pool().run(bands.map(|(n, (y, uv))| -> Job<'_> {
            Box::new(move || {
                shrink_plane::<1>(src_y, sw, &self.luma, n * rows, y, dw);
                shrink_plane::<2>(src_uv, sw, &self.chroma, n * rows / 2, uv, dw);
            })
        }));
    }
}

/// Rows `row..` of a plane with `N` values per pixel, `stride` and `dst_stride` bytes a row.
fn shrink_plane<const N: usize>(
    src: &[u8],
    stride: usize,
    axes: &(Axis, Axis),
    row: usize,
    dst: &mut [u8],
    dst_stride: usize,
) {
    #[cfg(any(target_arch = "x86_64", target_arch = "x86"))]
    if has_avx2() {
        // SAFETY: the CPU supports AVX2 (checked at run time).
        unsafe { shrink_plane_avx2::<N>(src, stride, axes, row, dst, dst_stride) };
        return;
    }
    shrink_plane_any::<N>(src, stride, axes, row, dst, dst_stride);
}

/// The same loops compiled for AVX2.
#[cfg(any(target_arch = "x86_64", target_arch = "x86"))]
#[target_feature(enable = "avx2")]
fn shrink_plane_avx2<const N: usize>(
    src: &[u8],
    stride: usize,
    axes: &(Axis, Axis),
    row: usize,
    dst: &mut [u8],
    dst_stride: usize,
) {
    shrink_plane_any::<N>(src, stride, axes, row, dst, dst_stride);
}

#[inline(always)]
fn shrink_plane_any<const N: usize>(
    src: &[u8],
    stride: usize,
    (cols, rows): &(Axis, Axis),
    row: usize,
    dst: &mut [u8],
    dst_stride: usize,
) {
    // Most videos are at least half as large as the picture: three pixels at a time do.
    let few = cols.reach() <= 3;
    // Rows first: shares of bytes that add up to 256 fit 16 bits.
    let mut sums = vec![0u16; stride];
    for (line, (first, shares)) in dst.chunks_exact_mut(dst_stride).zip(&rows.0[row..]) {
        sums.fill(0);
        for (k, share) in shares.iter().enumerate().filter(|(_, share)| **share > 0) {
            let from = &src[(first + k) * stride..][..stride];
            for (sum, v) in sums.iter_mut().zip(from) {
                *sum += u16::from(*v) * share;
            }
        }
        if few {
            shrink_row::<N, 3>(&sums, cols, line);
        } else {
            shrink_row::<N, TAPS>(&sums, cols, line);
        }
    }
}

/// One output row from the sums of the rows under it, looking at `T` pixels for each.
#[inline(always)]
fn shrink_row<const N: usize, const T: usize>(sums: &[u16], cols: &Axis, line: &mut [u8]) {
    let sums = sums.as_chunks::<N>().0;
    for (px, (first, shares)) in line.as_chunks_mut::<N>().0.iter_mut().zip(&cols.0) {
        let Some(under) = sums[*first..].first_chunk::<T>() else {
            continue;
        };
        for c in 0..N {
            let mut acc = 1u32 << 15;
            for k in 0..T {
                acc += u32::from(under[k][c]) * u32::from(shares[k]);
            }
            px[c] = (acc >> 16) as u8;
        }
    }
}

/// Scale a 4-channel 8-bit image (channel order irrelevant). Downscaling averages the source
/// footprint of each destination pixel; upscaling is bilinear.
pub fn scale_4ch(src: &[u8], sw: usize, sh: usize, dw: usize, dh: usize) -> Vec<u8> {
    scale_4ch_crop(src, sw, sh, (0, 0, sw, sh), dw, dh)
}

/// Like `scale_4ch` but only reads `crop = (x, y, w, h)` from the source.
pub fn scale_4ch_crop(
    src: &[u8],
    sw: usize,
    sh: usize,
    crop: (usize, usize, usize, usize),
    dw: usize,
    dh: usize,
) -> Vec<u8> {
    let (cx, cy, cw, ch) = crop;
    let mut out = vec![0u8; dw * dh * 4];
    if dw == 0
        || dh == 0
        || cw == 0
        || ch == 0
        || src.len() < sw * sh * 4
        || cx + cw > sw
        || cy + ch > sh
    {
        return out;
    }
    if cw == dw && ch == dh {
        for y in 0..dh {
            let s = ((cy + y) * sw + cx) * 4;
            out[y * dw * 4..(y + 1) * dw * 4].copy_from_slice(&src[s..s + dw * 4]);
        }
        return out;
    }
    let fx = cw as f32 / dw as f32;
    let fy = ch as f32 / dh as f32;
    if fx > 1.0 || fy > 1.0 {
        shrink(src, sw, crop, dw, dh, &mut out);
    } else {
        enlarge(src, sw, crop, dw, dh, &mut out);
    }
    out
}

/// Each pixel is the average of the source pixels under it.
fn shrink(
    src: &[u8],
    sw: usize,
    (cx, cy, cw, ch): (usize, usize, usize, usize),
    dw: usize,
    dh: usize,
    out: &mut [u8],
) {
    // The source pixels (start, end) under pixel `d` of `n`, along one axis.
    let span = |d: usize, n: usize, len: usize| {
        let f = len as f32 / n as f32;
        let from = (d as f32 * f).floor() as usize;
        let to = (((d + 1) as f32 * f).ceil() as usize).clamp(from + 1, len.max(from + 1));
        let to = to.min(len);
        (from.min(to - 1), to)
    };
    let cols: Vec<(usize, usize)> = (0..dw).map(|dx| span(dx, dw, cw)).collect();
    let widest = cols.iter().map(|c| c.1 - c.0).max().unwrap_or(1);
    // Sums of the source rows under one row of the output, and 2^32 / n (rounded up) for
    // every number of pixels an average is taken of: dividing by that is exact for what fits
    // in the sum of 4096 pixels.
    let mut sums = vec![0u32; cw * 4];
    let mut shares = vec![0u64; widest + 1];
    let mut rows_shared = 0;
    for (dy, line) in out.chunks_exact_mut(dw * 4).enumerate() {
        let (y0, y1) = span(dy, dh, ch);
        sums.fill(0);
        for y in cy + y0..cy + y1 {
            let from = &src[(y * sw + cx) * 4..][..cw * 4];
            for (sum, v) in sums.iter_mut().zip(from) {
                *sum += *v as u32;
            }
        }
        let rows = y1 - y0;
        if rows != rows_shared {
            rows_shared = rows;
            for (len, share) in shares.iter_mut().enumerate().skip(1) {
                *share = (1u64 << 32).div_ceil((len * rows) as u64);
            }
        }
        for (px, &(x0, x1)) in line.as_chunks_mut::<4>().0.iter_mut().zip(&cols) {
            let mut acc = [0u32; 4];
            for s in sums[x0 * 4..x1 * 4].as_chunks::<4>().0 {
                for c in 0..4 {
                    acc[c] += s[c];
                }
            }
            let n = ((x1 - x0) * rows) as u32;
            for c in 0..4 {
                let sum = acc[c] + n / 2;
                px[c] = if n < 4096 {
                    ((sum as u64 * shares[x1 - x0]) >> 32) as u8
                } else {
                    (sum / n) as u8
                };
            }
        }
    }
}

/// Bilinear.
fn enlarge(
    src: &[u8],
    sw: usize,
    (cx, cy, cw, ch): (usize, usize, usize, usize),
    dw: usize,
    dh: usize,
    out: &mut [u8],
) {
    // The two source pixels next to pixel `d` of `n`, along one axis, and how much the
    // second counts.
    let between = |d: usize, n: usize, start: usize, len: usize| {
        let f = len as f32 / n as f32;
        let at = (start as f32 + (d as f32 + 0.5) * f - 0.5)
            .clamp(start as f32, (start + len - 1) as f32);
        let i = at.floor() as usize;
        (i, (i + 1).min(start + len - 1), at - i as f32)
    };
    let cols: Vec<(usize, usize, f32)> = (0..dw).map(|dx| between(dx, dw, cx, cw)).collect();
    for (dy, line) in out.chunks_exact_mut(dw * 4).enumerate() {
        let (y0, y1, ty) = between(dy, dh, cy, ch);
        let upper = src[y0 * sw * 4..][..sw * 4].as_chunks::<4>().0;
        let lower = src[y1 * sw * 4..][..sw * 4].as_chunks::<4>().0;
        for (px, &(x0, x1, tx)) in line.as_chunks_mut::<4>().0.iter_mut().zip(&cols) {
            let (a, b, c, d) = (&upper[x0], &upper[x1], &lower[x0], &lower[x1]);
            for i in 0..4 {
                let top = a[i] as f32 * (1.0 - tx) + b[i] as f32 * tx;
                let bot = c[i] as f32 * (1.0 - tx) + d[i] as f32 * tx;
                px[i] = (top * (1.0 - ty) + bot * ty + 0.5) as u8;
            }
        }
    }
}

/// Largest size not exceeding `max_w` x `max_h` (0 = unbounded) that keeps the aspect ratio.
pub fn fit_within(w: u32, h: u32, max_w: u32, max_h: u32) -> (u32, u32) {
    let mut s = 1.0f64;
    if max_w > 0 && w > max_w {
        s = s.min(max_w as f64 / w as f64);
    }
    if max_h > 0 && h > max_h {
        s = s.min(max_h as f64 / h as f64);
    }
    (
        ((w as f64 * s).round() as u32).max(1),
        ((h as f64 * s).round() as u32).max(1),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shrinking_averages_what_lies_under_each_pixel() {
        for (from, to) in [(6400, 4096), (3600, 2788), (100, 99), (64, 64), (90, 34)] {
            let axis = Axis::new(from, to);
            for (first, shares) in axis.0 {
                assert_eq!(shares.iter().sum::<u16>(), 256, "{from} to {to}, {first}");
                assert!(first + TAPS <= from);
            }
        }
        // Half the size: the mean of 2x2 blocks, in both planes.
        let (w, h) = (64usize, 40usize);
        let src: Vec<u8> = (0..w * h * 3 / 2).map(|i| (i * 37 % 251) as u8).collect();
        let mut got = vec![0u8; w / 2 * (h / 2) * 3 / 2];
        Nv12Shrink::new((w, h), (w / 2, h / 2)).run(&src, &mut got);
        let mean = |plane: &[u8], x: usize, y: usize, step: usize| {
            let at = |dx: usize, dy: usize| u32::from(plane[(y + dy) * w + x + dx * step]);
            ((at(0, 0) + at(1, 0) + at(0, 1) + at(1, 1) + 2) / 4) as u8
        };
        let (luma, chroma) = src.split_at(w * h);
        for y in 0..h / 2 {
            for x in 0..w / 2 {
                assert_eq!(
                    got[y * w / 2 + x],
                    mean(luma, x * 2, y * 2, 1),
                    "luma {x},{y}"
                );
            }
        }
        for y in 0..h / 4 {
            for x in 0..w / 2 {
                let from = x / 2 * 4 + x % 2;
                let at = w / 2 * (h / 2) + y * w / 2 + x;
                assert_eq!(got[at], mean(chroma, from, y * 2, 2), "chroma {x},{y}");
            }
        }
        // A plain picture stays plain at an odd ratio.
        let mut got = vec![0u8; 41 * 2 * 26 * 3 / 2];
        Nv12Shrink::new((128, 40), (82, 26)).run(&vec![200; 128 * 40 * 3 / 2], &mut got);
        assert!(got.iter().all(|v| *v == 200));
    }

    /// `cargo test -p stinkshot-record --release --lib bench_shrink -- --ignored --nocapture`
    #[test]
    #[ignore = "benchmark; prints timings"]
    fn bench_shrink() {
        let (from, to) = ((6400usize, 2160usize), (4096usize, 1382usize));
        let src: Vec<u8> = (0..from.0 * from.1 * 3 / 2)
            .map(|i| (i * 37) as u8)
            .collect();
        let mut dst = vec![0u8; to.0 * to.1 * 3 / 2];
        let shrink = Nv12Shrink::new(from, to);
        let mut ms: Vec<f64> = (0..40)
            .map(|_| {
                let t = std::time::Instant::now();
                shrink.run(&src, &mut dst);
                t.elapsed().as_secs_f64() * 1000.0
            })
            .collect();
        ms.sort_by(f64::total_cmp);
        println!("{from:?} to {to:?}: {:.1} ms, best {:.1} ms", ms[20], ms[0]);
    }

    /// The converter as it was before the worker pool (Nov 2026): the oracle every new path
    /// must match bit for bit.
    mod reference {
        /// Scaling as it was before Dec 2026, one pixel at a time.
        pub fn scale_4ch_crop(
            src: &[u8],
            sw: usize,
            crop: (usize, usize, usize, usize),
            dw: usize,
            dh: usize,
        ) -> Vec<u8> {
            let (cx, cy, cw, ch) = crop;
            let mut out = vec![0u8; dw * dh * 4];
            let fx = cw as f32 / dw as f32;
            let fy = ch as f32 / dh as f32;
            for dy in 0..dh {
                for dx in 0..dw {
                    let o = (dy * dw + dx) * 4;
                    if fx > 1.0 || fy > 1.0 {
                        let x0 = cx + (dx as f32 * fx).floor() as usize;
                        let x1 =
                            (cx + ((dx + 1) as f32 * fx).ceil() as usize).clamp(x0 + 1, cx + cw);
                        let y0 = cy + (dy as f32 * fy).floor() as usize;
                        let y1 =
                            (cy + ((dy + 1) as f32 * fy).ceil() as usize).clamp(y0 + 1, cy + ch);
                        let x0 = x0.min(x1 - 1);
                        let y0 = y0.min(y1 - 1);
                        let mut acc = [0u32; 4];
                        for y in y0..y1 {
                            for x in x0..x1 {
                                let i = (y * sw + x) * 4;
                                for c in 0..4 {
                                    acc[c] += src[i + c] as u32;
                                }
                            }
                        }
                        let n = ((x1 - x0) * (y1 - y0)) as u32;
                        for c in 0..4 {
                            out[o + c] = ((acc[c] + n / 2) / n) as u8;
                        }
                    } else {
                        let sx = (cx as f32 + (dx as f32 + 0.5) * fx - 0.5)
                            .clamp(cx as f32, (cx + cw - 1) as f32);
                        let sy = (cy as f32 + (dy as f32 + 0.5) * fy - 0.5)
                            .clamp(cy as f32, (cy + ch - 1) as f32);
                        let x0 = sx.floor() as usize;
                        let y0 = sy.floor() as usize;
                        let x1 = (x0 + 1).min(cx + cw - 1);
                        let y1 = (y0 + 1).min(cy + ch - 1);
                        let tx = sx - x0 as f32;
                        let ty = sy - y0 as f32;
                        for c in 0..4 {
                            let p = |x: usize, y: usize| src[(y * sw + x) * 4 + c] as f32;
                            let top = p(x0, y0) * (1.0 - tx) + p(x1, y0) * tx;
                            let bot = p(x0, y1) * (1.0 - tx) + p(x1, y1) * tx;
                            out[o + c] = (top * (1.0 - ty) + bot * ty + 0.5) as u8;
                        }
                    }
                }
            }
            out
        }

        pub fn bgra_to_nv12(src: &[u8], stride: usize, w: usize, h: usize, dst: &mut [u8]) {
            let (y_plane, uv_plane) = dst.split_at_mut(w * h);
            let uv_plane = &mut uv_plane[..w * h / 2];
            convert_rows(src, stride, w, 0, h, y_plane, uv_plane);
        }

        /// The old multi-threaded entry: four OS threads spawned per call.
        pub fn bgra_to_nv12_spawning(
            src: &[u8],
            stride: usize,
            w: usize,
            h: usize,
            dst: &mut [u8],
        ) {
            let (y_plane, uv_plane) = dst.split_at_mut(w * h);
            let uv_plane = &mut uv_plane[..w * h / 2];
            let threads = 4;
            let pairs = h / 2;
            let per = pairs.div_ceil(threads);
            std::thread::scope(|s| {
                let mut y_rest = y_plane;
                let mut uv_rest = uv_plane;
                let mut row = 0usize;
                while row < h {
                    let rows = (per * 2).min(h - row);
                    let (y_band, yr) = y_rest.split_at_mut(rows * w);
                    let (uv_band, uvr) = uv_rest.split_at_mut(rows / 2 * w);
                    y_rest = yr;
                    uv_rest = uvr;
                    let r0 = row;
                    s.spawn(move || convert_rows(src, stride, w, r0, r0 + rows, y_band, uv_band));
                    row += rows;
                }
            });
        }

        pub fn convert_rows(
            src: &[u8],
            stride: usize,
            w: usize,
            r0: usize,
            r1: usize,
            y_out: &mut [u8],
            uv_out: &mut [u8],
        ) {
            let mut r = r0;
            while r < r1 {
                let row_a = &src[r * stride..r * stride + w * 4];
                let row_b = &src[(r + 1) * stride..(r + 1) * stride + w * 4];
                let ya = (r - r0) * w;
                let yb = ya + w;
                let uvo = (r - r0) / 2 * w;
                for x in (0..w).step_by(2) {
                    let mut u_sum = 0i32;
                    let mut v_sum = 0i32;
                    for (row, yoff) in [(row_a, ya), (row_b, yb)] {
                        for dx in 0..2 {
                            let i = (x + dx) * 4;
                            let b = row[i] as i32;
                            let g = row[i + 1] as i32;
                            let rr = row[i + 2] as i32;
                            y_out[yoff + x + dx] =
                                (((47 * rr + 157 * g + 16 * b + 128) >> 8) + 16) as u8;
                            u_sum += ((-26 * rr - 87 * g + 112 * b + 128) >> 8) + 128;
                            v_sum += ((112 * rr - 102 * g - 10 * b + 128) >> 8) + 128;
                        }
                    }
                    uv_out[uvo + x] = ((u_sum + 2) >> 2).clamp(0, 255) as u8;
                    uv_out[uvo + x + 1] = ((v_sum + 2) >> 2).clamp(0, 255) as u8;
                }
                r += 2;
            }
        }
    }

    /// xorshift64*: deterministic noise without a dependency.
    fn noise(len: usize, seed: u64) -> Vec<u8> {
        let mut s = seed | 1;
        (0..len)
            .map(|_| {
                s ^= s >> 12;
                s ^= s << 25;
                s ^= s >> 27;
                (s.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 56) as u8
            })
            .collect()
    }

    fn solid(w: usize, h: usize, b: u8, g: u8, r: u8) -> Vec<u8> {
        let mut v = vec![0u8; w * h * 4];
        for p in v.as_chunks_mut::<4>().0 {
            p.copy_from_slice(&[b, g, r, 255]);
        }
        v
    }

    fn nv12(src: &[u8], w: usize, h: usize) -> Vec<u8> {
        let mut dst = vec![0u8; w * h * 3 / 2];
        bgra_to_nv12(src, w * 4, w, h, &mut dst);
        dst
    }

    fn reference_nv12(src: &[u8], stride: usize, w: usize, h: usize) -> Vec<u8> {
        let mut dst = vec![0u8; w * h * 3 / 2];
        reference::bgra_to_nv12(src, stride, w, h, &mut dst);
        dst
    }

    #[test]
    fn nv12_black_white() {
        let (w, h) = (8, 8);
        let d = nv12(&solid(w, h, 0, 0, 0), w, h);
        assert!(d[..w * h].iter().all(|&y| y == 16));
        assert!(d[w * h..].iter().all(|&c| c == 128));
        let d = nv12(&solid(w, h, 255, 255, 255), w, h);
        assert!(d[..w * h].iter().all(|&y| (234..=236).contains(&y)));
        assert!(d[w * h..].iter().all(|&c| (127..=129).contains(&c)));
    }

    #[test]
    fn nv12_red_has_high_v_low_u() {
        let (w, h) = (4, 4);
        let d = nv12(&solid(w, h, 0, 0, 255), w, h);
        let (u, v) = (d[w * h], d[w * h + 1]);
        assert!(v > 230, "v={v}");
        assert!(u < 120, "u={u}");
        let y = d[0];
        assert!((60..70).contains(&y), "y={y}");
    }

    #[test]
    fn nv12_matches_the_old_converter_on_noise() {
        // Small frames (one band), odd row padding, and pooled sizes.
        for (i, &(w, h, pad)) in [
            (2, 2, 0),
            (6, 4, 4),
            (64, 32, 0),
            (318, 18, 12),
            (640, 360, 0),
            (1282, 722, 36),
            (1920, 1080, 0),
            (3840, 2160, 64),
        ]
        .iter()
        .enumerate()
        {
            let stride = w * 4 + pad;
            let src = noise(stride * h, 0x5eed + i as u64);
            let mut new = vec![0u8; w * h * 3 / 2];
            bgra_to_nv12(&src, stride, w, h, &mut new);
            assert!(
                new == reference_nv12(&src, stride, w, h),
                "{w}x{h} stride {stride}"
            );
        }
    }

    #[test]
    fn nv12_extremes_match_the_old_converter() {
        // Every combination of 0 and 255 per channel, plus near-boundary values, in each
        // position of a 2x2 block.
        let vals = [0u8, 1, 127, 128, 254, 255];
        let mut px = Vec::new();
        for &b in &vals {
            for &g in &vals {
                for &r in &vals {
                    px.extend_from_slice(&[b, g, r, 255]);
                }
            }
        }
        let n = px.len() / 4; // 216 pixels
        let (w, h) = (n, 2);
        let mut src = px.clone();
        src.extend(px.iter().rev());
        let mut new = vec![0u8; w * h * 3 / 2];
        bgra_to_nv12(&src, w * 4, w, h, &mut new);
        assert_eq!(new, reference_nv12(&src, w * 4, w, h));
    }

    #[test]
    fn generic_and_dispatched_paths_agree() {
        let (w, h) = (1000, 40);
        let src = noise(w * h * 4, 7);
        let mut a = vec![0u8; w * h * 3 / 2];
        let mut b = vec![0u8; w * h * 3 / 2];
        {
            let (y, uv) = a.split_at_mut(w * h);
            band_generic(&src, w * 4, 0, w, h, y, uv, w);
        }
        {
            let (y, uv) = b.split_at_mut(w * h);
            band(&src, w * 4, 0, w, h, y, uv, w);
        }
        assert_eq!(a, b);
    }

    #[test]
    fn rect_conversion_touches_only_the_rect() {
        let (w, h) = (96, 64);
        let stride = w * 4 + 8;
        let src = noise(stride * h, 11);
        let full = reference_nv12(&src, stride, w, h);
        let mut dst = vec![0xAAu8; w * h * 3 / 2];
        let rect = (10, 6, 30, 20);
        bgra_to_nv12_rect(&src[6 * stride + 10 * 4..], stride, rect, &mut dst, w, h);
        for y in 0..h {
            for x in 0..w {
                let inside = (10..40).contains(&x) && (6..26).contains(&y);
                let want = if inside { full[y * w + x] } else { 0xAA };
                assert_eq!(dst[y * w + x], want, "Y at {x},{y}");
            }
        }
        for cy in 0..h / 2 {
            for x in 0..w {
                let inside = (10..40).contains(&x) && (3..13).contains(&cy);
                let i = w * h + cy * w + x;
                let want = if inside { full[i] } else { 0xAA };
                assert_eq!(dst[i], want, "UV at {x},{cy}");
            }
        }
    }

    #[test]
    fn a_patch_at_the_frame_corner_converts_like_the_whole_frame() {
        let (w, h) = (64, 48);
        let src = noise(w * h * 4, 21);
        let full = reference_nv12(&src, w * 4, w, h);
        // A separate 10x8 patch holding the frame's bottom-right pixels.
        let (rx, ry, rw, rh) = (54, 40, 10, 8);
        let mut patch = Vec::new();
        for y in ry..ry + rh {
            patch.extend_from_slice(&src[(y * w + rx) * 4..(y * w + rx + rw) * 4]);
        }
        let mut dst = full.clone();
        for b in &mut dst {
            *b = !*b;
        }
        // Redraw everything outside the patch from the frame, the patch from its own copy.
        bgra_to_nv12_rect(&src, w * 4, (0, 0, w, ry), &mut dst, w, h);
        bgra_to_nv12_rect(&src[ry * w * 4..], w * 4, (0, ry, rx, rh), &mut dst, w, h);
        bgra_to_nv12_rect(&patch, rw * 4, (rx, ry, rw, rh), &mut dst, w, h);
        assert_eq!(dst, full);
    }

    #[test]
    fn pool_is_correct_under_concurrent_callers() {
        let (w, h) = (1280, 720);
        let frames: Vec<Vec<u8>> = (0..6).map(|i| noise(w * h * 4, 100 + i)).collect();
        let want: Vec<Vec<u8>> = frames
            .iter()
            .map(|f| reference_nv12(f, w * 4, w, h))
            .collect();
        std::thread::scope(|s| {
            for (f, wnt) in frames.iter().zip(&want) {
                s.spawn(move || {
                    for _ in 0..5 {
                        assert!(nv12(f, w, h) == *wnt);
                    }
                });
            }
        });
    }

    #[test]
    fn nv12_respects_stride() {
        let (w, h, stride) = (4usize, 2usize, 24usize);
        let mut src = vec![255u8; stride * h];
        for y in 0..h {
            for x in 0..w {
                src[y * stride + x * 4..y * stride + x * 4 + 4].copy_from_slice(&[0, 0, 0, 255]);
            }
        }
        let mut dst = vec![0u8; w * h * 3 / 2];
        bgra_to_nv12(&src, stride, w, h, &mut dst);
        assert!(dst[..w * h].iter().all(|&y| y == 16));
    }

    /// `cargo test -p stinkshot-record --release --lib bench_nv12 -- --ignored --nocapture`
    #[test]
    #[ignore = "benchmark; prints timings"]
    fn bench_nv12() {
        fn median(mut v: Vec<f64>) -> f64 {
            v.sort_by(|a, b| a.total_cmp(b));
            v[v.len() / 2]
        }
        fn time(runs: usize, mut f: impl FnMut()) -> f64 {
            f();
            median(
                (0..runs)
                    .map(|_| {
                        let t = std::time::Instant::now();
                        f();
                        t.elapsed().as_secs_f64() * 1000.0
                    })
                    .collect(),
            )
        }
        for (w, h) in [(1920usize, 1080usize), (2560, 1440), (3840, 2160)] {
            let stride = w * 4;
            let src = noise(stride * h, 3);
            let mut dst = vec![0u8; w * h * 3 / 2];
            let old1 = time(15, || reference::bgra_to_nv12(&src, stride, w, h, &mut dst));
            let old4 = time(30, || {
                reference::bgra_to_nv12_spawning(&src, stride, w, h, &mut dst)
            });
            let gen1 = time(15, || {
                let (y, uv) = dst.split_at_mut(w * h);
                band_generic(&src, stride, 0, w, h, y, &mut uv[..w * h / 2], w)
            });
            let new1 = time(15, || {
                let (y, uv) = dst.split_at_mut(w * h);
                band(&src, stride, 0, w, h, y, &mut uv[..w * h / 2], w)
            });
            let pooled = time(60, || bgra_to_nv12(&src, stride, w, h, &mut dst));
            println!(
                "{w}x{h}: old 1 thread {old1:.2} ms, old 4 spawned threads {old4:.2} ms, \
                 new generic 1 thread {gen1:.2} ms, new dispatched 1 thread {new1:.2} ms, \
                 new pooled ({} threads) {pooled:.2} ms",
                pool_threads()
            );
        }
    }

    #[test]
    fn scaling_matches_the_reference() {
        let (sw, sh) = (97usize, 61usize);
        let mut s = 5u32;
        let src: Vec<u8> = (0..sw * sh * 4)
            .map(|_| {
                s ^= s << 13;
                s ^= s >> 17;
                s ^= s << 5;
                s as u8
            })
            .collect();
        let crops = [
            (0, 0, 97, 61),
            (18, 0, 61, 61),
            (3, 7, 80, 21),
            (96, 60, 1, 1),
        ];
        let sizes = [
            (1, 1),
            (2, 3),
            (24, 15),
            (48, 30),
            (60, 60),
            (96, 61),
            (97, 62),
            (200, 10),
        ];
        for crop in crops {
            for (dw, dh) in sizes.into_iter().chain([(10, 200), (150, 130)]) {
                let got = scale_4ch_crop(&src, sw, sh, crop, dw, dh);
                let want = reference::scale_4ch_crop(&src, sw, crop, dw, dh);
                assert!(got == want, "{crop:?} to {dw}x{dh}");
            }
        }
    }

    /// `cargo test -p stinkshot-record --release --lib bench_scale -- --ignored --nocapture`
    #[test]
    #[ignore = "benchmark; prints timings"]
    fn bench_scale() {
        for (what, sw, sh, dw, dh) in [
            ("webcam", 720usize, 720usize, 400usize, 400usize),
            ("4K to an 800 px GIF", 3840, 2160, 800, 450),
            ("webcam, larger", 480, 480, 800, 800),
        ] {
            let src: Vec<u8> = (0..sw * sh * 4).map(|i| ((i * 7919) >> 3) as u8).collect();
            let time = |f: &dyn Fn() -> Vec<u8>| {
                let t = std::time::Instant::now();
                for _ in 0..10 {
                    std::hint::black_box(f());
                }
                t.elapsed().as_secs_f64() * 100.0
            };
            let old = time(&|| reference::scale_4ch_crop(&src, sw, (0, 0, sw, sh), dw, dh));
            let new = time(&|| scale_4ch(&src, sw, sh, dw, dh));
            println!("{what}: {old:.1} -> {new:.1} ms");
        }
    }

    #[test]
    fn scale_down_averages() {
        let mut src = vec![0u8; 4 * 4 * 4];
        for (i, p) in src.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let x = i % 4;
            let v = if x < 2 { 0 } else { 200 };
            p.copy_from_slice(&[v, v, v, 255]);
        }
        let out = scale_4ch(&src, 4, 4, 2, 2);
        assert_eq!(&out[0..4], &[0, 0, 0, 255]);
        assert_eq!(&out[4..8], &[200, 200, 200, 255]);
    }

    #[test]
    fn scale_identity_and_up() {
        let src = solid(3, 3, 10, 20, 30);
        assert_eq!(scale_4ch(&src, 3, 3, 3, 3), src);
        let up = scale_4ch(&src, 3, 3, 6, 6);
        assert_eq!(up.len(), 6 * 6 * 4);
        assert!(
            up.as_chunks::<4>()
                .0
                .iter()
                .all(|p| *p == [10, 20, 30, 255])
        );
    }

    #[test]
    fn scale_crop_reads_only_region() {
        let mut src = vec![0u8; 8 * 8 * 4];
        for y in 0..8 {
            for x in 0..8 {
                let i = (y * 8 + x) * 4;
                let v = if (2..6).contains(&x) && (2..6).contains(&y) {
                    255
                } else {
                    0
                };
                src[i..i + 4].copy_from_slice(&[v, v, v, 255]);
            }
        }
        let out = scale_4ch_crop(&src, 8, 8, (2, 2, 4, 4), 2, 2);
        assert!(
            out.as_chunks::<4>()
                .0
                .iter()
                .all(|p| *p == [255, 255, 255, 255])
        );
    }

    #[test]
    fn fit_within_cases() {
        assert_eq!(fit_within(1920, 1080, 0, 0), (1920, 1080));
        assert_eq!(fit_within(1920, 1080, 960, 0), (960, 540));
        assert_eq!(fit_within(1920, 1080, 0, 90), (160, 90));
        assert_eq!(fit_within(100, 50, 500, 500), (100, 50));
    }
}
