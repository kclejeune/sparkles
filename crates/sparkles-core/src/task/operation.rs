//! The phase and the predicted time remaining of an operation that reports a fraction and
//! a message.
//!
//! A backup, an index build, a compaction or a clone reports through a
//! [`Progress`](super::Progress), which carries no counts. An [`OperationTracker`] on the
//! receiving side reads the phase from the message and times the fraction. A message has
//! the form `phase · detail`, as in the messages of a load.
//!
//! Only *measured* work gets an estimate, which is work that counts what it has done
//! against a known total. Its detail has the form `N of M unit`, which [`counted`] and
//! [`counted_bytes`] write. A fraction that only marks which step runs, or that
//! approaches its end without a known total as a reasoning run does, says nothing about
//! the time left, so a report without a count clears the estimate.

use super::human_count;
use super::load::Eta;
use std::time::{Duration, Instant};

/// Separates the phase of a message from its detail.
const SEPARATOR: &str = " · ";

/// The longest text taken as the name of a phase, in bytes.
const MAX_PHASE: usize = 64;

/// A fall of the fraction by more than this starts a new measurement. A smaller one is a
/// late report from another thread.
const RESTART: f64 = 0.02;

/// The state of an operation at one moment.
#[derive(Clone, Debug, Default, PartialEq)]
#[non_exhaustive]
pub struct OperationProgress {
    /// What the operation does now, such as `merging permutations`.
    pub phase: Option<String>,
    /// The message as reported.
    pub message: String,
    /// The fraction done in `[0, 1]`.
    pub fraction: f32,
    /// The time since the tracker was made.
    pub elapsed: Duration,
    /// The predicted time to the end of the operation. It is `None` for work without a
    /// known total, in the first second of measured work and below 2% of it.
    pub estimated_remaining: Option<Duration>,
}

impl OperationProgress {
    /// [`estimated_remaining`](Self::estimated_remaining) in whole milliseconds.
    pub fn estimated_remaining_ms(&self) -> Option<u64> {
        self.estimated_remaining
            .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
    }
}

/// Turns the reports of one operation into [`OperationProgress`].
pub struct OperationTracker {
    started: Instant,
    /// when the measured work started and the fraction it started from
    base: Option<(Instant, f64)>,
    /// the greatest fraction since `base`
    reached: f64,
    eta: Eta,
}

impl Default for OperationTracker {
    fn default() -> Self {
        OperationTracker::new()
    }
}

impl OperationTracker {
    /// The tracker of an operation that starts now.
    pub fn new() -> OperationTracker {
        OperationTracker {
            started: Instant::now(),
            base: None,
            reached: 0.0,
            eta: Eta::default(),
        }
    }

    /// The operation reported `fraction` and `message`. The work is measured when the
    /// message holds a count.
    pub fn report(&mut self, fraction: f32, message: &str) -> OperationProgress {
        self.report_at(Instant::now(), fraction, message, is_counted(message))
    }

    /// Like [`report`](Self::report) for a fraction that is known to follow the work done,
    /// whatever the message says.
    pub fn measured(&mut self, fraction: f32, message: &str) -> OperationProgress {
        self.report_at(Instant::now(), fraction, message, true)
    }

    fn report_at(
        &mut self,
        now: Instant,
        fraction: f32,
        message: &str,
        measured: bool,
    ) -> OperationProgress {
        // a NaN counts as nothing done
        let fraction = if fraction > 0.0 {
            f64::from(fraction.min(1.0))
        } else {
            0.0
        };
        let estimated_remaining = if measured {
            self.estimate(now, fraction)
        } else {
            self.base = None;
            None
        };
        OperationProgress {
            phase: phase_of(message).map(str::to_owned),
            message: message.to_owned(),
            fraction: fraction as f32,
            elapsed: now.saturating_duration_since(self.started),
            estimated_remaining,
        }
    }

    fn estimate(&mut self, now: Instant, fraction: f64) -> Option<Duration> {
        let (since, from) = match self.base {
            Some(base) if fraction + RESTART >= self.reached => base,
            _ => {
                self.base = Some((now, fraction));
                self.reached = fraction;
                self.eta = Eta::default();
                return None;
            }
        };
        self.reached = self.reached.max(fraction);
        let elapsed = now.saturating_duration_since(since).as_secs_f64();
        // The work before `from` was not measured, so the rate leaves it out.
        let done = (self.reached - from) / (1.0 - from).max(f64::EPSILON);
        self.eta
            .update(elapsed, done)
            .and_then(|s| Duration::try_from_secs_f64(s).ok())
    }
}

/// The message of measured work, such as `copying quads · 1.2M of 8.4M quads`.
pub fn counted(phase: &str, done: u64, total: u64, unit: &str) -> String {
    format!(
        "{phase}{SEPARATOR}{} of {} {unit}",
        human_count(done.min(total)),
        human_count(total)
    )
}

/// [`counted`] for bytes, such as `copying files · 1.2 MB of 3.4 GB`.
pub fn counted_bytes(phase: &str, done: u64, total: u64) -> String {
    format!(
        "{phase}{SEPARATOR}{} of {}",
        human_bytes(done.min(total)),
        human_bytes(total)
    )
}

/// A size with at most one decimal and a decimal unit, such as `950 B` or `1.2 MB`.
fn human_bytes(n: u64) -> String {
    let (div, unit) = match n {
        0..1_000 => return format!("{n} B"),
        // From here on, one decimal would round up to 1000.0 kB.
        1_000..999_950 => (1e3, "kB"),
        999_950..999_950_000 => (1e6, "MB"),
        999_950_000..999_950_000_000 => (1e9, "GB"),
        _ => (1e12, "TB"),
    };
    format!("{:.1} {unit}", n as f64 / div)
}

