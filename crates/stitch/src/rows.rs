//! The rows of two frames: which of their pixels are compared, and what they have in common.

use std::cell::Cell;

use crate::settle;

/// Percent of the width ignored on each side when matching (scrollbars etc).
const SIDE_MARGIN_PCT: usize = 5;
/// A row matches when at most 1/N of its compared pixels differ.
const ROW_PIXEL_BUDGET_DIV: usize = 100;
/// A row with fewer color runs than this is blank or nearly flat: content not loaded yet.
const UNLOADED_MAX_RUNS: usize = 4;

/// Rows at the top and the bottom that stay where they are while the page scrolls.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Bars {
    pub header: usize,
    pub footer: usize,
}

/// Size of the frames of a capture, and the columns of them that are compared.
#[derive(Clone, Copy)]
pub(crate) struct Geom {
    pub w: usize,
    pub h: usize,
    pub x0: usize,
    pub x1: usize,
    pub tol: u8,
}

impl Geom {
    pub fn new(w: usize, h: usize, tol: u8) -> Self {
        let margin = w * SIDE_MARGIN_PCT / 100;
        let (x0, x1) = if w > 2 * margin + 1 {
            (margin, w - margin)
        } else {
            (0, w)
        };
        Self { w, h, x0, x1, tol }
    }

    /// The same frames, compared in other columns.
    pub fn columns(&self, x0: usize, x1: usize) -> Self {
        Self { x0, x1, ..*self }
    }

    /// The compared bytes of row `y`.
    #[inline]
    pub fn row<'a>(&self, data: &'a [u8], y: usize) -> &'a [u8] {
        let base = y * self.w;
        &data[(base + self.x0) * 4..(base + self.x1) * 4]
    }

    pub fn pixel_budget(&self) -> usize {
        (self.x1 - self.x0) / ROW_PIXEL_BUDGET_DIV
    }

    /// Two pixels that differ by no more than the tolerance (alpha ignored).
    #[inline]
    pub fn close(&self, a: &[u8; 4], b: &[u8; 4]) -> bool {
        let tol = i16::from(self.tol);
        (0..3).all(|i| (i16::from(a[i]) - i16::from(b[i])).abs() <= tol)
    }

    /// Rows are "close" when at most `budget` pixels differ by more than the tolerance.
    #[inline]
    pub fn rows_close(&self, a: &[u8], b: &[u8], budget: usize) -> bool {
        if a == b {
            return true;
        }
        let mut bad = 0usize;
        for (pa, pb) in a.as_chunks::<4>().0.iter().zip(b.as_chunks::<4>().0) {
            if !self.close(pa, pb) {
                bad += 1;
                if bad > budget {
                    return false;
                }
            }
        }
        true
    }

    /// Two rows with the same things in the same places, but another color behind them (`back_a`
    /// and `back_b`): a line that lit up under the pointer.
    pub fn tinted(&self, a: &[u8], back_a: [u8; 3], b: &[u8], back_b: [u8; 3]) -> bool {
        if back_a == back_b {
            return false;
        }
        let (a, b) = (a.as_chunks::<4>().0, b.as_chunks::<4>().0);
        // A look at some of the pixels settles most.
        [16, 1].into_iter().all(|step| {
            let (mut either, mut both) = (0usize, 0usize);
            for (pa, pb) in a.iter().zip(b).step_by(step) {
                let (a, b) = (!settle::is(pa, back_a), !settle::is(pb, back_b));
                either += usize::from(a || b);
                both += usize::from(a && b);
            }
            let least = if step == 1 { 8 } else { 5 };
            both * 10 >= either * least
        })
    }

    /// Exact hash of a row's RGB values over the compared width (alpha ignored).
    pub fn hash_row(&self, data: &[u8], y: usize) -> u64 {
        const RGB: u64 = 0x00ff_ffff_00ff_ffff;
        let mix = |h: u64, v: u64| (h.rotate_left(5) ^ v).wrapping_mul(0x517c_c1b7_2722_0a95);
        // Two pixels at a time.
        let (pairs, rest) = self.row(data, y).as_chunks::<8>();
        let h = pairs.iter().fold(0xcbf2_9ce4_8422_2325, |h, px| {
            mix(h, u64::from_le_bytes(*px) & RGB)
        });
        match rest {
            [r, g, b, _] => mix(h, u64::from(u32::from_le_bytes([*r, *g, *b, 0]))),
            _ => h,
        }
    }

    /// True when at most `allowed` rows in `[y0, y1)` differ between the two frames.
    pub fn same_region(&self, a: &[u8], b: &[u8], y0: usize, y1: usize, allowed: usize) -> bool {
        let budget = self.pixel_budget();
        (y0..y1)
            .filter(|&y| !self.rows_close(self.row(a, y), self.row(b, y), budget))
            .nth(allowed)
            .is_none()
    }
}

