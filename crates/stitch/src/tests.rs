use super::*;

struct Lcg(u64);
impl Lcg {
    fn next(&mut self) -> u32 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (self.0 >> 33) as u32
    }
}

/// The synthetic frames carry a 6 px scrollbar whose thumb moves; most tests compare
/// the full width, so they keep it.
fn no_trim() -> StitchOptions {
    StitchOptions {
        trim_scrollbar: false,
        ..StitchOptions::default()
    }
}

const W: usize = 120;
const SB: usize = 6; // scrollbar columns (right edge)

fn noise_row(rng: &mut Lcg, w: usize) -> Vec<u8> {
    let mut row = Vec::with_capacity(w * 4);
    let mut x = 0;
    while x < w {
        let len = 2 + (rng.next() % 9) as usize;
        let ink = !rng.next().is_multiple_of(3);
        let v = if ink {
            20 + (rng.next() % 120) as u8
        } else {
            250
        };
        let tint = (rng.next() % 40) as u8;
        for _ in 0..len.min(w - x) {
            row.extend_from_slice(&[v, v.saturating_add(tint), v, 255]);
        }
        x += len;
    }
    row
}

fn make_rows(seed: u64, n: usize, w: usize) -> Vec<Vec<u8>> {
    let mut rng = Lcg(seed);
    (0..n).map(|_| noise_row(&mut rng, w)).collect()
}

/// Page with repeated rows and a blank block to tempt false matches.
fn make_page(n: usize) -> Vec<Vec<u8>> {
    let mut page = make_rows(1, n, W);
    for r in 40..48 {
        page[r] = page[39].clone();
    }
    for r in (97..n).step_by(97) {
        page[r] = page[r - 1].clone();
    }
    for row in page.iter_mut().take(760.min(n)).skip(700) {
        *row = vec![255; W * 4];
    }
    page
}

fn frame(
    page: &[Vec<u8>],
    header: &[Vec<u8>],
    footer: &[Vec<u8>],
    s: usize,
    v: usize,
    phase: usize,
    jitter: bool,
) -> Rgba {
    let band = v - header.len() - footer.len();
    let mut rows: Vec<&Vec<u8>> = Vec::new();
    rows.extend(header.iter());
    rows.extend(page[s..s + band].iter());
    rows.extend(footer.iter());
    let mut data = Vec::with_capacity(W * v * 4);
    for (y, row) in rows.iter().enumerate() {
        let mut row = (*row).clone();
        // Scrollbar thumb that moves with the phase.
        let thumb = (phase * 13) % (v - 20);
        for x in W - SB..W {
            let on = y >= thumb && y < thumb + 20;
            let c = if on { 90 } else { 230 };
            row[x * 4..x * 4 + 4].copy_from_slice(&[c, c, c, 255]);
        }
        if jitter && y >= header.len() && y < v - footer.len() {
            // Subpixel-AA style jitter on a few percent of pixels.
            for x in (7..W - SB - 1).step_by(1 + (y + phase) % 67) {
                let j = 1 + ((x + y + phase) % 4) as u8;
                row[x * 4] = row[x * 4].saturating_add(j);
            }
        }
        data.extend_from_slice(&row);
    }
    Rgba::from_raw(W as u32, v as u32, data)
}

/// Compare stitched output with the expected rows, ignoring scrollbar columns.
fn assert_matches(out: &Rgba, expected: &[&Vec<u8>]) {
    assert_matches_tol(out, expected, 0);
}

fn assert_matches_tol(out: &Rgba, expected: &[&Vec<u8>], tol: u8) {
    assert_eq!(out.height as usize, expected.len(), "height");
    assert_eq!(out.width as usize, W);
    for (y, exp) in expected.iter().enumerate() {
        let a = &out.data[y * W * 4..y * W * 4 + (W - SB) * 4];
        let b = &exp[..(W - SB) * 4];
        let ok = a.iter().zip(b).all(|(p, q)| p.abs_diff(*q) <= tol);
        assert!(ok, "row {y} differs");
    }
}

struct Setup {
    page: Vec<Vec<u8>>,
    header: Vec<Vec<u8>>,
    footer: Vec<Vec<u8>>,
    v: usize,
}

fn setup(page_rows: usize) -> Setup {
    Setup {
        page: make_page(page_rows),
        header: make_rows(777, 30, W),
        footer: make_rows(888, 24, W),
        v: 300,
    }
}

