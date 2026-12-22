//! Finding how far the page moved between two frames whose rows match as a whole.

use std::cell::Cell;

use crate::rows::{Bars, Pair};
use crate::settle;

/// A candidate offset is accepted when at most this percent of overlap rows mismatch.
const OVERLAP_BAD_ROW_PCT: usize = 3;
/// Max candidate offsets generated from row hashes before falling back to a full scan, and
/// those of the relaxed search, which looks closer at each.
const MAX_CANDIDATES: usize = 96;
const RELAXED_CANDIDATES: usize = 24;
/// Max anchor rows used to generate candidates.
const MAX_ANCHORS: usize = 16;
/// Anchor rows used for the relaxed (lazy content) search, spread over the band.
const RELAXED_ANCHORS: usize = 48;
/// Offsets this close to the last step are always tried by the relaxed search.
const LAST_STEP_SLACK: usize = 8;
/// Matching rows with something on them that make an offset more than blank meeting blank.
const SOLID_ROWS: usize = 8;

/// The rows between the bars, and the least that two frames must have in common there.
struct Band {
    top: usize,
    rows: usize,
    min_overlap: usize,
}

impl Band {
    fn new(p: &Pair, bars: Bars) -> Option<Self> {
        let rows = p.g.h.checked_sub(bars.header + bars.footer + 4)? + 4;
        let min_overlap = (rows / 10).max(4);
        (rows > min_overlap).then_some(Self {
            top: bars.header,
            rows,
            min_overlap,
        })
    }

    fn max_step(&self) -> usize {
        self.rows - self.min_overlap
    }
}

/// A step that `find_offset` found to fit.
#[derive(Clone, Copy)]
struct Fit {
    /// More than blank rows meeting blank ones.
    solid: bool,
    /// Rows that mismatch.
    bad: usize,
    d: usize,
}

impl Fit {
    fn beats(&self, other: &Fit, last_step: Option<usize>) -> bool {
        if self.solid != other.solid {
            return self.solid;
        }
        self.bad < other.bad
            || (self.bad == other.bad
                && match last_step {
                    Some(last) => self.d.abs_diff(last) < other.d.abs_diff(last),
                    None => self.d > other.d,
                })
    }
}

/// The step `d >= 1` with which row `y` of the new band equals row `y + d` of the previous one.
/// None when nothing verifies. Steps come from rows that are equal in both; with `scan`, every
/// step is tried when those lead nowhere (subpixel noise, a page that is mostly blank).
pub(crate) fn find_offset(
    p: &Pair,
    bars: Bars,
    last_step: Option<usize>,
    scan: bool,
) -> Option<usize> {
    let band = Band::new(p, bars)?;
    let (top, max_d) = (band.top, band.max_step());
    let best: Cell<Option<Fit>> = Cell::new(None);
    let try_step = |d: usize| {
        let overlap = band.rows - d;
        let mut limit = overlap * OVERLAP_BAD_ROW_PCT / 100;
        if let Some(best) = best.get().filter(|b| b.solid) {
            limit = limit.min(best.bad);
        }
        let (mut bad, mut shown) = (0usize, 0usize);
        for y in top..top + overlap {
            if !p.close(y, y + d) {
                bad += 1;
                if bad > limit {
                    return;
                }
            } else if shown < SOLID_ROWS && p.detailed(y) {
                shown += 1;
            }
        }
        let solid = shown >= SOLID_ROWS;
        let fit = Fit { solid, bad, d };
        if best.get().is_none_or(|b| fit.beats(&b, last_step)) {
            best.set(Some(fit));
        }
    };

    // Rows near the top of the new band are part of every overlap, so distinctive ones among
    // them suggest every possible step.
    let hashes = Hashes::sorted(p, &band);
    let mut rows: Vec<u64> = (top..top + band.min_overlap).map(|y| p.hash(y)).collect();
    let anchors = spread(hashes.rare(&rows), MAX_ANCHORS);
    for d in hashes.steps(&rows, anchors, max_d, MAX_CANDIDATES) {
        try_step(d);
    }
    // Nothing up there but blank rows: go by the ones further down.
    if best.get().is_none_or(|b| !b.solid) {
        rows.extend((top + band.min_overlap..top + band.rows).map(|y| p.hash(y)));
        let mut anchors = hashes.rare(&rows);
        anchors.retain(|&y| p.detailed(top + y));
        let anchors = spread(anchors, MAX_ANCHORS);
        for d in hashes.steps(&rows, anchors, max_d, MAX_CANDIDATES) {
            try_step(d);
        }
    }
    if scan && best.get().is_none() {
        for d in (1..=max_d).rev() {
            try_step(d);
        }
    }
    best.get().map(|b| b.d)
}