/// A row with something on it: text, a picture, more than a line or two.
pub(crate) fn has_detail(row: &[u8]) -> bool {
    settle::row_runs(row, 10, UNLOADED_MAX_RUNS) >= UNLOADED_MAX_RUNS
}

/// Something about each row, worked out when it is first asked for.
struct Lazy<T>(Vec<Cell<Option<T>>>);

impl<T: Copy> Lazy<T> {
    fn new(rows: usize) -> Self {
        Self(vec![Cell::new(None); rows])
    }

    fn get(&self, y: usize, work_out: impl FnOnce() -> T) -> T {
        self.0[y].get().unwrap_or_else(|| {
            let is = work_out();
            self.0[y].set(Some(is));
            is
        })
    }
}

/// What is known about the rows of one frame.
struct Facts {
    hash: Lazy<u64>,
    detail: Lazy<bool>,
    back: Lazy<[u8; 3]>,
}

impl Facts {
    fn new(rows: usize) -> Self {
        Self {
            hash: Lazy::new(rows),
            detail: Lazy::new(rows),
            back: Lazy::new(rows),
        }
    }
}

/// The previous frame and the new one, compared in the columns of `g`. `was` is a row of the
/// previous frame, `y` one of the new.
pub(crate) struct Pair<'a> {
    pub g: Geom,
    pub prev: &'a [u8],
    pub new: &'a [u8],
    budget: usize,
    olds: Facts,
    news: Facts,
}

impl<'a> Pair<'a> {
    pub fn new(g: Geom, prev: &'a [u8], new: &'a [u8]) -> Self {
        Self {
            g,
            prev,
            new,
            budget: g.pixel_budget(),
            olds: Facts::new(g.h),
            news: Facts::new(g.h),
        }
    }

    pub fn now(&self, y: usize) -> &'a [u8] {
        self.g.row(self.new, y)
    }

    pub fn before(&self, was: usize) -> &'a [u8] {
        self.g.row(self.prev, was)
    }

    pub fn close(&self, y: usize, was: usize) -> bool {
        self.g
            .rows_close(self.now(y), self.before(was), self.budget)
    }

    /// Row `y` is row `was` with another color behind it (see `Geom::tinted`).
    pub fn tinted(&self, y: usize, was: usize) -> bool {
        let back = self.back(y);
        let back_was = self
            .olds
            .back
            .get(was, || settle::dominant_color(self.before(was)));
        self.g.tinted(self.now(y), back, self.before(was), back_was)
    }

    /// The most common color of row `y`.
    pub fn back(&self, y: usize) -> [u8; 3] {
        self.news
            .back
            .get(y, || settle::dominant_color(self.now(y)))
    }

    /// Row `y` has something on it.
    pub fn detailed(&self, y: usize) -> bool {
        self.news.detail.get(y, || has_detail(self.now(y)))
    }

    /// Row `was` has something on it.
    pub fn was_detailed(&self, was: usize) -> bool {
        self.olds.detail.get(was, || has_detail(self.before(was)))
    }

    pub fn hash(&self, y: usize) -> u64 {
        self.news.hash.get(y, || self.g.hash_row(self.new, y))
    }

    pub fn hash_was(&self, was: usize) -> u64 {
        self.olds.hash.get(was, || self.g.hash_row(self.prev, was))
    }

    /// Leading and trailing rows that look the same in both frames, each up to a third of the
    /// height.
    pub fn fixed_bars(&self) -> Bars {
        let h = self.g.h;
        let same = |y: &usize| self.close(*y, *y);
        Bars {
            header: (0..h / 3).take_while(same).count(),
            footer: (h - h / 3..h).rev().take_while(same).count(),
        }
    }

    /// `bars` with the rows next to them that also stood still, though the page moved `d` rows.
    pub fn whole_bars(&self, bars: Bars, d: usize) -> Bars {
        let h = self.g.h;
        let end = h - bars.footer;
        let mut whole = bars;
        for y in bars.header..end.saturating_sub(d).min(h / 3) {
            if !self.close(y, y) {
                break;
            }
            if !self.close(y, y + d) {
                whole.header = y + 1;
            }
        }
        for y in ((whole.header + d).max(h * 2 / 3)..end).rev() {
            if !self.close(y, y) {
                break;
            }
            if !self.close(y - d, y) {
                whole.footer = h - y;
            }
        }
        whole
    }

    /// `bars` without those that are blank, in one of the page's own colors: more likely the
    /// space between two paragraphs than a bar.
    pub fn without_blank(&self, bars: Bars, page: &[[u8; 3]]) -> Bars {
        let shows =
            |mut rows: std::ops::Range<usize>| rows.any(|y| !settle::flat_in(self.now(y), page));
        let h = self.g.h;
        let mut kept = Bars::default();
        if shows(0..bars.header) {
            kept.header = bars.header;
        }
        if shows(h - bars.footer..h) {
            kept.footer = bars.footer;
        }
        kept
    }
}
