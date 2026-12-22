//! Frames whose rows match only in part, because something on the page does not scroll with
//! it: a sidebar that stays put, a floating button, a video, a row lit up under the pointer.
//! The compared width is looked at in tiles, each of which says for itself how far it moved.

use crate::rows::{Bars, Geom};
use crate::settle::{self, Busy};

/// Tiles across the compared width, and the least width of one in pixels.
const TILES: usize = 16;
const TILE_MIN_W: usize = 24;
/// A row of a tile has something on it from this many color runs.
const DETAIL_RUNS: usize = 3;
/// Fewer rows than this say nothing about a tile.
const MIN_ROWS: u32 = 8;
/// Fewest votes for a step, over all tiles.
const MIN_VOTES: u32 = 24;
/// Cells in which floating things are looked for, in pixels.
const CELL_W: usize = 16;
const CELL_H: usize = 8;

fn tiles(g: &Geom) -> Vec<Geom> {
    let w = g.x1 - g.x0;
    let n = (w / TILE_MIN_W).clamp(1, TILES);
    let at = |i: usize| g.x0 + w * i / n;
    (0..n).map(|i| g.columns(at(i), at(i + 1))).collect()
}

/// How far the columns of `g` moved between two frames: (rows, votes), most votes first. Rows
/// with something on them that occur exactly once in both frames vote.
fn votes(g: &Geom, prev: &[u8], new: &[u8], y0: usize, y1: usize) -> Vec<(isize, u32)> {
    let once = |data: &[u8]| {
        let mut rows: Vec<(u64, usize)> = (y0..y1)
            .filter(|&y| settle::row_runs(g.row(data, y), 10, DETAIL_RUNS) >= DETAIL_RUNS)
            .map(|y| (g.hash_row(data, y), y))
            .collect();
        rows.sort_unstable();
        rows.chunk_by(|a, b| a.0 == b.0)
            .filter(|same| same.len() == 1)
            .map(|same| same[0])
            .collect::<Vec<_>>()
    };
    let (old, new) = (once(prev), once(new));
    let mut moved: Vec<isize> = new
        .iter()
        .filter_map(|(hash, y)| {
            let at = old.binary_search_by_key(hash, |(h, _)| *h).ok()?;
            Some(old[at].1 as isize - *y as isize)
        })
        .collect();
    moved.sort_unstable();
    let mut tally: Vec<(isize, u32)> = moved
        .chunk_by(|a, b| a == b)
        .map(|same| (same[0], same.len() as u32))
        .collect();
    tally.sort_by_key(|&(_, n)| std::cmp::Reverse(n));
    tally
}

/// Two rows that differ, but only by the color behind what they show.
fn lit_up(g: &Geom, a: &[u8], b: &[u8]) -> bool {
    g.tinted(a, settle::dominant_color(a), b, settle::dominant_color(b))
}

/// The page's step between two frames, and the columns that made it.
pub(crate) struct Moved {
    pub d: usize,
    pub cols: (usize, usize),
}