fn run(s: &Setup, step: usize, jitter: bool, opts: StitchOptions) -> (Stitcher, Vec<PushResult>) {
    let band = s.v - s.header.len() - s.footer.len();
    let last = s.page.len() - band;
    let mut st = Stitcher::new(opts);
    let mut results = Vec::new();
    let mut off = 0;
    let mut phase = 0;
    loop {
        results.push(st.push(&frame(
            &s.page, &s.header, &s.footer, off, s.v, phase, jitter,
        )));
        phase += 1;
        if off == last {
            break;
        }
        off = (off + step).min(last);
    }
    (st, results)
}

fn expected(s: &Setup) -> Vec<&Vec<u8>> {
    s.header
        .iter()
        .chain(s.page.iter())
        .chain(s.footer.iter())
        .collect()
}

#[test]
fn stitches_page_with_sticky_header_footer_and_partial_last_scroll() {
    let s = setup(1500);
    let (mut st, results) = run(&s, 200, false, no_trim());
    assert!(
        results
            .iter()
            .all(|r| matches!(r, PushResult::Appended { .. })),
        "{results:?}"
    );
    // Last scroll is partial: (1500 - 246) % 200 = 54.
    assert_eq!(
        results.last(),
        Some(&PushResult::Appended { added_rows: 54 })
    );
    // Two more identical frames end the capture.
    let again = frame(&s.page, &s.header, &s.footer, 1500 - 246, s.v, 99, false);
    assert_eq!(st.push(&again), PushResult::Unchanged);
    assert_eq!(st.push(&again), PushResult::End);
    assert_eq!(st.height() as usize, 30 + 1500 + 24);
    assert_eq!(st.frames(), results.len());
    assert_matches(&st.finish(), &expected(&s));
}

#[test]
fn stitches_with_various_steps_and_jitter() {
    for (step, jitter) in [(90, false), (150, true), (215, true), (37, true)] {
        let s = setup(1100);
        let (st, results) = run(&s, step, jitter, no_trim());
        assert!(
            results
                .iter()
                .all(|r| matches!(r, PushResult::Appended { .. })),
            "step {step}: {results:?}"
        );
        assert_matches_tol(&st.finish(), &expected(&s), if jitter { 4 } else { 0 });
    }
}

#[test]
fn identical_frames_end_after_two() {
    let s = setup(600);
    let f = frame(&s.page, &s.header, &s.footer, 0, s.v, 0, false);
    let mut st = Stitcher::new(no_trim());
    assert_eq!(st.push(&f), PushResult::Appended { added_rows: 300 });
    assert_eq!(st.push(&f), PushResult::Unchanged);
    assert_eq!(st.push(&f), PushResult::End);
    assert_eq!(st.height(), 300);
    assert_eq!(st.frames(), 1);
    assert_eq!(st.finish().data, f.data);
}

#[test]
fn nonsense_frame_fails() {
    let s = setup(600);
    let mut st = Stitcher::new(no_trim());
    st.push(&frame(&s.page, &s.header, &s.footer, 0, s.v, 0, false));
    let other = make_rows(31337, 300, W);
    let data: Vec<u8> = other.iter().flatten().copied().collect();
    assert_eq!(
        st.push(&Rgba::from_raw(W as u32, 300, data)),
        PushResult::Failed
    );
    // State is intact: a real next frame still stitches.
    let r = st.push(&frame(&s.page, &s.header, &s.footer, 100, s.v, 1, false));
    assert_eq!(r, PushResult::Appended { added_rows: 100 });
}

#[test]
fn size_mismatch_fails_without_panic() {
    let s = setup(600);
    let mut st = Stitcher::new(no_trim());
    st.push(&frame(&s.page, &s.header, &s.footer, 0, s.v, 0, false));
    assert_eq!(
        st.push(&Rgba::filled(W as u32 + 1, 300, [1, 2, 3, 255])),
        PushResult::Failed
    );
    assert_eq!(
        st.push(&Rgba::filled(W as u32, 299, [1, 2, 3, 255])),
        PushResult::Failed
    );
    assert_eq!(st.push(&Rgba::new(0, 0)), PushResult::Failed);
    let bad = Rgba {
        width: 10,
        height: 10,
        data: vec![0; 5],
    };
    assert_eq!(st.push(&bad), PushResult::Failed);
    assert_eq!(
        Stitcher::new(no_trim()).push(&Rgba::new(0, 5)),
        PushResult::Failed
    );
}

