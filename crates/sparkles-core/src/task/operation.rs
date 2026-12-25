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
//!
//! The estimate comes from the count and not from the fraction, since the counted work is
//! often only a part of the operation. It predicts the end of that work and leaves out the
//! steps after it, whose length is not known.

use super::human_count;
use super::load::Eta;
use crate::error::human_bytes;
use std::ops::Range;
use std::time::{Duration, Instant};

/// Separates the phase of a message from its detail.
const SEPARATOR: &str = " · ";

/// The longest text taken as the name of a phase, in bytes.
const MAX_PHASE: usize = 64;

/// A fall of the counted part by more than this starts a new measurement. A smaller one is
/// a late report from another thread.
const RESTART: f64 = 0.02;

/// The counted work of a full-text index build in the fraction that the build publishes.
/// Writing the index follows and counts nothing.
pub const TEXT_INDEX_COUNTED: Range<f32> = 0.0..0.9;

/// The counted work of a spatial index build in the fraction that the build publishes.
/// Finding the geometries comes before it, and packing the tree follows. Neither counts.
pub const GEO_INDEX_COUNTED: Range<f32> = 0.1..0.9;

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
    /// The predicted time to the end of the counted work, without the steps that follow
    /// it. It is `None` for work without a known total, in the first second of measured
    /// work and below 2% of it.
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
    work: Option<Measured>,
}

/// Counted work under way.
struct Measured {
    phase: Option<String>,
    /// when the measurement started and the part that was done by then
    since: Instant,
    from: f64,
    /// the greatest part done since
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
            work: None,
        }
    }

    /// The operation reported `fraction` and `message`. The work is measured when the
    /// message holds a count.
    pub fn report(&mut self, fraction: f32, message: &str) -> OperationProgress {
        self.report_at(Instant::now(), fraction, message, counted_part(message))
    }

    /// Like [`report`](Self::report) for a fraction that is known to follow the work done
    /// within `counted`, whatever the message says. The estimate predicts when it reaches
    /// the end of that range. There is none before the range starts.
    pub fn measured(
        &mut self,
        fraction: f32,
        counted: Range<f32>,
        message: &str,
    ) -> OperationProgress {
        let part = part_of(fraction, &counted);
        self.report_at(Instant::now(), fraction, message, part)
    }

    fn report_at(
        &mut self,
        now: Instant,
        fraction: f32,
        message: &str,
        part: Option<f64>,
    ) -> OperationProgress {
        // a NaN counts as nothing done
        let fraction = if fraction > 0.0 {
            fraction.min(1.0)
        } else {
            0.0
        };
        let phase = phase_of(message);
        let estimated_remaining = match part {
            Some(part) => self.estimate(now, phase, if part > 0.0 { part.min(1.0) } else { 0.0 }),
            None => {
                self.work = None;
                None
            }
        };
        OperationProgress {
            phase: phase.map(str::to_owned),
            message: message.to_owned(),
            fraction,
            elapsed: now.saturating_duration_since(self.started),
            estimated_remaining,
        }
    }

    /// The time left of the counted work of `phase`, of which `part` is done.
    fn estimate(&mut self, now: Instant, phase: Option<&str>, part: f64) -> Option<Duration> {
        let Some(work) = self
            .work
            .as_mut()
            .filter(|w| w.phase.as_deref() == phase && part + RESTART >= w.reached)
        else {
            self.work = Some(Measured {
                phase: phase.map(str::to_owned),
                since: now,
                from: part,
                reached: part,
                eta: Eta::default(),
            });
            return None;
        };
        work.reached = work.reached.max(part);
        let elapsed = now.saturating_duration_since(work.since).as_secs_f64();
        // The work before `from` was not measured, so the rate leaves it out.
        let done = (work.reached - work.from) / (1.0 - work.from).max(f64::EPSILON);
        work.eta
            .update(elapsed, done)
            .and_then(|s| Duration::try_from_secs_f64(s).ok())
    }
}

/// The part of `counted` that `fraction` has covered, or `None` before its start.
fn part_of(fraction: f32, counted: &Range<f32>) -> Option<f64> {
    let (start, end) = (f64::from(counted.start), f64::from(counted.end));
    let part = (f64::from(fraction) - start) / (end - start);
    (part >= 0.0).then_some(part)
}

/// The message of measured work, such as `copying quads · 1.2M of 8.4M quads`.
pub fn counted(phase: &str, done: u64, total: u64, unit: &str) -> String {
    format!(
        "{phase}{SEPARATOR}{} of {} {unit}",
        human_count(done.min(total)),
        human_count(total)
    )
}