/// What `find_offset_relaxed` made of two frames.
pub(crate) struct Relaxed {
    /// Rows the header grew by.
    pub grown: usize,
    pub d: usize,
    /// Rows of the new frame that have loaded since the previous one: only those whose previous
    /// version looked unloaded.
    pub stale: Vec<usize>,
}

/// `find_offset` for frames that only partly overlap: rows at the top of the overlap that cover
/// others are a sticky bar that grew (or came to stick); other mismatching rows are rows of the
/// previous frame that changed in place since (lazy content that finished loading). A row that
/// shows the same in front of another color (lit up under the pointer) is no mismatch.
///
/// At least a third of the rest must match, with 8 or more distinctive rows among them. A
/// changed row counts as loaded only when its previous version looked unloaded (blank, nearly
/// flat or a placeholder); more than a few changed detailed rows reject the step, so a page with
/// repeating structure (a comment thread) never matches a frame that does not overlap it. Only
/// steps suggested by exact matches of distinctive rows (and those close to the last one) are
/// tried, which keeps this cheap on large frames. `page` are the page's background colors.
pub(crate) fn find_offset_relaxed(
    p: &Pair,
    bars: Bars,
    last_step: Option<usize>,
    page: &[[u8; 3]],
) -> Option<Relaxed> {
    let band = Band::new(p, bars)?;
    if band.rows <= band.min_overlap * 2 {
        return None;
    }
    let (top, max_bar) = (band.top, band.rows / 3);
    let same = |y: usize, was: usize| p.close(y, was) || p.tinted(y, was);
    let unloaded =
        |was: usize| !p.was_detailed(was) || settle::placeholder_row(p.before(was), page);
    // Rows in the color of the bar above them.
    let bar_colored =
        |y: usize| top > 0 && (0..3).all(|i| p.back(y)[i].abs_diff(p.back(0)[i]) <= 8);

    // (matched rows, d, rows the header grew by)
    let mut best: Option<(usize, usize, usize)> = None;
    for d in relaxed_steps(p, &band, last_step) {
        let end = top + band.rows - d;
        // What differs before the page shows again: blank rows may match by chance.
        let (mut grown, mut covered, mut shows) = (0, 0, false);
        for y in top..end.min(top + max_bar) {
            if !same(y, y + d) {
                grown = y + 1 - top;
                covered += usize::from(!unloaded(y + d));
            } else if p.was_detailed(y + d) {
                shows = true;
                break;
            }
        }
        if grown > 0 && !shows {
            continue;
        }
        // A bar has grown only over content, or in the color of the bar it extends (a header
        // that changed height). Else those rows have loaded.
        let colored = (top..top + grown).filter(|&y| bar_colored(y)).count();
        if covered * 4 < grown && colored * 2 < grown {
            grown = 0;
        }
        let overlap = end - top - grown;
        let need = band.min_overlap.max(overlap / 3);
        if overlap < need {
            continue;
        }
        let allowed = overlap - need;
        let noise = (overlap * OVERLAP_BAD_ROW_PCT / 100).max(1);
        let (mut matched, mut missed, mut distinct, mut changed) = (0, 0, 0, 0);
        for y in top + grown..end {
            if same(y, y + d) {
                matched += 1;
                distinct += usize::from(p.detailed(y));
            } else {
                missed += 1;
                changed += usize::from(!unloaded(y + d));
                if missed > allowed || changed > noise {
                    break;
                }
            }
        }
        if missed > allowed || changed > noise || matched < need || distinct < SOLID_ROWS {
            continue;
        }
        let off_last = |d: usize| last_step.map_or(0, |last| d.abs_diff(last));
        let better = best.is_none_or(|(m, best_d, _)| {
            matched > m || (matched == m && off_last(d) < off_last(best_d))
        });
        if better {
            best = Some((matched, d, grown));
        }
    }
    let (_, d, grown) = best?;
    // Rows that were detailed already stay as they are, and of those in another color only a
    // placeholder's are replaced.
    let stale = (top + grown..top + band.rows - d)
        .filter(|&y| {
            !p.close(y, y + d)
                && if p.tinted(y, y + d) {
                    settle::placeholder_row(p.before(y + d), page)
                } else {
                    unloaded(y + d)
                }
        })
        .collect();
    Some(Relaxed { grown, d, stale })
}