#[test]
fn max_height_cap() {
    let s = setup(1500);
    let opts = StitchOptions {
        max_height: 700,
        tolerance: 6,
        trim_scrollbar: false,
    };
    let (mut st, results) = run(&s, 200, false, opts);
    assert!(results.len() > 2);
    assert_eq!(st.height(), 700);
    // Once capped, further pushes report End.
    let f = frame(&s.page, &s.header, &s.footer, 1254, s.v, 0, false);
    assert_eq!(st.push(&f), PushResult::End);
    let out = st.finish();
    assert_eq!(out.height, 700);
    let mut exp: Vec<&Vec<u8>> = s.header.iter().collect();
    exp.extend(s.page.iter().take(700 - 30 - 24));
    exp.extend(s.footer.iter());
    assert_matches(&out, &exp);
}

#[test]
fn no_fixed_regions_and_trivial_finish() {
    let page = make_page(900);
    let mut st = Stitcher::new(no_trim());
    let mut off = 0;
    while off + 200 <= 900 {
        let data: Vec<u8> = page[off..off + 200].iter().flatten().copied().collect();
        let r = st.push(&Rgba::from_raw(W as u32, 200, data));
        assert!(matches!(r, PushResult::Appended { .. }), "{r:?}");
        off += 150;
    }
    let out = st.finish();
    let top: Vec<&Vec<u8>> = page.iter().take(out.height as usize).collect();
    assert_eq!(out.height as usize, 800);
    assert_matches(&out, &top);

    let mut one = Stitcher::new(no_trim());
    one.push(&Rgba::filled(4, 4, [9, 9, 9, 255]));
    assert_eq!(one.finish().height, 4);
    assert_eq!(Stitcher::new(no_trim()).finish().height, 0);
}

#[test]
fn push_speed_1080p() {
    let (w, h) = (1920usize, 1080usize);
    let rows = make_rows(5, h + 400, w);
    let mk = |off: usize| {
        let data: Vec<u8> = rows[off..off + h].iter().flatten().copied().collect();
        Rgba::from_raw(w as u32, h as u32, data)
    };
    let (first, next) = (mk(0), mk(300));
    // The best of a few: the other tests run at the same time.
    let el = (0..8)
        .map(|_| {
            let mut st = Stitcher::new(no_trim());
            st.push(&first);
            let t = std::time::Instant::now();
            let r = st.push(&next);
            let el = t.elapsed();
            assert_eq!(r, PushResult::Appended { added_rows: 300 });
            el
        })
        .min()
        .unwrap();
    eprintln!("1080p push: {el:?}");
    if !cfg!(debug_assertions) {
        assert!(el.as_millis() < 30, "push took {el:?}");
    }
}

/// A comment-thread-like page with a 30-row period: 14 unique text rows, 10 blank rows
/// and 6 identical toolbar rows.
fn periodic_page(w: usize, rows: usize) -> Vec<Vec<u8>> {
    let mut rng = Lcg(77);
    let toolbar: Vec<u8> = (0..w)
        .flat_map(|x| {
            let v = if x % 16 < 5 { 90 } else { 245 };
            [v, v, v, 255]
        })
        .collect();
    (0..rows)
        .map(|y| match y % 30 {
            0..14 => {
                let mut r = vec![255u8; w * 4];
                for x in w / 20..w * 3 / 4 {
                    if rng.next().is_multiple_of(5) {
                        let v = (rng.next() % 120) as u8;
                        r[x * 4..x * 4 + 3].copy_from_slice(&[v, v, v]);
                    }
                }
                r
            }
            14..24 => vec![255u8; w * 4],
            _ => toolbar.clone(),
        })
        .collect()
}

fn page_frame(page: &[Vec<u8>], w: usize, off: usize, h: usize) -> Rgba {
    let data: Vec<u8> = page[off..off + h].iter().flatten().copied().collect();
    Rgba::from_raw(w as u32, h as u32, data)
}

#[test]
fn periodic_page_never_matches_a_frame_without_overlap() {
    let (w, h) = (400usize, 400usize);
    let page = periodic_page(w, 3000);
    for jump in [1000usize, 1600, 2300] {
        let mut st = Stitcher::new(no_trim());
        assert!(matches!(
            st.push(&page_frame(&page, w, 0, h)),
            PushResult::Appended { .. }
        ));
        assert_eq!(
            st.push(&page_frame(&page, w, 300, h)),
            PushResult::Appended { added_rows: 300 }
        );
        let r = st.push(&page_frame(&page, w, jump, h));
        assert_eq!(r, PushResult::Failed, "jump to {jump}");
        let out = st.finish();
        assert_eq!(out.height, 700);
        let exp: Vec<u8> = page[..700].iter().flatten().copied().collect();
        assert!(
            out.data == exp,
            "jump to {jump}: captured rows were overwritten"
        );
    }
    // First scroll (layout not known yet) too.
    let mut st = Stitcher::new(no_trim());
    st.push(&page_frame(&page, w, 0, h));
    assert_eq!(st.push(&page_frame(&page, w, 1000, h)), PushResult::Failed);
}

