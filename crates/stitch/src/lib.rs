//! Scrolling capture stitcher. Pure image logic; the app drives scrolling and capture.
//!
//! Driver loop (`drive`): capture region -> `push` -> if `Appended`/`Unchanged` send one
//! scroll step -> wait -> repeat until `End` (two consecutive unchanged frames), `max_height`
//! reached, or the user clicks Stop. Then `finish`.
//!
//! How a frame finds its place:
//! - A fixed header and footer (rows identical between consecutive frames at the same
//!   position) are left out of the matched band; the header is kept once at the top and the
//!   footer once at the bottom of the result.
//! - The step between consecutive frames comes from matching the band's rows (row hashes
//!   suggest steps, each is then verified with a per-pixel tolerance to survive subpixel AA
//!   and a blinking caret). The last step may be smaller than usual.
//! - Only the middle 90% of the width is compared: the scrollbar thumb changes on its own.
//! - What does not scroll with the page (a sidebar, a floating button, a video) is found and
//!   kept once as well (`parts`).
//! - Mismatched sizes return `Failed`, never panic.

use stinkshot_core::Rgba;

pub mod drive;
mod matching;
mod parts;
mod rows;
pub mod settle;

use matching::Relaxed;
use rows::{Bars, Geom, Pair};
use settle::Busy;

#[derive(Clone, Debug)]
pub struct StitchOptions {
    pub max_height: u32,
    /// Max per-channel difference counted as "same pixel".
    pub tolerance: u8,
    /// Crop a scrollbar found at the right edge from the result (its thumb would otherwise
    /// leave a stripe of every position it had).
    pub trim_scrollbar: bool,
}

impl Default for StitchOptions {
    fn default() -> Self {
        Self {
            max_height: 30000,
            tolerance: 6,
            trim_scrollbar: true,
        }
    }
}

/// How settled a candidate frame looks, from `Stitcher::assess`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Assessment {
    /// Rows the frame would add (None when no overlap was found).
    pub new_rows: Option<u32>,
    /// Rows among the new ones that look like loading placeholders (skeleton bars, flat
    /// blocks in a color the page did not show at the start).
    pub placeholder_rows: u32,
}

