//! Idle watchdog. With nothing open the app should draw a root frame only every few seconds
//! (housekeeping timers) and use almost no CPU. When idle frames run above `LIMIT` per
//! `WINDOW`, or the UI thread uses more than `CPU_LIMIT` in one, this logs (at most once an
//! hour) both figures and which `request_repaint` calls asked for the frames (egui's
//! `repaint_causes`, file and line), so the log names the culprit the next time it happens.
//!
//! The CPU figure is there for wake-ups that draw nothing. One was found on Dec 21 2026:
//! tray-icon before 0.27 could leave a 15 ms timer running after the mouse passed over the
//! tray icon, so the UI thread woke 66 times a second (0.4% of a core) until the app
//! restarted, without a single extra frame.

use std::collections::HashMap;
use std::time::{Duration, Instant};

/// Length of one counting window.
const WINDOW: Duration = Duration::from_secs(60);
/// Idle frames per window above which the window is reported (2 a second on average).
const LIMIT: u32 = 120;
/// UI thread CPU per window above which the window is reported (0.25% of a core).
const CPU_LIMIT: Duration = Duration::from_millis(150);
/// Gap between two reports.
const REPORT_EVERY: Duration = Duration::from_secs(3600);
/// Causes named in a report.
const TOP: usize = 5;

pub struct IdleWatch {
    since: Instant,
    /// The UI thread's CPU time at `since`.
    cpu_since: Duration,
    frames: u32,
    causes: HashMap<String, u32>,
    reported: Option<Instant>,
}

impl IdleWatch {
    pub fn new(now: Instant, cpu: Duration) -> Self {
        Self {
            since: now,
            cpu_since: cpu,
            frames: 0,
            causes: HashMap::new(),
            reported: None,
        }
    }

    /// One root frame at `now`. `busy`: a window, recording or job is active (frames are
    /// expected then and the count starts over). `cpu`: the UI thread's CPU time so far.
    /// `causes`: what requested this frame, as "file:line reason". Returns a report line when
    /// one is due.
    pub fn frame(
        &mut self,
        now: Instant,
        busy: bool,
        cpu: Duration,
        causes: impl IntoIterator<Item = String>,
    ) -> Option<String> {
        if busy {
            self.restart(now, cpu);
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
        let used = cpu.saturating_sub(self.cpu_since);
        log::debug!(
            "idle frames: {} in {} s, {} ms CPU",
            self.frames,
            elapsed.as_secs(),
            used.as_millis()
        );
        // A window can be longer than `WINDOW` (one housekeeping frame a minute), so the CPU
        // limit grows with it.
        let cpu_limit = CPU_LIMIT.mul_f64(elapsed.as_secs_f64() / WINDOW.as_secs_f64());
        let due = (self.frames > LIMIT || used > cpu_limit)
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
                "idle frames: {} in {} s with nothing open, UI thread CPU {} ms; repaint \
                 requested by: {}",
                self.frames,
                elapsed.as_secs(),
                used.as_millis(),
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
        self.restart(now, cpu);
        report
    }

    fn restart(&mut self, now: Instant, cpu: Duration) {
        self.since = now;
        self.cpu_since = cpu;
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
            if let Some(r) = w.frame(at, false, Duration::ZERO, ["toast.rs:370 ".to_string()]) {
                out = Some(r);
            }
        }
        out
    }

    #[test]
    fn quiet_idle_is_not_reported() {
        let t0 = Instant::now();
        let mut w = IdleWatch::new(t0, Duration::ZERO);
        assert_eq!(run(&mut w, t0, 60, Duration::from_secs(61)), None);
    }

    #[test]
    fn busy_idle_is_reported_once_an_hour_with_its_causes() {
        let t0 = Instant::now();
        let mut w = IdleWatch::new(t0, Duration::ZERO);
        let r = run(&mut w, t0, 600, Duration::from_secs(61)).expect("report");
        assert!(r.contains("toast.rs:370"), "{r}");
        assert!(r.contains("x"), "{r}");
        // The next window is just as busy, but a report was made a minute ago.
        let t1 = t0 + Duration::from_secs(61);
        assert_eq!(run(&mut w, t1, 600, Duration::from_secs(61)), None);
        let t2 = t0 + REPORT_EVERY + Duration::from_secs(1);
        let mut w2 = IdleWatch::new(t2, Duration::ZERO);
        w2.reported = w.reported;
        assert!(run(&mut w2, t2, 600, Duration::from_secs(61)).is_some());
    }

    #[test]
    fn an_open_window_starts_the_count_over() {
        let t0 = Instant::now();
        let mut w = IdleWatch::new(t0, Duration::ZERO);
        // 5 frames a second for 100 s: a report at 60 s without the window opening at 50 s.
        for i in 1..=500u32 {
            let at = t0 + Duration::from_millis(u64::from(i) * 200);
            let busy = i == 250;
            let r = w.frame(at, busy, Duration::ZERO, Vec::new());
            assert_eq!(r, None, "frame {i}");
        }
    }

    /// The stuck tray timer: 66 wake-ups a second that draw nothing, so only the regular
    /// housekeeping frame arrives, with the CPU they used.
    #[test]
    fn wake_ups_without_frames_are_reported_by_their_cpu() {
        let (t0, start) = (Instant::now(), Duration::from_secs(9));
        let minute = Duration::from_secs(60);
        let mut w = IdleWatch::new(t0, start);
        let quiet = start + Duration::from_millis(30);
        assert_eq!(w.frame(t0 + minute, false, quiet, Vec::new()), None);
        // The next window took 255 ms, what the installed 0.1.9 used per minute.
        let used = quiet + Duration::from_millis(255);
        let r = w.frame(t0 + minute * 2, false, used, Vec::new());
        let r = r.expect("report");
        assert!(r.contains("CPU 255 ms"), "{r}");
    }

    /// CPU used while a window was open does not count against the idle window after it.
    #[test]
    fn cpu_used_while_busy_is_not_reported() {
        let t0 = Instant::now();
        let mut w = IdleWatch::new(t0, Duration::ZERO);
        let busy = Duration::from_secs(4);
        assert_eq!(
            w.frame(t0 + Duration::from_secs(30), true, busy, Vec::new()),
            None
        );
        let t = t0 + Duration::from_secs(91);
        assert_eq!(
            w.frame(t, false, busy + Duration::from_millis(20), Vec::new()),
            None
        );
    }
}
