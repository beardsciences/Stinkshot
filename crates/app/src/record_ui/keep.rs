//! What the Trim window keeps of a recording: from the In handle to the Out handle, without
//! the parts cut out between them. Pure logic, in seconds.

use std::ops::Range;
use std::time::Duration;

/// Shortest cut, and shortest piece that stays between two of them.
const MIN_PIECE: f64 = 0.1;
/// What is left of a piece under a cut's edge is dropped when it is shorter than a frame.
const NOTHING: f64 = 0.02;

/// What can be moved along the filmstrip.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Handle {
    In,
    Playhead,
    /// The two ends of a cut, by its place in `Keep::cuts`.
    CutFrom(usize),
    CutTo(usize),
    Out,
}

impl Handle {
    /// The cut it belongs to.
    pub fn cut(self) -> Option<usize> {
        match self {
            Handle::CutFrom(i) | Handle::CutTo(i) => Some(i),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Keep {
    pub dur: f64,
    pub start: f64,
    pub end: f64,
    /// Cut out, in order and apart. One can lie outside `start..end`: it comes back when the
    /// handle does.
    cuts: Vec<(f64, f64)>,
}

impl Keep {
    pub fn all(dur: f64) -> Keep {
        Keep {
            dur,
            start: 0.0,
            end: dur,
            cuts: Vec::new(),
        }
    }

    /// The cuts, with their places, that show between In and Out.
    pub fn cuts(&self) -> impl Iterator<Item = (usize, (f64, f64))> + '_ {
        let (start, end) = (self.start, self.end);
        self.cuts
            .iter()
            .copied()
            .enumerate()
            .filter(move |(_, (from, to))| *to > start && *from < end)
    }

    /// In Tab order.
    pub fn handles(&self) -> Vec<Handle> {
        let mut all = vec![Handle::In, Handle::Playhead];
        all.extend(
            self.cuts()
                .flat_map(|(i, _)| [Handle::CutFrom(i), Handle::CutTo(i)]),
        );
        all.push(Handle::Out);
        all
    }

    /// Where a handle is; the playhead is not known here.
    pub fn place(&self, handle: Handle) -> Option<f64> {
        match handle {
            Handle::In => Some(self.start),
            Handle::Out => Some(self.end),
            Handle::CutFrom(i) => self.cuts.get(i).map(|c| c.0),
            Handle::CutTo(i) => self.cuts.get(i).map(|c| c.1),
            Handle::Playhead => None,
        }
    }

    /// The pieces that stay, in order. Never empty: `move_to` and `cut` see to it, except in
    /// a recording of a frame or so, which stays whole.
    pub fn parts(&self) -> Vec<(f64, f64)> {
        let mut parts = self.pieces();
        if parts.is_empty() {
            parts.push((self.start, self.end));
        }
        parts
    }

    fn pieces(&self) -> Vec<(f64, f64)> {
        let mut parts = Vec::with_capacity(self.cuts.len() + 1);
        let mut from = self.start;
        let mut push = |a: f64, b: f64| {
            if b - a > NOTHING {
                parts.push((a, b));
            }
        };
        for (_, (a, b)) in self.cuts() {
            push(from, a);
            from = b;
        }
        push(from, self.end);
        parts
    }

    /// The parts for the exporter; none = the whole recording.
    pub fn ranges(&self) -> Vec<Range<Duration>> {
        let secs = |t: f64| Duration::from_secs_f64(t.max(0.0));
        if self.is_whole() {
            return Vec::new();
        }
        self.parts()
            .into_iter()
            .map(|(a, b)| secs(a)..secs(b))
            .collect()
    }

    fn is_whole(&self) -> bool {
        self.start <= 0.0 && self.end >= self.dur && self.cuts().next().is_none()
    }

    /// Length of what stays.
    pub fn total(&self) -> f64 {
        self.pieces().iter().map(|(a, b)| b - a).sum()
    }

    /// First and last moment that stay.
    pub fn first(&self) -> f64 {
        self.parts()[0].0
    }

    pub fn last(&self) -> f64 {
        self.parts().last().map_or(self.end, |p| p.1)
    }

    /// `t`, or the end of the cut it is in.
    pub fn after_cut(&self, t: f64) -> f64 {
        self.cuts()
            .find(|(_, (from, to))| (*from..*to).contains(&t))
            .map_or(t, |(_, (_, to))| to)
    }

    /// Smallest length that stays.
    fn min_total(&self) -> f64 {
        (self.dur / 2.0).min(0.2)
    }

    /// Move `handle` to `t`, as far as it can go: In and Out do not cross, cuts stay in order
    /// and apart, and something always stays.
    pub fn move_to(&mut self, handle: Handle, t: f64) {
        let before = self.clone();
        let gap = self.min_total();
        let (start, end, dur) = (self.start, self.end, self.dur);
        let left = |i: usize| match i.checked_sub(1).and_then(|p| before.cuts.get(p)) {
            Some(c) if c.1 > start => c.1 + MIN_PIECE,
            _ => start,
        };
        let right = |i: usize| match before.cuts.get(i + 1) {
            Some(c) if c.0 < end => c.0 - MIN_PIECE,
            _ => end,
        };
        match handle {
            Handle::Playhead => {}
            Handle::In => self.start = t.clamp(0.0, (end - gap).max(0.0)),
            Handle::Out => self.end = t.clamp((start + gap).min(dur), dur),
            Handle::CutFrom(i) => {
                if let Some(c) = self.cuts.get_mut(i) {
                    let most = c.1 - MIN_PIECE;
                    c.0 = t.clamp(left(i).min(most), most);
                }
            }
            Handle::CutTo(i) => {
                if let Some(c) = self.cuts.get_mut(i) {
                    let least = c.0 + MIN_PIECE;
                    c.1 = t.clamp(least, right(i).max(least));
                }
            }
        }
        if self.total() < gap {
            *self = before;
        }
    }

    /// Cut a piece out from `at` on, a starting size to adjust: at one of the ends, in the
    /// middle of the longest piece instead. None when `at` is in a cut or there is no room.
    pub fn cut(&mut self, at: f64) -> Option<usize> {
        let parts = self.parts();
        let near = |t: f64| (at - t).abs() < 0.05;
        let (lo, hi, at) = if near(self.first()) || near(self.last()) {
            let (a, b) = parts
                .iter()
                .copied()
                .max_by(|p, q| (p.1 - p.0).total_cmp(&(q.1 - q.0)))?;
            (a, b, None)
        } else {
            let (a, b) = parts
                .iter()
                .copied()
                .find(|(a, b)| (*a..*b).contains(&at))?;
            (a, b, Some(at))
        };
        // The pieces beside a cut stay at least that long, except at In and Out.
        let lo = if lo > self.start { lo + MIN_PIECE } else { lo };
        let hi = if hi < self.end { hi - MIN_PIECE } else { hi };
        let mut len = (self.total() * 0.15).clamp(MIN_PIECE, 10.0).min(hi - lo);
        if len < MIN_PIECE {
            return None;
        }
        // From the playhead even when that makes it shorter, back a little when that is too
        // short to see.
        if let Some(room) = at.map(|at| hi - at)
            && room >= 0.5
        {
            len = len.min(room);
        }
        let from = at.unwrap_or((lo + hi - len) / 2.0).clamp(lo, hi - len);
        let i = self.cuts.partition_point(|c| c.0 < from);
        let before = self.clone();
        self.cuts.insert(i, (from, from + len));
        // One left outside In and Out can be in the way of the new one.
        let apart = self.cuts.windows(2).all(|c| c[0].1 <= c[1].0);
        if !apart || self.total() < self.min_total() {
            *self = before;
            return None;
        }
        Some(i)
    }

    /// Put a cut back in.
    pub fn restore(&mut self, i: usize) {
        if i < self.cuts.len() {
            self.cuts.remove(i);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keep(dur: f64, start: f64, end: f64, cuts: &[(f64, f64)]) -> Keep {
        Keep {
            dur,
            start,
            end,
            cuts: cuts.to_vec(),
        }
    }

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-9
    }

    #[test]
    fn handles_cannot_cross_or_leave_the_clip() {
        let moved = |h: Handle, t: f64, start: f64, end: f64| {
            let mut k = keep(10.0, start, end, &[]);
            k.move_to(h, t);
            (k.start, k.end)
        };
        // In stops short of Out by the smallest length, and Out past In.
        let (s, e) = moved(Handle::In, 9.9, 1.0, 5.0);
        assert!(close(s, 4.8) && e == 5.0);
        let (s, e) = moved(Handle::Out, 0.0, 2.0, 5.0);
        assert!(s == 2.0 && close(e, 2.2));
        // Not past the clip.
        assert_eq!(moved(Handle::In, -3.0, 1.0, 5.0), (0.0, 5.0));
        assert_eq!(moved(Handle::Out, 99.0, 1.0, 5.0), (1.0, 10.0));
        // The playhead leaves the range alone.
        assert_eq!(moved(Handle::Playhead, 3.0, 1.0, 5.0), (1.0, 5.0));
        // A tiny clip still has a valid range.
        let mut k = Keep::all(0.3);
        k.move_to(Handle::In, 0.3);
        assert!(k.start <= k.end - 0.15 + 1e-9);
    }

    #[test]
    fn what_stays_goes_around_the_cuts() {
        let k = keep(10.0, 1.0, 9.0, &[(0.2, 0.5), (3.0, 4.0), (8.5, 9.5)]);
        assert_eq!(k.parts(), [(1.0, 3.0), (4.0, 8.5)]);
        assert!(close(k.total(), 6.5));
        assert_eq!((k.first(), k.last()), (1.0, 8.5));
        assert_eq!(k.after_cut(3.5), 4.0);
        assert_eq!(k.after_cut(4.0), 4.0);
        assert_eq!(k.after_cut(2.0), 2.0);
        assert_eq!(k.ranges().len(), 2);
        // The first cut is outside: not shown, no handles.
        assert_eq!(
            k.handles(),
            [
                Handle::In,
                Handle::Playhead,
                Handle::CutFrom(1),
                Handle::CutTo(1),
                Handle::CutFrom(2),
                Handle::CutTo(2),
                Handle::Out
            ]
        );
        assert!(Keep::all(10.0).ranges().is_empty(), "everything");
        assert_eq!(keep(10.0, 0.0, 9.0, &[]).ranges().len(), 1);
        // A cut from the very start is a later start.
        assert_eq!(keep(9.0, 0.0, 9.0, &[(0.0, 2.0)]).parts(), [(2.0, 9.0)]);
    }

    #[test]
    fn cuts_stay_in_order_and_apart() {
        let cuts = [(2.0, 3.0), (5.0, 6.0)];
        let moved = |h: Handle, t: f64| {
            let mut k = keep(10.0, 1.0, 9.0, &cuts);
            k.move_to(h, t);
            k.cuts
        };
        assert!(close(moved(Handle::CutFrom(0), 0.0)[0].0, 1.0), "at In");
        assert!(
            close(moved(Handle::CutFrom(0), 4.0)[0].0, 2.9),
            "not past its end"
        );
        assert!(
            close(moved(Handle::CutTo(0), 7.0)[0].1, 4.9),
            "not into the next"
        );
        assert!(
            close(moved(Handle::CutFrom(1), 0.0)[1].0, 3.1),
            "not into the last"
        );
        assert!(close(moved(Handle::CutTo(1), 99.0)[1].1, 9.0), "at Out");
        // A handle of a cut that is gone does nothing.
        assert_eq!(moved(Handle::CutTo(7), 4.0), cuts);
    }

    #[test]
    fn something_always_stays() {
        let mut k = keep(10.0, 0.0, 10.0, &[(1.0, 10.0)]);
        k.move_to(Handle::In, 5.0);
        assert_eq!(k.start, 0.0, "all of it would be cut");
        k.move_to(Handle::In, 0.5);
        assert_eq!(k.start, 0.5);
        k.move_to(Handle::CutFrom(0), 0.0);
        assert_eq!(k.cuts, [(1.0, 10.0)]);
        assert!(k.total() >= 0.2);
    }

    #[test]
    fn a_new_cut_starts_at_the_playhead() {
        let mut k = Keep::all(20.0);
        assert_eq!(k.cut(5.0), Some(0));
        assert_eq!(k.cuts, [(5.0, 8.0)]);
        assert_eq!(k.cut(6.0), None, "in a cut");
        assert_eq!(k.cut(5.0), None, "where it just cut");
        // Up to the next one, and back from it when that is too short.
        for (at, starts) in [(4.0, 4.0), (4.8, 2.35)] {
            assert_eq!(k.cut(at), Some(0));
            let (from, to) = k.cuts[0];
            assert!(close(to, 4.9) && close(from, starts), "{from}..{to}");
            k.restore(0);
        }
        assert_eq!(k.cuts, [(5.0, 8.0)]);
        k.restore(9);
        assert_eq!(k.cuts.len(), 1);
    }

    #[test]
    fn at_the_ends_it_goes_into_the_longest_piece() {
        for at in [0.0, 20.0] {
            let mut k = Keep::all(20.0);
            assert_eq!(k.cut(at), Some(0));
            assert_eq!(k.cuts, [(8.5, 11.5)]);
        }
        // Until there is no room.
        let mut k = Keep::all(1.0);
        let mut n = 0;
        while k.cut(0.0).is_some() {
            n += 1;
            assert!(n < 20 && k.total() >= 0.2);
            assert!(
                k.cuts
                    .windows(2)
                    .all(|c| c[1].0 - c[0].1 > MIN_PIECE - 1e-9)
            );
        }
        assert!(n >= 2, "{n}");
    }

    #[test]
    fn a_cut_left_outside_is_not_doubled() {
        let mut k = keep(10.0, 0.0, 3.0, &[(3.05, 6.0)]);
        // The new one would reach into it once Out moves back: it stops at Out.
        assert_eq!(k.cut(2.9), Some(0));
        assert!(k.cuts[0].1 <= 3.0 + 1e-9);
        k.move_to(Handle::Out, 10.0);
        assert_eq!(k.parts().len(), 3);
    }
}