impl Assessment {
    /// Enough placeholder rows to wait for the page to finish loading.
    pub fn looks_unloaded(&self) -> bool {
        let new = self.new_rows.unwrap_or(0);
        new > 0 && self.placeholder_rows >= 8.max(new * 5 / 100)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PushResult {
    /// First frame or new content appended; `added_rows` new rows.
    Appended { added_rows: u32 },
    /// Frame identical to previous (scroll had no effect yet).
    Unchanged,
    /// Two consecutive unchanged frames, or max height reached: stop scrolling.
    End,
    /// No reliable overlap found; caller should stop and `finish` with what it has.
    Failed,
}

/// Where a new frame goes.
struct Place {
    bars: Bars,
    /// Rows the page moved since the previous frame.
    d: usize,
    /// Screen rows of the new frame that replace what the previous one had there (content
    /// that was still loading).
    stale: Vec<usize>,
    /// The columns the page scrolls in.
    cols: (usize, usize),
    /// Found by anything but a plain match with the layout known so far.
    repaired: bool,
}

/// A row of the result that a later frame's version was written over.
struct Overwritten {
    /// Its row on screen in that later frame.
    screen_row: usize,
    body_row: usize,
    pixels: Vec<u8>,
}

/// Stateful scrolling stitcher.
pub struct Stitcher {
    opts: StitchOptions,
    /// Frame width/height of the session (0 until the first frame).
    width: usize,
    frame_h: usize,
    /// Stitched rows excluding the footer.
    body: Vec<u8>,
    body_rows: usize,
    /// Footer rows (taken from the newest frame).
    footer: Vec<u8>,
    bars: Bars,
    layout_known: bool,
    /// The columns the page scrolls in, when a sidebar or the like takes up some.
    cols: Option<(usize, usize)>,
    /// Previous accepted frame (RGBA), and what kept changing in it.
    prev: Vec<u8>,
    prev_busy: Busy,
    /// Rows near the top of the previous frame that it put over others (see `restore`).
    overwritten: Vec<Overwritten>,
    frames: usize,
    unchanged: u32,
    last_step: Option<usize>,
    /// First frame (for the scrollbar check at `finish`).
    first: Vec<u8>,
    /// Background colors seen in the first frame (long runs), for placeholder detection.
    bg: Vec<[u8; 3]>,
    /// Layout changes and stale-tail repairs made after the first scroll (diagnostics).
    repairs: u32,
}

impl Stitcher {
    pub fn new(opts: StitchOptions) -> Self {
        Self {
            opts,
            width: 0,
            frame_h: 0,
            body: Vec::new(),
            body_rows: 0,
            footer: Vec::new(),
            bars: Bars::default(),
            layout_known: false,
            cols: None,
            prev: Vec::new(),
            prev_busy: Busy::default(),
            overwritten: Vec::new(),
            frames: 0,
            unchanged: 0,
            last_step: None,
            first: Vec::new(),
            bg: Vec::new(),
            repairs: 0,
        }
    }

    pub fn options(&self) -> &StitchOptions {
        &self.opts
    }

    pub fn push(&mut self, frame: &Rgba) -> PushResult {
        self.push_busy(frame, &Busy::default())
    }

    /// `push`, with the parts of `frame` that kept changing while the page stood still (a
    /// video): they do not have to match.
    pub fn push_busy(&mut self, frame: &Rgba, busy: &Busy) -> PushResult {
        let w = frame.width as usize;
        let h = frame.height as usize;
        if w == 0 || h == 0 || frame.data.len() != w * h * 4 {
            return PushResult::Failed;
        }
        if self.frames == 0 {
            return self.push_first(frame, busy);
        }
        if w != self.width || h != self.frame_h {
            log::debug!(
                "stitch: frame {w}x{h} differs from session {}x{}",
                self.width,
                self.frame_h
            );
            return PushResult::Failed;
        }
        if self.height() >= self.opts.max_height {
            return PushResult::End;
        }
        let new = frame.data.as_slice();
        let g = Geom::new(w, h, self.opts.tolerance);
        if self.stands_still(&g, new) {
            return self.count_unchanged();
        }
        let Some(place) = self.locate(&g, new, busy) else {
            if self.stands_still_but_busy(&g, new, busy) {
                return self.count_unchanged();
            }
            log::debug!("stitch: no overlap found");
            return PushResult::Failed;
        };
        let added_rows = self.append(&g, new, place) as u32;
        self.prev.clear();
        self.prev.extend_from_slice(new);
        self.prev_busy.clone_from(busy);
        self.frames += 1;
        self.unchanged = 0;
        PushResult::Appended { added_rows }
    }

    fn push_first(&mut self, frame: &Rgba, busy: &Busy) -> PushResult {
        let w = frame.width as usize;
        let h = frame.height as usize;
        let keep = h.min(self.opts.max_height.max(1) as usize);
        self.width = w;
        self.frame_h = h;
        self.body = frame.data[..keep * w * 4].to_vec();
        self.body_rows = keep;
        self.footer.clear();
        self.bars = Bars::default();
        self.layout_known = false;
        self.cols = None;
        // `clone_from` reuses the buffers of the capture before this one.
        self.prev.clone_from(&frame.data);
        self.prev_busy.clone_from(busy);
        self.first.clone_from(&frame.data);
        self.overwritten.clear();
        // Colors accepted before the first frame (a first step that timed out) stay.
        let accepted = std::mem::take(&mut self.bg);
        let g = Geom::new(w, h, self.opts.tolerance);
        self.bg = settle::background_colors((0..h).map(|y| g.row(&frame.data, y)));
        self.bg.extend(accepted);
        self.frames = 1;
        self.unchanged = 0;
        self.last_step = None;
        self.repairs = 0;
        PushResult::Appended {
            added_rows: keep as u32,
        }
    }

    fn count_unchanged(&mut self) -> PushResult {
        self.unchanged += 1;
        if self.unchanged >= 2 {
            PushResult::End
        } else {
            PushResult::Unchanged
        }
    }

    /// The columns the page is known to scroll in.
    fn scrolling(&self, g: &Geom) -> Geom {
        self.cols.map_or(*g, |(x0, x1)| g.columns(x0, x1))
    }

    /// The band between the bars shows the same as in the previous frame, give or take 2% of
    /// its rows.
    fn stands_still(&self, g: &Geom, new: &[u8]) -> bool {
        let (y0, y1) = (self.bars.header, g.h - self.bars.footer);
        let allowed = ((y1 - y0) / 50).max(1);
        self.scrolling(g)
            .same_region(&self.prev, new, y0, y1, allowed)
    }

    /// `stands_still` for a page on which something plays: that part is left out.
    fn stands_still_but_busy(&self, g: &Geom, new: &[u8], busy: &Busy) -> bool {
        if busy.is_empty() && self.prev_busy.is_empty() {
            return false;
        }
        let g = self.scrolling(g);
        let (y0, y1) = (self.bars.header, g.h - self.bars.footer);
        let allowed = ((y1 - y0) / 50).max(1);
        let differs = |y: usize| {
            let (a, b) = (g.row(new, y), g.row(&self.prev, y));
            let bad = a
                .as_chunks::<4>()
                .0
                .iter()
                .zip(b.as_chunks::<4>().0)
                .enumerate()
                .filter(|(i, (a, b))| {
                    let x = g.x0 + i;
                    !g.close(a, b)
                        && !busy.touches(x, x + 1, y)
                        && !self.prev_busy.touches(x, x + 1, y)
                });
            bad.count() > g.pixel_budget()
        };
        (y0..y1).filter(|&y| differs(y)).nth(allowed).is_none()
    }

    /// Adds what `new` shows below the previous frame's band to the body, and corrects what
    /// the previous frames got wrong above it. Returns the rows added.
    fn append(&mut self, g: &Geom, new: &[u8], place: Place) -> usize {
        let (w, h) = (g.w, g.h);
        let row = |y: usize| y * w * 4..(y + 1) * w * 4;
        let Place {
            bars,
            d,
            stale,
            cols,
            repaired,
        } = place;
        if self.layout_known && bars != self.bars {
            log::debug!("stitch: bars {:?} -> {bars:?}", self.bars);
        }
        // Rows of a footer that the body took for content (all of it after the first frame,
        // which was stored whole): this frame shows what they covered.
        let cut = bars.footer.saturating_sub(self.bars.footer);
        self.body_rows = self.body_rows.saturating_sub(cut);
        self.body.truncate(self.body_rows * w * 4);
        // Screen row at which the previous frame's part of the body ends.
        let end = h - bars.footer.max(self.bars.footer);
        // Screen row r of this frame showed row r + d of the previous one.
        let body_rows = self.body_rows;
        let body_row = |r: usize| {
            let b = (body_rows + r + d).checked_sub(end)?;
            (b < body_rows).then_some(b)
        };

        // Rows the previous frame put over blank ones, thinking they had loaded: when they
        // are part of a header now, that was a bar that came to stay.
        for old in std::mem::take(&mut self.overwritten) {
            if old.screen_row < bars.header && old.body_row < body_rows {
                self.body[row(old.body_row)].copy_from_slice(&old.pixels);
            }
        }
        // Rows that changed in place since the previous frame (content that has loaded).
        for r in stale {
            let Some(b) = body_row(r) else { continue };
            if r < h / 3 {
                self.overwritten.push(Overwritten {
                    screen_row: r,
                    body_row: b,
                    pixels: self.body[row(b)].to_vec(),
                });
            }
            self.body[row(b)].copy_from_slice(&new[row(r)]);
        }

        // New content starts right under the previous frame's band and ends at this frame's
        // footer.
        let start = (end - d).max(bars.header);
        let room = (self.opts.max_height as usize)
            .saturating_sub(bars.footer)
            .saturating_sub(self.body_rows);
        let take = (h - bars.footer).saturating_sub(start).min(room);
        let at = self.body.len();
        self.body
            .extend_from_slice(&new[start * w * 4..(start + take) * w * 4]);
        self.body_rows += take;
        let sidebars =
            parts::clear_sidebars(&mut self.body[at..], g, &self.prev, new, bars, d, cols);
        let (mut x0, mut x1) = (0, w);
        for (from, to) in sidebars {
            if from < cols.0 {
                x0 = to;
            } else {
                x1 = from;
            }
        }
        let body = &mut self.body;
        parts::uncover(
            &g.columns(x0, x1),
            &self.prev,
            new,
            bars,
            d,
            &self.bg,
            |x0, x1, r| {
                if let Some(b) = body_row(r) {
                    let from = (r * w + x0) * 4..(r * w + x1) * 4;
                    body[(b * w + x0) * 4..(b * w + x1) * 4].copy_from_slice(&new[from]);
                }
            },
        );

        // The footer always comes from the newest frame.
        self.footer.clear();
        self.footer
            .extend_from_slice(&new[(h - bars.footer) * w * 4..]);
        self.bars = bars;
        self.layout_known = true;
        self.cols = (cols != (g.x0, g.x1)).then_some(cols);
        self.last_step = Some(d);
        self.repairs += u32::from(repaired);
        take
    }

    /// Where `new` goes, or None when nothing verifies.
    fn locate(&self, g: &Geom, new: &[u8], busy: &Busy) -> Option<Place> {
        let known = Pair::new(self.scrolling(g), &self.prev, new);
        if let Some(place) = self.match_rows(&known) {
            return Some(place);
        }
        // Something in these rows does not scroll with the page.
        let busy = (&self.prev_busy, busy);
        let moved = parts::find_step(g, &self.prev, new, self.bars, busy, self.last_step)?;
        let (d, cols) = (moved.d, moved.cols);
        log::debug!("stitch: step {d} in columns {cols:?}");
        let part = Pair::new(g.columns(cols.0, cols.1), &self.prev, new);
        if cols != (known.g.x0, known.g.x1)
            && let Some(place) = self.match_rows(&part)
        {
            return Some(place);
        }
        let bars = if self.layout_known {
            self.bars
        } else {
            part.fixed_bars()
        };
        (bars.header + bars.footer + d < g.h).then(|| Place {
            bars: part.whole_bars(bars, d),
            d,
            stale: Vec::new(),
            cols,
            repaired: true,
        })
    }

    /// Matches whole rows over the columns of the pair.
    fn match_rows(&self, p: &Pair) -> Option<Place> {
        let place = |bars: Bars, d: usize, stale: Vec<usize>, repaired: bool| Place {
            bars: p.whole_bars(bars, d),
            d,
            stale,
            cols: (p.g.x0, p.g.x1),
            repaired,
        };
        let seen = p.fixed_bars();
        let shown = p.without_blank(seen, &self.bg);
        // The bars may have changed: a header that collapses on scroll, a cookie bar.
        let grown = Bars {
            header: seen.header.max(self.bars.header),
            footer: seen.footer.max(self.bars.footer),
        };
        let same_header = Bars {
            header: self.bars.header,
            ..grown
        };
        let mut layouts = if self.layout_known {
            vec![self.bars, shown, seen, grown, same_header]
        } else {
            vec![shown, seen, Bars::default()]
        };
        let first = layouts[0];
        // The best guesses are worth a closer look when none fits.
        for scan in [false, true] {
            let mut tried = Vec::new();
            for &bars in &layouts {
                if tried.contains(&bars) {
                    continue;
                }
                tried.push(bars);
                if let Some(d) = matching::find_offset(p, bars, self.last_step, scan) {
                    let repaired = self.layout_known && bars != first;
                    return Some(place(bars, d, Vec::new(), repaired));
                }
            }
            tried.truncate(2);
            layouts = tried;
        }
        // Or the previous frame's rows were still loading.
        let Relaxed { grown, d, stale } =
            matching::find_offset_relaxed(p, first, self.last_step, &self.bg)?;
        log::debug!(
            "stitch: relaxed match, header +{grown}, {} stale rows, step {d}",
            stale.len()
        );
        let header = first.header + grown;
        Some(place(Bars { header, ..first }, d, stale, true))
    }

    /// Whether `frame` looks fully loaded, without changing any state: the rows it would
    /// add and how many of them look like loading placeholders.
    pub fn assess(&self, frame: &Rgba) -> Assessment {
        let w = frame.width as usize;
        let h = frame.height as usize;
        if w == 0 || h == 0 || frame.data.len() != w * h * 4 {
            return Assessment::default();
        }
        let new = frame.data.as_slice();
        let g = Geom::new(w, h, self.opts.tolerance);
        if self.frames == 0 {
            // First frame: every row is new; the page colors come from the frame itself
            // (plus any accepted after a timeout).
            let mut bg = settle::background_colors((0..h).map(|y| g.row(new, y)));
            bg.extend_from_slice(&self.bg);
            let suspect = (0..h)
                .filter(|&y| settle::placeholder_row(g.row(new, y), &bg))
                .count();
            return Assessment {
                new_rows: Some(h as u32),
                placeholder_rows: suspect as u32,
            };
        }
        // An unchanged frame (the end of the page, the end grace) has no overlap to look for.
        if w != self.width || h != self.frame_h || self.stands_still(&g, new) {
            return Assessment::default();
        }
        let Some(place) = self.locate(&g, new, &Busy::default()) else {
            return Assessment::default();
        };
        let g = g.columns(place.cols.0, place.cols.1);
        let end = h - place.bars.footer;
        let suspect = (end - place.d..end)
            .filter(|&y| settle::placeholder_row(g.row(new, y), &self.bg))
            .count();
        Assessment {
            new_rows: Some(place.d as u32),
            placeholder_rows: suspect as u32,
        }
    }

    /// Treat the block colors of `frame`'s band as page colors from now on: a step waited
    /// the full settle time and they did not change, so they are content (a gray sidebar,
    /// a colored banner), not placeholders. Keeps later steps from waiting for them again.
    pub fn accept_colors(&mut self, frame: &Rgba) {
        let w = frame.width as usize;
        let h = frame.height as usize;
        let first = self.frames == 0;
        if w == 0
            || frame.data.len() != w * h * 4
            || (!first && (w != self.width || h != self.frame_h))
        {
            return;
        }
        let g = Geom::new(w, h, self.opts.tolerance);
        let (y0, y1) = if first {
            (0, h)
        } else {
            (self.bars.header, h - self.bars.footer)
        };
        let new = settle::placeholder_colors((y0..y1).map(|y| g.row(&frame.data, y)), &self.bg);
        if !new.is_empty() {
            log::debug!(
                "stitch: accepting {} page colors after a timeout",
                new.len()
            );
            self.bg.extend(new);
        }
    }

    /// Layout changes and stale-row repairs made so far (diagnostics).
    pub fn repairs(&self) -> u32 {
        self.repairs
    }

    /// Current stitched height in px (for the progress HUD).
    pub fn height(&self) -> u32 {
        (self.body_rows + self.bars.footer) as u32
    }

    /// Number of frames that contributed (the first frame plus every `Appended`).
    pub fn frames(&self) -> usize {
        self.frames
    }

    pub fn finish(self) -> Rgba {
        if self.frames == 0 {
            return Rgba::new(0, 0);
        }
        let trim = if self.opts.trim_scrollbar && self.frames > 1 {
            let skip = (self.bars.header, self.bars.footer);
            settle::scrollbar_width(&self.first, &self.prev, self.width, self.frame_h, skip)
        } else {
            0
        };
        let (width, height) = (self.width - trim, self.body_rows + self.bars.footer);
        let mut data = self.body;
        data.extend_from_slice(&self.footer);
        if trim > 0 {
            log::debug!("stitch: cropping a {trim} px scrollbar");
            // In place: a tall capture is large enough once.
            for y in 1..height {
                let row = y * self.width * 4;
                data.copy_within(row..row + width * 4, y * width * 4);
            }
            data.truncate(width * height * 4);
        }
        Rgba {
            width: width as u32,
            height: height as u32,
            data,
        }
    }
}

#[cfg(test)]
mod tests;