#[test]
fn relaxed_search_is_cheap_on_large_frames() {
    let (w, h) = (2560usize, 1400usize);
    let page = periodic_page(w, 4000);
    let mut st = Stitcher::new(no_trim());
    st.push(&page_frame(&page, w, 0, h));
    st.push(&page_frame(&page, w, 600, h));
    let same = page_frame(&page, w, 600, h);
    let jump = page_frame(&page, w, 2500, h);
    let mut best = |timed: &dyn Fn(&mut Stitcher)| {
        (0..5)
            .map(|_| {
                let t = std::time::Instant::now();
                timed(&mut st);
                t.elapsed()
            })
            .min()
            .unwrap()
    };
    let same_el = best(&|st| {
        st.assess(&same);
    });
    let jump_el = best(&|st| {
        assert_eq!(st.assess(&jump).new_rows, None);
        assert_eq!(st.push(&jump), PushResult::Failed);
    });
    eprintln!("2560x1400 assess unchanged {same_el:?}, assess+push no overlap {jump_el:?}");
    if !cfg!(debug_assertions) {
        assert!(same_el.as_millis() < 60, "assess took {same_el:?}");
        assert!(jump_el.as_millis() < 120, "assess+push took {jump_el:?}");
    }
}

/// Frame of `page` at offset `s` with header/footer, where band rows in `gray` show a
/// flat placeholder (lazy content not loaded yet).
fn frame_with_gray(s: &Setup, off: usize, gray: std::ops::Range<usize>) -> Rgba {
    let mut f = frame(&s.page, &s.header, &s.footer, off, s.v, 0, false);
    for y in gray {
        let r = s.header.len() + y;
        for x in 0..W {
            f.data[(r * W + x) * 4..(r * W + x) * 4 + 4].copy_from_slice(&[214, 214, 218, 255]);
        }
    }
    f
}

#[test]
fn rows_that_load_after_capture_are_replaced() {
    let s = setup(1200);
    let band = s.v - s.header.len() - s.footer.len();
    let last = s.page.len() - band;
    let mut st = Stitcher::new(no_trim());
    let mut off = 0;
    let mut k = 0;
    loop {
        // Every second frame was captured while its lowest 60 rows were still loading;
        // the next frame (150 rows further) shows them loaded.
        let f = if k % 2 == 1 && off != last {
            frame_with_gray(&s, off, band - 60..band)
        } else {
            frame(&s.page, &s.header, &s.footer, off, s.v, 0, false)
        };
        let r = st.push(&f);
        assert!(matches!(r, PushResult::Appended { .. }), "frame {k}: {r:?}");
        if off == last {
            break;
        }
        off = (off + 150).min(last);
        k += 1;
    }
    assert!(st.repairs() > 0);
    assert_matches(&st.finish(), &expected(&s));
}

#[test]
fn header_that_collapses_after_the_first_scroll() {
    // 50-row header at the top of the page, 30 rows (same bar color) once scrolled.
    let page = make_page(1000);
    let bar = |rows: usize| -> Vec<Vec<u8>> {
        (0..rows)
            .map(|y| {
                let mut r = vec![0u8; W * 4];
                for x in 0..W {
                    let ink = y % 12 == 5 && x % 9 < (y * 7 + x) % 5;
                    let c: [u8; 4] = if ink {
                        [240, 240, 240, 255]
                    } else {
                        [30, 40, 60, 255]
                    };
                    r[x * 4..x * 4 + 4].copy_from_slice(&c);
                }
                r
            })
            .collect()
    };
    let (big, small) = (bar(50), bar(30));
    let footer = make_rows(888, 20, W);
    let v = 260;
    let mk = |hdr: &[Vec<u8>], off: usize| {
        let band = v - hdr.len() - footer.len();
        let mut d = Vec::new();
        for r in hdr.iter().chain(&page[off..off + band]).chain(&footer) {
            d.extend_from_slice(r);
        }
        Rgba::from_raw(W as u32, v as u32, d)
    };
    let mut st = Stitcher::new(no_trim());
    assert!(matches!(st.push(&mk(&big, 0)), PushResult::Appended { .. }));
    // Scrolled: the page moved up 100 rows and the header lost 20 rows.
    let band_small = v - 30 - 20;
    let last = page.len() - band_small;
    let mut off = 100usize;
    loop {
        let r = st.push(&mk(&small, off.min(last)));
        assert!(matches!(r, PushResult::Appended { .. }), "off {off}: {r:?}");
        if off >= last {
            break;
        }
        off += 100;
    }
    let out = st.finish();
    let exp: Vec<&Vec<u8>> = big.iter().chain(page.iter()).chain(footer.iter()).collect();
    assert_matches(&out, &exp);
}

