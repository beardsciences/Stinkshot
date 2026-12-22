//! The parts of a recording that stay when it is saved, on the 100 ns clock.

use std::ops::Range;
use std::time::Duration;

use anyhow::{Result, bail, ensure};

use crate::mf::duration_to_hns;

/// Kept parts in file order, none empty, none overlapping.
#[derive(Debug, PartialEq)]
pub struct Parts(Vec<Range<i64>>);

impl Parts {
    /// `keep` as far as the file goes, which is `dur` long (0 = unknown). An empty `keep` is
    /// the whole file.
    pub fn new(keep: &[Range<Duration>], dur: i64) -> Result<Parts> {
        let end = if dur > 0 { dur } else { i64::MAX };
        if keep.is_empty() {
            return Ok(Parts(std::iter::once(0..end).collect()));
        }
        let mut parts: Vec<Range<i64>> = Vec::with_capacity(keep.len());
        for part in keep {
            let (from, to) = (duration_to_hns(part.start), duration_to_hns(part.end));
            ensure!(from < to, "an empty part to keep");
            ensure!(
                parts.last().is_none_or(|p| p.end <= from),
                "parts to keep out of order"
            );
            if from < end {
                parts.push(from..to.min(end));
            }
        }
        if parts.is_empty() {
            bail!("the parts to keep are past the end of the recording");
        }
        Ok(Parts(parts))
    }

    pub fn iter(&self) -> std::slice::Iter<'_, Range<i64>> {
        self.0.iter()
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Length of all of them; None when the file's own length is unknown.
    pub fn total(&self) -> Option<i64> {
        let open = self.0.last().is_some_and(|p| p.end == i64::MAX);
        (!open).then(|| self.0.iter().map(|p| p.end - p.start).sum())
    }

    /// The part that is on at `at` in the saved file, and the time in the recording.
    pub fn source_at(&self, mut at: i64) -> Option<(usize, i64)> {
        for (i, p) in self.0.iter().enumerate() {
            if at < p.end - p.start {
                return Some((i, p.start + at));
            }
            at -= p.end - p.start;
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(a: u64, b: u64) -> Range<Duration> {
        Duration::from_millis(a)..Duration::from_millis(b)
    }

    const MS: i64 = 10_000;

    #[test]
    fn parts_follow_each_other_in_the_saved_file() {
        let p = Parts::new(&[ms(0, 1000), ms(2000, 2500)], 4000 * MS).unwrap();
        assert_eq!(p.total(), Some(1500 * MS));
        assert_eq!(p.source_at(0), Some((0, 0)));
        assert_eq!(p.source_at(999 * MS), Some((0, 999 * MS)));
        assert_eq!(p.source_at(1000 * MS), Some((1, 2000 * MS)));
        assert_eq!(p.source_at(1499 * MS), Some((1, 2499 * MS)));
        assert_eq!(p.source_at(1500 * MS), None);
    }

    #[test]
    fn they_end_with_the_file() {
        let p = Parts::new(&[ms(500, 9000), ms(9500, 9900)], 1000 * MS).unwrap();
        assert!(p.iter().eq([&(500 * MS..1000 * MS)]));
        assert_eq!(Parts::new(&[], 1000 * MS).unwrap().total(), Some(1000 * MS));
        // A file that does not say how long it is.
        assert_eq!(Parts::new(&[], 0).unwrap().total(), None);
        assert_eq!(Parts::new(&[ms(1, 2)], 0).unwrap().total(), Some(MS));
    }

    #[test]
    fn nonsense_is_refused() {
        for keep in [
            &[ms(5, 5)][..],
            &[ms(6, 5)],
            &[ms(5, 7), ms(6, 9)],
            &[ms(5, 7), ms(1, 2)],
            &[ms(5000, 6000)],
        ] {
            assert!(Parts::new(keep, 1000 * MS).is_err(), "{keep:?}");
        }
    }
}