/// Whether the detail of `message` counts the work done against a total.
fn is_counted(message: &str) -> bool {
    message.split_once(SEPARATOR).is_some_and(|(_, detail)| {
        detail.starts_with(|c: char| c.is_ascii_digit()) && detail.contains(" of ")
    })
}

/// The phase that `message` names. The phase ends at the first ` · `, and a prefix such
/// as `auto: ` that names the operation is left out. A text with a digit or a slash can
/// hold a count, a name or a path, so it is no phase.
fn phase_of(message: &str) -> Option<&str> {
    let head = message.split_once(SEPARATOR).map_or(message, |(p, _)| p);
    let phase = head.rsplit_once(": ").map_or(head, |(_, p)| p).trim();
    let plain = !phase.contains(|c: char| c.is_ascii_digit() || matches!(c, '/' | '\\' | '"'));
    (plain && !phase.is_empty() && phase.len() <= MAX_PHASE).then_some(phase)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(t: &OperationTracker, secs: f64) -> Instant {
        t.started + Duration::from_secs_f64(secs)
    }

    fn secs(p: &OperationProgress) -> f64 {
        p.estimated_remaining.expect("an estimate").as_secs_f64()
    }

    #[test]
    fn counted_messages_name_the_phase_and_the_work() {
        let m = counted("copying quads", 1_200_000, 8_400_000, "quads");
        assert_eq!(m, "copying quads · 1.2M of 8.4M quads");
        assert!(is_counted(&m));
        assert_eq!(phase_of(&m), Some("copying quads"));
        // a total that grew meanwhile never shows more than all of it
        assert_eq!(counted("x", 9, 5, "rows"), "x · 5 of 5 rows");
        let m = counted_bytes("copying files", 999, 3_400_000_000);
        assert_eq!(m, "copying files · 999 B of 3.4 GB");
        assert!(is_counted(&m));
        assert_eq!(human_bytes(999_949), "999.9 kB");
        assert_eq!(human_bytes(999_950), "1.0 MB");
    }

    #[test]
    fn a_phase_holds_no_counts_names_or_paths() {
        assert_eq!(phase_of("computing"), Some("computing"));
        assert_eq!(phase_of("auto: reasoning"), Some("reasoning"));
        assert_eq!(phase_of("auto: reading · 3 graphs"), Some("reading"));
        assert_eq!(phase_of("round 2 (17 derived)"), None);
        assert_eq!(phase_of("fetching /srv/data"), None);
        assert_eq!(phase_of("retrieving \"x\""), None);
        assert_eq!(phase_of(""), None);
        assert_eq!(phase_of(" · 3 of 4 rows"), None);
        assert_eq!(phase_of(&"x".repeat(MAX_PHASE + 1)), None);
    }

    #[test]
    fn measured_work_gets_an_estimate() {
        let mut t = OperationTracker::new();
        let r = |t: &mut OperationTracker, s: f64, f: f32, m: &str| {
            let now = at(t, s);
            t.report_at(now, f, m, is_counted(m))
        };
        // the time before the measured work is no part of the rate
        assert!(
            r(&mut t, 9.0, 0.2, "planning")
                .estimated_remaining
                .is_none()
        );
        let m = counted("uploading", 0, 100, "blobs");
        let first = r(&mut t, 10.0, 0.2, &m);
        assert!(first.estimated_remaining.is_none());
        // too early
        assert!(r(&mut t, 10.5, 0.24, &m).estimated_remaining.is_none());
        // a quarter of the rest took 2 s
        let p = r(&mut t, 12.0, 0.4, &m);
        assert!((secs(&p) - 6.0).abs() < 1e-3, "{p:?}");
        assert_eq!(p.phase.as_deref(), Some("uploading"));
        assert_eq!(p.elapsed, Duration::from_secs(12));
        assert_eq!(
            p.estimated_remaining_ms(),
            Some(p.estimated_remaining.unwrap().as_millis() as u64)
        );
        // a late report of another thread neither restarts nor raises the estimate
        let late = r(&mut t, 12.5, 0.39, &m);
        assert!(secs(&late) <= 6.5, "{late:?}");
        // a step without a count has none, and the next measured one starts afresh
        assert!(
            r(&mut t, 13.0, 0.9, "checking")
                .estimated_remaining
                .is_none()
        );
        assert!(r(&mut t, 20.0, 0.9, &m).estimated_remaining.is_none());
    }

    #[test]
    fn a_restart_drops_the_estimate() {
        let mut t = OperationTracker::new();
        let now = at(&t, 0.0);
        t.report_at(now, 0.0, "a", true);
        let now = at(&t, 4.0);
        assert!((secs(&t.report_at(now, 0.5, "a", true)) - 4.0).abs() < 1e-3);
        let now = at(&t, 5.0);
        assert!(
            t.report_at(now, 0.0, "b", true)
                .estimated_remaining
                .is_none()
        );
        let now = at(&t, 7.0);
        assert!((secs(&t.report_at(now, 0.25, "b", true)) - 6.0).abs() < 1e-3);
    }

    #[test]
    fn coarse_and_invalid_reports_have_no_estimate() {
        let mut t = OperationTracker::new();
        for (s, f) in [(0.0, 0.1), (5.0, 0.45), (9.0, 0.6)] {
            let now = at(&t, s);
            let p = t.report_at(now, f, "reasoning", false);
            assert_eq!(p.estimated_remaining, None);
            assert_eq!(p.phase.as_deref(), Some("reasoning"));
        }
        assert_eq!(t.report(f32::NAN, "x").fraction, 0.0);
        assert_eq!(t.report(7.0, "x").fraction, 1.0);
        assert_eq!(t.measured(1.0, "x").estimated_remaining, None);
    }
}