#[test]
fn trims_the_scrollbar_when_asked() {
    let s = setup(900);
    let (st, _) = run(&s, 200, false, StitchOptions::default());
    let out = st.finish();
    assert_eq!(out.width as usize, W - SB);
}

/// Web pages at a scroll position: text that scrolls, and things on it that do not.
mod sites {
    use super::super::*;
    use super::Lcg;
    use crate::drive::{DriveControl, DriveOutcome, DriveParams, drive};
    use std::cell::{Cell, RefCell};
    use std::ops::Range;
    use std::time::{Duration, Instant};

    const W: usize = 800;
    const H: usize = 600;
    const PAGE: [u8; 4] = [255, 255, 255, 255];
    const SIDE: [u8; 4] = [240, 241, 246, 255];
    const LINE: [u8; 4] = [200, 202, 210, 255];

    fn put(img: &mut Rgba, x: usize, y: usize, c: [u8; 4]) {
        let at = (y * img.width as usize + x) * 4;
        img.data[at..at + 4].copy_from_slice(&c);
    }

    fn fill(img: &mut Rgba, xs: Range<usize>, ys: Range<usize>, c: [u8; 4]) {
        for y in ys {
            for x in xs.clone() {
                put(img, x, y, c);
            }
        }
    }

    /// Lines of text, 18 rows each, with a blank one now and then.
    fn write(img: &mut Rgba, xs: Range<usize>, ys: Range<usize>, seed: u64) {
        let mut rng = Lcg(seed);
        let mut y = ys.start + 4;
        while y + 12 < ys.end {
            let end = xs.end - 10 - rng.next() as usize % ((xs.end - xs.start) / 3);
            let mut x = xs.start + 10;
            let blank = rng.next().is_multiple_of(6);
            while !blank && x < end {
                let word = 12 + rng.next() as usize % 40;
                for x in x..(x + word).min(end) {
                    for y in y..y + 12 {
                        if rng.next().is_multiple_of(3) {
                            let v = (rng.next() % 110) as u8;
                            put(img, x, y, [v, v, v, 255]);
                        }
                    }
                }
                x += word + 6;
            }
            y += 18;
        }
    }

    /// A page of text in columns `xs`.
    fn page(xs: Range<usize>, rows: usize) -> Rgba {
        let mut doc = Rgba::filled(W as u32, rows as u32, PAGE);
        write(&mut doc, xs, 0..rows, 5);
        doc
    }

    /// `part` over `img`, from its row `from` on, at (x, y).
    fn paste(img: &mut Rgba, part: &Rgba, from: usize, x: usize, ys: Range<usize>) {
        let (w, pw) = (img.width as usize, part.width as usize);
        for (k, y) in ys.enumerate() {
            let src = (from + k) * pw * 4..(from + k + 1) * pw * 4;
            img.data[(y * w + x) * 4..(y * w + x + pw) * 4].copy_from_slice(&part.data[src]);
        }
    }

    /// The window at `scroll`.
    fn window(doc: &Rgba, scroll: usize) -> Rgba {
        let row = W * 4;
        Rgba::from_raw(
            W as u32,
            H as u32,
            doc.data[scroll * row..(scroll + H) * row].to_vec(),
        )
    }

    /// Stitches the windows `shown(scroll)` draws, `step` rows apart, down to the end.
    fn stitch(rows: usize, step: usize, shown: impl Fn(usize) -> Rgba) -> Rgba {
        let options = StitchOptions {
            trim_scrollbar: false,
            ..StitchOptions::default()
        };
        let mut st = Stitcher::new(options);
        let mut scroll = 0;
        loop {
            let r = st.push(&shown(scroll));
            assert!(matches!(r, PushResult::Appended { .. }), "{scroll}: {r:?}");
            if scroll == rows - H {
                return st.finish();
            }
            scroll = (scroll + step).min(rows - H);
        }
    }