/// Finds the step most tiles agree on, though others do something else. `busy` is what kept
/// changing by itself in (the previous frame, the new one); it is left out.
pub(crate) fn find_step(
    g: &Geom,
    prev: &[u8],
    new: &[u8],
    bars: Bars,
    busy: (&Busy, &Busy),
    last_step: Option<usize>,
) -> Option<Moved> {
    let (y0, y1) = (bars.header, g.h.checked_sub(bars.footer)?);
    let band = y1.checked_sub(y0)?;
    let max_d = band.checked_sub((band / 10).max(4))?;
    let tiles = tiles(g);
    let votes: Vec<Vec<(isize, u32)>> = tiles.iter().map(|t| votes(t, prev, new, y0, y1)).collect();

    // (step, tiles it is the first choice of, votes)
    let mut steps: Vec<(usize, usize, u32)> = Vec::new();
    for votes in &votes {
        for (i, &(moved, n)) in votes.iter().enumerate() {
            let Some(d) = usize::try_from(moved)
                .ok()
                .filter(|d| (1..=max_d).contains(d))
            else {
                continue;
            };
            let first = usize::from(i == 0 && n >= MIN_ROWS);
            match steps.iter_mut().find(|s| s.0 == d) {
                Some(s) => {
                    s.1 += first;
                    s.2 += n;
                }
                None => steps.push((d, first, n)),
            }
        }
    }
    // The page is wider than what scrolls beside it.
    let off_last = |d: usize| last_step.map_or(0, |l| d.abs_diff(l));
    let &(d, first, n) = steps
        .iter()
        .max_by_key(|s| (s.1, s.2, std::cmp::Reverse(off_last(s.0))))?;
    let several = tiles.len().min(2);
    if n < MIN_VOTES || first < several {
        return None;
    }

    // How each tile fares with that step: rows that match (and would not have by standing
    // still, as an empty one does), and rows that do not.
    let fares: Vec<(u32, u32)> = tiles
        .iter()
        .map(|t| {
            let (mut hit, mut miss) = (0, 0);
            for y in y0..y1 - d {
                if busy.1.touches(t.x0, t.x1, y) || busy.0.touches(t.x0, t.x1, y + d) {
                    continue;
                }
                let (now, budget) = (t.row(new, y), t.pixel_budget());
                let before = t.row(prev, y + d);
                if !t.rows_close(now, before, budget) {
                    miss += u32::from(!lit_up(t, now, before));
                } else if !t.rows_close(now, t.row(prev, y), budget) {
                    hit += 1;
                }
            }
            (hit, miss)
        })
        .collect();
    let follows = |&(hit, miss): &(u32, u32)| hit + miss < MIN_ROWS || miss * 2 <= hit;

    // The run of tiles that follow the page with the most to show for it.
    let mut best = (0u32, 0..0);
    let mut start = 0;
    for run in fares.chunk_by(|a, b| follows(a) == follows(b)) {
        let end = start + run.len();
        let hits = run.iter().map(|f| f.0).sum::<u32>();
        if follows(&run[0]) && hits > best.0 {
            best = (hits, start..end);
        }
        start = end;
    }
    let run = best.1;
    let moving = fares[run.clone()]
        .iter()
        .filter(|f| f.0 >= MIN_ROWS)
        .count();
    // Tiles that neither follow it nor have a step of their own (a sidebar's is 0).
    let lost = fares
        .iter()
        .zip(&votes)
        .filter(|&(f, v)| {
            !follows(f)
                && v.first()
                    .is_none_or(|&(own, n)| n < MIN_ROWS || own == d as isize)
        })
        .count();
    if moving < several || lost > moving {
        return None;
    }
    Some(Moved {
        d,
        cols: (tiles[run.start].x0, tiles[run.end - 1].x1),
    })
}

/// What the columns beside the page did between two frames, against its step `d`: they moved
/// `own` rows (none, for one that stays put).
struct Aside {
    own: usize,
    /// Rows of each column that went `own` rows and not `d`, and the other way round.
    stays: Vec<u32>,
    moves: Vec<u32>,
    /// Rows of each column that did not go `own` rows.
    misses: Vec<u32>,
}

impl Aside {
    /// This many changed pixels in a row are a highlight moving through a table of contents,
    /// not text: they say nothing about a step.
    const HIGHLIGHT: usize = 24;

    /// `skip` are the rows of the band that say nothing (see `clear_sidebars`).
    fn new(
        g: &Geom,
        prev: &[u8],
        new: &[u8],
        (y0, y1): (usize, usize),
        d: usize,
        own: usize,
        skip: &[bool],
    ) -> Self {
        let n = g.x1 - g.x0;
        let mut aside = Self {
            own,
            stays: vec![0; n],
            moves: vec![0; n],
            misses: vec![0; n],
        };
        let mut off = Vec::with_capacity(n);
        for y in y0..y1 - own {
            let now = g.row(new, y).as_chunks::<4>().0;
            let own = g.row(prev, y + own).as_chunks::<4>().0;
            off.clear();
            off.extend(now.iter().zip(own).map(|(a, b)| !g.close(a, b)));
            let page = (y + d < y1 && !skip[y - y0]).then(|| g.row(prev, y + d).as_chunks::<4>().0);
            let mut x = 0;
            for run in off.chunk_by(|a, b| a == b) {
                let highlight = run[0] && run.len() >= Self::HIGHLIGHT;
                for x in x..x + run.len() {
                    aside.misses[x] += u32::from(run[0]);
                    let Some(page) = page.filter(|_| !highlight) else {
                        continue;
                    };
                    match (run[0], g.close(&now[x], &page[x])) {
                        (false, false) => aside.stays[x] += 1,
                        (true, true) => aside.moves[x] += 1,
                        _ => {}
                    }
                }
                x += run.len();
            }
        }
        aside
    }

    fn is_aside(&self, x: usize) -> bool {
        self.stays[x] > self.moves[x]
    }

    fn columns(&self) -> usize {
        (0..self.stays.len()).filter(|&x| self.is_aside(x)).count()
    }