/// Steps worth trying in `find_offset_relaxed`: from distinctive rows of the new band (unique
/// there, rare in the previous one, not blank) that the previous band has as well, and those
/// close to the last step.
fn relaxed_steps(p: &Pair, band: &Band, last_step: Option<usize>) -> Vec<usize> {
    let max_d = band.max_step();
    let hashes = Hashes::sorted(p, band);
    let rows: Vec<u64> = (band.top..band.top + band.rows)
        .map(|y| p.hash(y))
        .collect();
    let mut anchors = hashes.rare(&rows);
    anchors.retain(|&y| p.detailed(band.top + y));
    let anchors = spread(anchors, RELAXED_ANCHORS);
    let mut steps = hashes.steps(&rows, anchors, max_d, RELAXED_CANDIDATES);
    if let Some(last) = last_step {
        let from = last.saturating_sub(LAST_STEP_SLACK).max(1);
        steps.extend((from..=last + LAST_STEP_SLACK).filter(|&d| d <= max_d));
        steps.sort_unstable();
        steps.dedup();
    }
    steps
}

/// `n` of `items`, spread evenly over them (all when there are fewer).
fn spread(items: Vec<usize>, n: usize) -> Vec<usize> {
    if items.len() <= n {
        return items;
    }
    (0..n).map(|i| items[i * items.len() / n]).collect()
}

/// The row hashes of the previous frame's band, sorted, each with its row in the band.
struct Hashes(Vec<(u64, u32)>);

impl Hashes {
    fn sorted(p: &Pair, band: &Band) -> Self {
        let mut hashes: Vec<(u64, u32)> = (0..band.rows)
            .map(|y| (p.hash_was(band.top + y), y as u32))
            .collect();
        hashes.sort_unstable();
        Self(hashes)
    }

    fn at(&self, hash: u64) -> &[(u64, u32)] {
        let from = self.0.partition_point(|&(v, _)| v < hash);
        let n = self.0[from..].partition_point(|&(v, _)| v == hash);
        &self.0[from..from + n]
    }

    /// Rows that occur once in `new` and here, but seldom.
    fn rare(&self, new: &[u64]) -> Vec<usize> {
        let mut sorted = new.to_vec();
        sorted.sort_unstable();
        (0..new.len())
            .filter(|&y| {
                let from = sorted.partition_point(|&v| v < new[y]);
                sorted.get(from + 1) != Some(&new[y]) && (1..=8).contains(&self.at(new[y]).len())
            })
            .collect()
    }

    /// The steps up to `max_d` at which rows `anchors` of `new` meet their like here: the `n`
    /// that most of them agree on.
    fn steps(&self, new: &[u64], anchors: Vec<usize>, max_d: usize, n: usize) -> Vec<usize> {
        let mut steps: Vec<usize> = anchors
            .into_iter()
            .flat_map(|y| {
                self.at(new[y])
                    .iter()
                    .filter_map(move |&(_, was)| (was as usize).checked_sub(y))
            })
            .filter(|d| (1..=max_d).contains(d))
            .collect();
        steps.sort_unstable();
        let mut votes: Vec<(usize, usize)> = steps
            .chunk_by(|a, b| a == b)
            .map(|same| (same.len(), same[0]))
            .collect();
        votes.sort_by_key(|&(n, _)| std::cmp::Reverse(n));
        votes.into_iter().take(n).map(|(_, d)| d).collect()
    }
}