    #[track_caller]
    fn same(out: &Rgba, truth: &Rgba, xs: Range<usize>, ys: Range<usize>) {
        assert_eq!((out.width, out.height), (truth.width, truth.height));
        let at = |x: usize, y: usize| (y * W + x) * 4..(y * W + x + 1) * 4;
        let off: Vec<(usize, usize)> = ys
            .flat_map(|y| xs.clone().map(move |x| (x, y)))
            .filter(|&(x, y)| out.data[at(x, y)] != truth.data[at(x, y)])
            .collect();
        assert!(off.is_empty(), "{} pixels differ, {:?}", off.len(), {
            let (xs, ys) = (off.iter().map(|p| p.0), off.iter().map(|p| p.1));
            (xs.clone().min(), xs.max(), ys.clone().min(), ys.max())
        });
    }

    const STEPS: [usize; 4] = [170, 300, 410, 520];

    /// A sidebar `height` rows tall with a border on its inner edge.
    fn sidebar(width: usize, height: usize, seed: u64) -> Rgba {
        let mut side = Rgba::filled(width as u32, height as u32, SIDE);
        write(&mut side, 0..width - 1, 0..height, seed);
        fill(&mut side, width - 1..width, 0..height, LINE);
        side
    }

    #[test]
    fn a_sidebar_that_stays_put_shows_once() {
        let rows = 2600;
        let doc = page(220..W, rows);
        let side = sidebar(200, H, 9);
        let mut truth = doc.clone();
        fill(&mut truth, 0..199, 0..rows, SIDE);
        fill(&mut truth, 199..200, 0..rows, LINE);
        paste(&mut truth, &side, 0, 0, 0..H);
        for step in STEPS {
            let out = stitch(rows, step, |scroll| {
                let mut shown = window(&doc, scroll);
                paste(&mut shown, &side, 0, 0, 0..H);
                shown
            });
            same(&out, &truth, 0..W, 0..rows);
        }
    }

    /// Taller than the window: it scrolls along until its end shows, then stays. A second one
    /// on the other side lights up the chapter being read.
    #[test]
    fn a_sidebar_that_scrolls_along_for_a_while_is_whole() {
        let rows = 2600;
        let doc = page(190..620, rows);
        let tall = 130;
        let left = sidebar(170, H + tall, 9);
        let right = sidebar(160, H, 10);
        let mut truth = doc.clone();
        fill(&mut truth, 0..169, 0..rows, SIDE);
        fill(&mut truth, 169..170, 0..rows, LINE);
        paste(&mut truth, &left, 0, 0, 0..H + tall);
        for step in STEPS {
            let out = stitch(rows, step, |scroll| {
                let mut shown = window(&doc, scroll);
                paste(&mut shown, &left, scroll.min(tall), 0, 0..H);
                paste(&mut shown, &right, 0, W - 160, 0..H);
                let read = scroll * 20 / rows * 18;
                fill(
                    &mut shown,
                    W - 160..W - 156,
                    read..read + 18,
                    [30, 90, 220, 255],
                );
                shown
            });
            same(&out, &truth, 0..620, 0..rows);
            // Nothing of the right one is left below the first window but its highlight's place.
            for y in H..rows {
                let ink = (W - 150..W - 1)
                    .filter(|x| out.data[(y * W + x) * 4] < 200)
                    .count();
                assert_eq!(ink, 0, "step {step}: row {y}");
            }
        }
    }

    /// A round chat button, over the text and past the compared columns.
    #[test]
    fn a_floating_button_shows_once_at_the_end() {
        let rows = 2600;
        let doc = page(20..W, rows);
        let button = |img: &mut Rgba, top: usize| {
            for y in 0..56usize {
                for x in 0..56usize {
                    let r = (x as f32 - 27.5).hypot(y as f32 - 27.5);
                    if r < 28.0 {
                        let dot = (20..36).contains(&x) && (24..32).contains(&y);
                        let c = if dot { PAGE } else { [20, 110, 240, 255] };
                        put(img, W - 70 + x, top + y, c);
                    }
                }
            }
        };
        let mut truth = doc.clone();
        button(&mut truth, rows - 80);
        for step in STEPS {
            let out = stitch(rows, step, |scroll| {
                let mut shown = window(&doc, scroll);
                button(&mut shown, H - 80);
                shown
            });
            same(&out, &truth, 0..W, 0..rows);
        }
    }