    /// The columns of the sidebar, with the empty ones around it. None when there is none, or
    /// the page scrolls through it.
    fn span(&self) -> Option<std::ops::Range<usize>> {
        let n = self.stays.len();
        let mut first = (0..n).find(|&x| self.is_aside(x))?;
        let mut end = (0..n).rfind(|&x| self.is_aside(x))? + 1;
        let sum = |of: &[u32]| of[first..end].iter().sum::<u32>();
        if sum(&self.moves) * 4 > sum(&self.stays) {
            return None;
        }
        let empty = |x: usize| self.stays[x] + self.moves[x] + self.misses[x] == 0;
        while first > 0 && empty(first - 1) {
            first -= 1;
        }
        while end < n && empty(end) {
            end += 1;
        }
        Some(first..end)
    }
}

/// For every column of `g`, the color on more than half of the rows `y0..y1`.
fn column_colors(g: &Geom, data: &[u8], y0: usize, y1: usize) -> Vec<Option<[u8; 4]>> {
    // Majority vote: only the winner can be on more than half, so count it once more.
    let mut lead = vec![([0u8; 4], 0u32); g.x1 - g.x0];
    for y in y0..y1 {
        for ((color, n), px) in lead.iter_mut().zip(g.row(data, y).as_chunks::<4>().0) {
            if *n == 0 {
                (*color, *n) = (*px, 1);
            } else if color == px {
                *n += 1;
            } else {
                *n -= 1;
            }
        }
    }
    lead.iter_mut().for_each(|l| l.1 = 0);
    for y in y0..y1 {
        for ((color, n), px) in lead.iter_mut().zip(g.row(data, y).as_chunks::<4>().0) {
            *n += u32::from(color == px);
        }
    }
    lead.into_iter()
        .map(|(color, n)| (n as usize * 2 > y1 - y0).then_some(color))
        .collect()
}

/// The rows a step adds (`added`, copied from the end of the new frame's band) repeat a sidebar
/// that stayed put or moved less than the page. Leaves what came into view of it and continues
/// its background below. `cols` are the columns that scroll. Returns the columns of the
/// sidebars.
pub(crate) fn clear_sidebars(
    added: &mut [u8],
    g: &Geom,
    prev: &[u8],
    new: &[u8],
    bars: Bars,
    d: usize,
    cols: (usize, usize),
) -> Vec<(usize, usize)> {
    let (y0, y1) = (bars.header, g.h - bars.footer);
    // Rows lit up under the pointer look the same beside the page after every step.
    let lit = std::cell::LazyCell::new(|| {
        let page = g.columns(cols.0, cols.1);
        (y0..y1.saturating_sub(d))
            .map(|y| lit_up(&page, page.row(new, y), page.row(prev, y + d)))
            .collect::<Vec<bool>>()
    });
    let mut sidebars = Vec::new();
    for (x0, x1) in [(0, cols.0), (cols.1, g.w)] {
        if x0 >= x1 {
            continue;
        }
        let side = g.columns(x0, x1);
        let follows = |y: usize| {
            let (now, before) = (side.row(new, y), side.row(prev, y + d));
            side.rows_close(now, before, side.pixel_budget())
        };
        if (y0..y1.saturating_sub(d)).filter(|&y| !follows(y)).count() < MIN_ROWS as usize {
            continue;
        }
        // It stayed, or made a smaller step of its own.
        let mut steps = vec![0];
        for t in tiles(&side) {
            if let Some(&(own, n)) = votes(&t, prev, new, y0, y1).first()
                && n >= MIN_ROWS
                && (1..d as isize).contains(&own)
                && !steps.contains(&(own as usize))
            {
                steps.push(own as usize);
            }
        }
        let aside = steps
            .into_iter()
            .map(|own| Aside::new(&side, prev, new, (y0, y1), d, own, &lit))
            .max_by_key(Aside::columns);
        let Some((aside, span)) = aside.and_then(|a| a.span().map(|span| (a, span))) else {
            continue;
        };
        let side = g.columns(x0 + span.start, x0 + span.end);
        let colors = column_colors(&side, new, y0, y1);
        let Some(background) = most_common(colors.iter().flatten().copied()) else {
            continue;
        };
        if !starts_high(&side, prev, new, (y0, y1), aside.own, &colors) {
            continue;
        }
        let rows = (y1 - y0) as u32;
        for (k, row) in added.chunks_exact_mut(g.w * 4).enumerate() {
            let row = row[side.x0 * 4..side.x1 * 4].as_chunks_mut::<4>().0;
            let came = (k < aside.own).then(|| side.row(new, y1 - aside.own + k));
            for (i, px) in row.iter_mut().enumerate() {
                let x = span.start + i;
                if aside.moves[x] > aside.stays[x] || aside.misses[x] * 10 > rows {
                    continue;
                }
                *px = match came {
                    Some(came) => came.as_chunks::<4>().0[i],
                    None => colors[i].unwrap_or(background),
                };
            }
        }
        sidebars.push((side.x0, side.x1));
    }
    sidebars
}

