//! Idle frame watchdog. With nothing open the app should draw a root frame only every few
//! seconds (housekeeping timers). A tray-idle instance was measured with its UI thread
//! waking 170-200 times a second and its GPU engine busy, which a fresh instance did not
//! reproduce, so the cause depends on what happened earlier in the session. When idle
//! frames run above `LIMIT` per `WINDOW`, this logs (at most once an hour) how many there
//! were and which `request_repaint` calls asked for them (egui's `repaint_causes`, file and
//! line), so the log names the culprit the next time it happens.

use std::collections::HashMap;
use std::time::{Duration, Instant};

/// Length of one counting window.
const WINDOW: Duration = Duration::from_secs(60);
/// Idle frames per window above which the window is reported (2 a second on average).
const LIMIT: u32 = 120;
/// Gap between two reports.
const REPORT_EVERY: Duration = Duration::from_secs(3600);
/// Causes named in a report.
const TOP: usize = 5;

pub struct IdleWatch {
    since: Instant,
    frames: u32,
    causes: HashMap<String, u32>,
    reported: Option<Instant>,
}

impl IdleWatch {
    pub fn new(now: Instant) -> Self {
        Self {
            since: now,
            frames: 0,
            causes: HashMap::new(),
            reported: None,
        }
    }

    /// One root frame at `now`. `busy`: a window, recording or job is active (frames are
    /// expected then and the count starts over). `causes`: what requested this frame, as
    /// "file:line reason". Returns a report line when one is due.
    pub fn frame(
        &mut self,
        now: Instant,
        busy: bool,
        causes: impl IntoIterator<Item = String>,
    ) -> Option<String> {
        if busy {
            self.restart(now);
            return None;
        }
        self.frames += 1;
        for c in causes {
            *self.causes.entry(c).or_default() += 1;
        }
        let elapsed = now.saturating_duration_since(self.since);
        if elapsed < WINDOW {
            return None;
        }
        log::debug!("idle frames: {} in {} s", self.frames, elapsed.as_secs());
        let due = self.frames > LIMIT
            && self
                .reported
                .is_none_or(|t| now.saturating_duration_since(t) >= REPORT_EVERY);
        let report = due.then(|| {
            let mut top: Vec<(&String, &u32)> = self.causes.iter().collect();
            top.sort_by(|a, b| b.1.cmp(a.1).then_with(|| a.0.cmp(b.0)));
            let named: Vec<String> = top
                .into_iter()
                .take(TOP)
                .map(|(c, n)| format!("{c} x{n}"))
                .collect();
            format!(
                "idle frames: {} in {} s with nothing open; repaint requested by: {}",
                self.frames,
                elapsed.as_secs(),
                if named.is_empty() {
                    "(no recorded cause)".to_string()
                } else {
                    named.join(", ")
                }
            )
        });
        if report.is_some() {
            self.reported = Some(now);
        }
        self.restart(now);
        report
    }

    fn restart(&mut self, now: Instant) {
        self.since = now;
        self.frames = 0;
        self.causes.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(w: &mut IdleWatch, t0: Instant, frames: u32, span: Duration) -> Option<String> {
        let mut out = None;
        for i in 0..frames {
            let at = t0 + span.mul_f64(f64::from(i + 1) / f64::from(frames));
            if let Some(r) = w.frame(at, false, ["toast.rs:370 ".to_string()]) {
                out = Some(r);
            }
        }
        out
    }

    #[test]
    fn quiet_idle_is_not_reported() {
        let t0 = Instant::now();
        let mut w = IdleWatch::new(t0);
        assert_eq!(run(&mut w, t0, 60, Duration::from_secs(61)), None);
    }

    #[test]
    fn busy_idle_is_reported_once_an_hour_with_its_causes() {
        let t0 = Instant::now();
        let mut w = IdleWatch::new(t0);
        let r = run(&mut w, t0, 600, Duration::from_secs(61)).expect("report");
        assert!(r.contains("toast.rs:370"), "{r}");
        assert!(r.contains("x"), "{r}");
        // The next window is just as busy, but a report was made a minute ago.
        let t1 = t0 + Duration::from_secs(61);
        assert_eq!(run(&mut w, t1, 600, Duration::from_secs(61)), None);
        let t2 = t0 + REPORT_EVERY + Duration::from_secs(1);
        let mut w2 = IdleWatch::new(t2);
        w2.reported = w.reported;
        assert!(run(&mut w2, t2, 600, Duration::from_secs(61)).is_some());
    }

    #[test]
    fn an_open_window_starts_the_count_over() {
        let t0 = Instant::now();
        let mut w = IdleWatch::new(t0);
        // 5 frames a second for 100 s: a report at 60 s without the window opening at 50 s.
        for i in 1..=500u32 {
            let at = t0 + Duration::from_millis(u64::from(i) * 200);
            let busy = i == 250;
            assert_eq!(w.frame(at, busy, Vec::new()), None, "frame {i}");
        }
    }
}