    #[test]
    fn a_cookie_box_shows_once_at_the_end() {
        let rows = 2600;
        let doc = page(20..W, rows);
        let mut note = Rgba::filled(300, 170, [28, 30, 40, 255]);
        write(&mut note, 10..290, 10..160, 77);
        let mut truth = doc.clone();
        paste(&mut truth, &note, 0, 24, rows - 190..rows - 20);
        // At a step of more than the window less the box, what it hides never shows.
        for step in [170, 300, 390] {
            let out = stitch(rows, step, |scroll| {
                let mut shown = window(&doc, scroll);
                paste(&mut shown, &note, 0, 24, H - 190..H - 20);
                shown
            });
            same(&out, &truth, 0..W, 0..rows);
        }
    }

    /// A white bar on a white page, further down at first: it sticks once it reaches the top.
    #[test]
    fn a_bar_that_comes_to_stick_shows_once_in_its_place() {
        let rows = 2600;
        let mut bar = Rgba::filled(W as u32, 60, PAGE);
        write(&mut bar, 20..W, 16..46, 3);
        fill(&mut bar, 0..W, 59..60, LINE);
        for blank_below in [false, true] {
            let mut doc = page(20..W, rows);
            paste(&mut doc, &bar, 0, 0, 180..240);
            if blank_below {
                // What it covers first is blank, as if it were still to load.
                fill(&mut doc, 0..W, 280..560, PAGE);
            }
            // At a larger step too little shows below the bar to go by.
            for step in [170, 300, 410] {
                let out = stitch(rows, step, |scroll| {
                    let mut shown = window(&doc, scroll);
                    if scroll > 180 {
                        paste(&mut shown, &bar, 0, 0, 0..60);
                    }
                    shown
                });
                same(&out, &doc, 0..W, 0..rows);
            }
        }
    }

    /// A bar that slides in at the bottom after the first step.
    #[test]
    fn a_bar_that_appears_later_hides_nothing() {
        let rows = 2600;
        let doc = page(20..W, rows);
        let mut bar = Rgba::filled(W as u32, 70, [28, 30, 40, 255]);
        write(&mut bar, 20..W, 10..60, 3);
        let mut truth = Rgba::filled(W as u32, rows as u32 + 70, PAGE);
        paste(&mut truth, &doc, 0, 0, 0..rows);
        paste(&mut truth, &bar, 0, 0, rows..rows + 70);
        for step in [170, 300, 410] {
            let mut st = Stitcher::new(StitchOptions {
                trim_scrollbar: false,
                ..StitchOptions::default()
            });
            let mut scroll = 0;
            loop {
                // The page is as much longer as the bar covers.
                let mut shown = Rgba::filled(W as u32, H as u32, PAGE);
                let bar_rows = if scroll > 0 { 70 } else { 0 };
                paste(&mut shown, &doc, scroll, 0, 0..H - bar_rows);
                paste(&mut shown, &bar, 0, 0, H - bar_rows..H);
                let r = st.push(&shown);
                assert!(matches!(r, PushResult::Appended { .. }), "{scroll}: {r:?}");
                if scroll == rows + 70 - H {
                    break;
                }
                scroll = (scroll + step).min(rows + 70 - H);
            }
            same(&st.finish(), &truth, 0..W, 0..rows + 70);
        }
    }

    /// The row under the pointer is lit up, over the whole width.
    #[test]
    fn a_row_lit_up_under_the_pointer_does_not_end_it() {
        let rows = 2600;
        let doc = page(20..W, rows);
        for step in [170, 300, 410] {
            let out = stitch(rows, step, |scroll| {
                let mut shown = window(&doc, scroll);
                let row = (scroll + H / 2) / 40 * 40;
                for y in row.max(scroll)..(row + 40).min(scroll + H) {
                    for x in 0..W {
                        let at = ((y - scroll) * W + x) * 4;
                        shown.data[at] = shown.data[at].saturating_sub(30);
                    }
                }
                shown
            });
            assert_eq!(out.height as usize, rows);
            // Everything is in its place; what was lit up keeps its color.
            let off = (0..rows * W).filter(|i| out.data[i * 4 + 1] != doc.data[i * 4 + 1]);
            assert_eq!(off.count(), 0, "step {step}");
        }
    }

    /// Both windows end and begin with nothing: the first one that would fit is blank on blank.
    #[test]
    fn blank_edges_do_not_decide_the_step() {
        let rows = 1500;
        let mut doc = page(20..W, rows);
        fill(&mut doc, 0..W, 520..640, PAGE);
        fill(&mut doc, 0..W, 300..380, PAGE);
        // The second window starts in one gap; the first one ends in the other.
        let shown = |scroll| window(&doc, scroll);
        let mut st = Stitcher::new(StitchOptions::default());
        st.push(&shown(0));
        assert_eq!(
            st.push(&shown(300)),
            PushResult::Appended { added_rows: 300 }
        );
        same(
            &st.finish(),
            &doc.crop(stinkshot_core::PxRect::new(0, 0, W as i32, 900)),
            0..W,
            0..900,
        );
    }