/// [`counted`] for bytes, such as `copying files · 1.2 MiB of 3.4 GiB`.
pub fn counted_bytes(phase: &str, done: u64, total: u64) -> String {
    format!(
        "{phase}{SEPARATOR}{} of {}",
        human_bytes(done.min(total)),
        human_bytes(total)
    )
}

/// The part of the work that the detail of `message` counts as done, or `None` when it
/// counts none against a total.
fn counted_part(message: &str) -> Option<f64> {
    let (_, detail) = message.split_once(SEPARATOR)?;
    let (done, rest) = detail.split_once(" of ")?;
    let total = rest.split(SEPARATOR).next().unwrap_or(rest);
    let (done, total) = (quantity(done)?, quantity(total)?);
    Some(if total > 0.0 { done / total } else { 0.0 })
}

/// The number that `text` starts with, scaled by the suffix of
/// [`human_count`](super::human_count) or the unit of [`human_bytes`]. Any other unit
/// counts as one, and stands behind the total only.
fn quantity(text: &str) -> Option<f64> {
    const UNITS: [(&str, f64); 8] = [
        ("k", 1e3),
        ("M", 1e6),
        ("B", 1e9),
        (" KiB", 1024.0),
        (" MiB", 1_048_576.0),
        (" GiB", 1_073_741_824.0),
        (" TiB", 1_099_511_627_776.0),
        (" PiB", 1_125_899_906_842_624.0),
    ];
    let end = text
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .unwrap_or(text.len());
    let (number, unit) = text.split_at(end);
    let scale = UNITS.iter().find(|(name, _)| unit.starts_with(name));
    Some(number.parse::<f64>().ok()? * scale.map_or(1.0, |(_, scale)| *scale))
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
        assert!((counted_part(&m).unwrap() - 1.2 / 8.4).abs() < 1e-9);
        assert_eq!(phase_of(&m), Some("copying quads"));
        // a total that grew meanwhile never shows more than all of it
        assert_eq!(counted("x", 9, 5, "rows"), "x · 5 of 5 rows");
        let m = counted_bytes("copying files", 999, 3_400_000_000);
        assert_eq!(m, "copying files · 999 B of 3.2 GiB");
        let part = counted_part(&m).unwrap();
        assert!((part - 999.0 / (3.2 * 1_073_741_824.0)).abs() < 1e-12);
    }

    #[test]
    fn the_counted_part_reads_every_unit() {
        let part = |detail: &str| counted_part(&format!("working · {detail}"));
        for (detail, want) in [
            ("3 of 4 blobs", 0.75),
            ("0 of 4 blobs", 0.0),
            ("0 of 0 quads", 0.0),
            ("500 of 1.0k rows", 0.5),
            ("250.0k of 1.0M quads", 0.25),
            ("500.0M of 2.0B quads", 0.25),
            ("512 B of 1.0 KiB", 0.5),
            ("1.0 MiB of 4.0 MiB", 0.25),
            ("512.0 GiB of 1.0 TiB", 0.5),
            ("155 of 310 MB · 14 new blobs · 3 reused", 0.5),
        ] {
            assert_eq!(part(detail), Some(want), "{detail}");
        }
        for detail in ["1.2 MiB", "3 graphs", "a of b", "round 2 of the rules"] {
            assert_eq!(part(detail), None, "{detail}");
        }
        assert_eq!(counted_part("3 of 4 blobs"), None);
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

    /// The counted work covers the fractions from 0.2 to 0.6 here. The estimate is the
    /// time to 0.6, and the fractions after it do not enter.
    #[test]
    fn counted_work_gets_an_estimate_of_its_own_end() {
        let mut t = OperationTracker::new();
        let r = |t: &mut OperationTracker, s: f64, f: f32, m: &str| {
            let now = at(t, s);
            t.report_at(now, f, m, counted_part(m))
        };
        let m = |done| counted("uploading", done, 100, "blobs");
        // the time before the measured work is no part of the rate
        let planning = r(&mut t, 9.0, 0.2, "planning");
        assert!(planning.estimated_remaining.is_none());
        let first = r(&mut t, 10.0, 0.2, &m(0));
        assert!(first.estimated_remaining.is_none());
        // too early
        let early = r(&mut t, 10.5, 0.22, &m(5));
        assert!(early.estimated_remaining.is_none());
        // a quarter of the blobs took 2 s, though the fraction rose by 0.1 of the 0.8 left
        let p = r(&mut t, 12.0, 0.3, &m(25));
        assert!((secs(&p) - 6.0).abs() < 1e-3, "{p:?}");
        assert_eq!(p.phase.as_deref(), Some("uploading"));
        assert_eq!(p.fraction, 0.3);
        assert_eq!(p.elapsed, Duration::from_secs(12));
        assert_eq!(
            p.estimated_remaining_ms(),
            Some(p.estimated_remaining.unwrap().as_millis() as u64)
        );
        // a late report of another thread neither restarts nor raises the estimate
        let late = r(&mut t, 12.5, 0.296, &m(24));
        assert!(secs(&late) <= 6.5, "{late:?}");
        // nothing is left once the last blob is counted
        let all = r(&mut t, 18.0, 0.6, &m(100));
        assert!(all.estimated_remaining.is_none(), "{all:?}");
        // a step without a count has none, and the next counted one starts afresh
        let checking = r(&mut t, 19.0, 0.9, "checking");
        assert!(checking.estimated_remaining.is_none());
        let again = r(&mut t, 25.0, 0.9, &m(50));
        assert!(again.estimated_remaining.is_none());
    }

    #[test]
    fn a_restart_or_another_phase_drops_the_estimate() {
        let mut t = OperationTracker::new();
        let mut r = |s: f64, part: f64, m: &str| {
            let now = at(&t, s);
            t.report_at(now, 0.5, m, Some(part))
        };
        r(0.0, 0.0, "a");
        assert!((secs(&r(4.0, 0.5, "a")) - 4.0).abs() < 1e-3);
        // the same step counts from the start again, as for the next backup of a run
        assert!(r(5.0, 0.0, "a").estimated_remaining.is_none());
        assert!((secs(&r(7.0, 0.25, "a")) - 6.0).abs() < 1e-3);
        // another phase counts other work, whose rate is not that of the last one
        assert!(r(8.0, 0.25, "b").estimated_remaining.is_none());
        assert!((secs(&r(10.0, 0.5, "b")) - 4.0).abs() < 1e-3);
    }

    #[test]
    fn a_measured_fraction_is_estimated_to_the_end_of_its_range() {
        let mut t = OperationTracker::new();
        assert_eq!(
            t.measured(0.0, 0.0..0.9, "building").estimated_remaining,
            None
        );
        t.work.as_mut().unwrap().since -= Duration::from_secs(10);
        // half of the counted range took 10 s
        let p = t.measured(0.45, 0.0..0.9, "building");
        assert!((9.9..10.5).contains(&secs(&p)), "{p:?}");
        assert_eq!(p.fraction, 0.45);
        // the steps after the range count nothing
        for fraction in [0.9, 0.95] {
            let p = t.measured(fraction, 0.0..0.9, "building");
            assert_eq!(p.estimated_remaining, None);
        }
    }

    #[test]
    fn the_work_before_a_counted_range_is_not_measured() {
        let mut t = OperationTracker::new();
        for fraction in [0.0, 0.05] {
            let p = t.measured(fraction, GEO_INDEX_COUNTED, "building");
            assert_eq!(p.estimated_remaining, None);
            assert!(t.work.is_none());
        }
        // the measurement starts where the range does
        t.measured(0.1, GEO_INDEX_COUNTED, "building");
        t.work.as_mut().unwrap().since -= Duration::from_secs(10);
        // a quarter of the range took 10 s
        let p = t.measured(0.3, GEO_INDEX_COUNTED, "building");
        assert!((29.9..30.5).contains(&secs(&p)), "{p:?}");
    }

    #[test]
    fn coarse_and_invalid_reports_have_no_estimate() {
        let mut t = OperationTracker::new();
        for (s, f) in [(0.0, 0.1), (5.0, 0.45), (9.0, 0.6)] {
            let now = at(&t, s);
            let p = t.report_at(now, f, "reasoning", None);
            assert_eq!(p.estimated_remaining, None);
            assert_eq!(p.phase.as_deref(), Some("reasoning"));
        }
        assert_eq!(t.report(f32::NAN, "x").fraction, 0.0);
        assert_eq!(t.report(7.0, "x").fraction, 1.0);
        assert_eq!(t.measured(1.0, 0.0..1.0, "x").estimated_remaining, None);
        assert_eq!(
            t.measured(f32::NAN, 0.0..1.0, "x").estimated_remaining,
            None
        );
    }
}