/// Whether what moved `own` rows in the columns of `g` starts in the upper half: a sidebar
/// does, a chat button does not.
fn starts_high(
    g: &Geom,
    prev: &[u8],
    new: &[u8],
    (y0, y1): (usize, usize),
    own: usize,
    colors: &[Option<[u8; 4]>],
) -> bool {
    let shown: Vec<usize> = (y0..y1 - own)
        .map(|y| {
            let now = g.row(new, y).as_chunks::<4>().0;
            let before = g.row(prev, y + own).as_chunks::<4>().0;
            let pixels = now.iter().zip(before).zip(colors);
            pixels
                .filter(|((now, before), color)| {
                    g.close(now, before) && color.is_none_or(|c| !g.close(now, &c))
                })
                .count()
        })
        .collect();
    // The first tenth of it, not the first pixel: some may look alike by chance.
    let tenth = shown.iter().sum::<usize>() / 10;
    let mut seen = 0;
    let top = shown.iter().position(|n| {
        seen += n;
        seen > tenth
    });
    top.is_some_and(|top| top * 2 < y1 - y0)
}

fn most_common(colors: impl Iterator<Item = [u8; 4]>) -> Option<[u8; 4]> {
    let mut colors: Vec<[u8; 4]> = colors.collect();
    colors.sort_unstable();
    colors
        .chunk_by(|a, b| a == b)
        .max_by_key(|same| same.len())
        .map(|same| same[0])
}

/// Things that float at a fixed place over the page (a chat button, a cookie box) were stitched
/// in with the rows they covered. The new frame shows those rows further up, free of them: for
/// every place that needs it, calls `replace` with (its first column, its last column + 1, the
/// row of the new frame). `page` are the page's own background colors.
pub(crate) fn uncover(
    g: &Geom,
    prev: &[u8],
    new: &[u8],
    bars: Bars,
    d: usize,
    page: &[[u8; 3]],
    mut replace: impl FnMut(usize, usize, usize),
) {
    let y0 = bars.header;
    let rows = (g.h - bars.footer - y0).saturating_sub(d);
    let (across, down) = ((g.x1 - g.x0).div_ceil(CELL_W), rows.div_ceil(CELL_H));
    // Rows of each cell that differ, and rows that also stood still on screen.
    let mut cells = vec![(0u8, 0u8); across * down];
    for y in 0..rows {
        let (now, before) = (g.row(new, y0 + y), g.row(prev, y0 + y + d));
        if now == before {
            continue;
        }
        // The same place on screen as `before`, one step later.
        let still = g.row(new, y0 + y + d);
        for (cx, ((now, before), still)) in now
            .chunks(CELL_W * 4)
            .zip(before.chunks(CELL_W * 4))
            .zip(still.chunks(CELL_W * 4))
            .enumerate()
        {
            if g.rows_close(now, before, 0) {
                continue;
            }
            let cell = &mut cells[y / CELL_H * across + cx];
            cell.0 += 1;
            if g.rows_close(before, still, 0) && !settle::flat_in(before, page) {
                cell.1 += 1;
            }
        }
    }
    // Things in one piece: the cells that differ side by side.
    let mut open: Vec<usize> = Vec::new();
    let mut seen = vec![false; cells.len()];
    for start in 0..cells.len() {
        if seen[start] || cells[start].0 == 0 {
            continue;
        }
        seen[start] = true;
        open.push(start);
        let mut thing = Vec::new();
        while let Some(i) = open.pop() {
            thing.push(i);
            let (cx, cy) = (i % across, i / across);
            for ny in cy.saturating_sub(1)..(cy + 2).min(down) {
                for nx in cx.saturating_sub(1)..(cx + 2).min(across) {
                    let n = ny * across + nx;
                    if cells[n].0 != 0 && !seen[n] {
                        seen[n] = true;
                        open.push(n);
                    }
                }
            }
        }
        // Its rim blends with the page behind it, the rest stood still. Something as large as
        // half the page is no button on top of it.
        let still = thing.iter().filter(|&&i| cells[i].1 >= 4).count();
        if still * 4 < thing.len() || thing.len() * 2 > cells.len() {
            continue;
        }
        for i in thing {
            let x0 = g.x0 + i % across * CELL_W;
            let x1 = (x0 + CELL_W).min(g.x1);
            for y in i / across * CELL_H..((i / across + 1) * CELL_H).min(rows) {
                replace(x0, x1, y0 + y);
            }
        }
    }
}