    /// No overlap, but a sidebar that is the same in both and cards that look alike.
    #[test]
    fn a_window_without_overlap_is_still_refused() {
        let rows = 4000;
        let mut doc = page(220..W, rows);
        // The same button under every card.
        let mut button = Rgba::filled(160, 40, [20, 110, 240, 255]);
        write(&mut button, 10..150, 8..34, 4);
        for card in (200..rows - 60).step_by(330) {
            paste(&mut doc, &button, 0, 300, card..card + 40);
        }
        let side = sidebar(200, H, 9);
        let shown = |scroll| {
            let mut shown = window(&doc, scroll);
            paste(&mut shown, &side, 0, 0, 0..H);
            shown
        };
        for jump in [900, 990, 1320, 2000, 2310] {
            let mut st = Stitcher::new(StitchOptions::default());
            st.push(&shown(0));
            assert_eq!(st.push(&shown(jump)), PushResult::Failed, "{jump}");
            assert_eq!(
                st.push(&shown(300)),
                PushResult::Appended { added_rows: 300 }
            );
            assert_eq!(st.push(&shown(300 + jump)), PushResult::Failed, "{jump}");
        }
    }

    /// Drives a page that scrolls `notch` rows per notch and answers `lag` after a step.
    fn driven(
        rows: usize,
        notch: usize,
        lag: Duration,
        shown: impl Fn(usize) -> Rgba,
    ) -> (Rgba, DriveOutcome) {
        let mut st = Stitcher::new(StitchOptions {
            trim_scrollbar: false,
            ..StitchOptions::default()
        });
        let steps: RefCell<Vec<(Instant, i32)>> = RefCell::new(Vec::new());
        let scroll = || {
            let mut at = 0i32;
            for (when, notches) in steps.borrow().iter() {
                if when.elapsed() >= lag {
                    at = (at - notches * notch as i32).clamp(0, (rows - H) as i32);
                }
            }
            at as usize
        };
        let out = drive(
            &mut st,
            &DriveParams::new(H as f32, Duration::from_millis(30)),
            || Ok(shown(scroll())),
            |n| steps.borrow_mut().push((Instant::now(), n)),
            || DriveControl::Run,
            |_, _| {},
        );
        (st.finish(), out)
    }

    #[test]
    fn a_page_slow_to_answer_is_waited_for() {
        let rows = 1500;
        let doc = page(20..W, rows);
        let lag = Duration::from_millis(350);
        let (img, out) = driven(rows, 100, lag, |scroll| window(&doc, scroll));
        assert!(!out.failed, "{out:?}");
        same(&img, &doc, 0..W, 0..rows);
    }

    /// Windows set to many lines per notch: three notches jump over the overlap.
    #[test]
    fn a_step_that_went_too_far_is_taken_back() {
        let rows = 2600;
        let doc = page(20..W, rows);
        let (img, out) = driven(rows, 430, Duration::ZERO, |scroll| window(&doc, scroll));
        assert!(!out.failed && out.stepped_back > 0, "{out:?}");
        same(&img, &doc, 0..W, 0..rows);
    }

    /// A video that covers most of the overlap, for part of the way and at the very end.
    #[test]
    fn a_video_that_plays_does_not_end_it() {
        let rows = 1900;
        let doc = page(20..W, rows);
        let frames = Cell::new(0u64);
        let places = [500..780, 1580..1860];
        let shown = |scroll| {
            let mut shown = window(&doc, scroll);
            for place in &places {
                let ys = place.start.max(scroll)..place.end.min(scroll + H);
                let mut rng = Lcg(frames.replace(frames.get() + 1));
                for y in ys {
                    for x in 100..600 {
                        let v = rng.next() as u8;
                        put(&mut shown, x, y - scroll, [v, v / 2, 90, 255]);
                    }
                }
            }
            shown
        };
        let (img, out) = driven(rows, 100, Duration::ZERO, shown);
        assert!(!out.failed && out.error.is_none(), "{out:?}");
        assert!(out.busy_settles > 0 && out.settle_timeouts == 0, "{out:?}");
        same(&img, &doc, 0..100, 0..rows);
        same(&img, &doc, 600..W, 0..rows);
        for ys in [0..500, 780..1580, 1860..rows] {
            same(&img, &doc, 0..W, ys);
        }
    }
}
